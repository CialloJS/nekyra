//! 内联钩子：接管客户端「发送长消息」的那一刻。
//!
//! 客户端的 `multiForwardMsgWithComment` 最终把节点拼成一段 protobuf
//! （`MultiMsgTransmit`），压好，交给长消息接口
//! `trpc.group.long_msg_interface.MsgService.SsoSendLongMsg` 发出去。
//! 发出去之前的最后一个函数里，payload 就在 `rdx` 上；在这里打个补丁，
//! 就能在「客户端已经拼好、还没发出」的一刻看到并替换那段字节，
//! 后续的加密、发包、发卡片全都还是客户端自己干。
//!
//! 补丁全程在进程内：目标函数开头几条指令是纯压栈，原样搬到一块可执行内存、
//! 末尾接一个绝对跳转回去，就是蹦床；原位置换成「绝对跳到桩子」，桩子保存
//! 四个入参寄存器、调用我们的处理函数、恢复、再跳蹦床。没有远程线程、
//! 没有文件改动。

use std::ffi::c_void;
use std::io::Write;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{Value as Json, json};

use crate::wide;

/// 默认目标：`MultiMsgUploadOp` 里发 `SsoSendLongMsg` 的那个函数
/// （9.9.38-55398）。入口处 `rdx` 就是待发送的 payload。
const DEFAULT_RVA: usize = 0x350_5522;

/// 默认补丁长度：入口是 7 条压栈（10 字节）+ `sub rsp,0xc0`（7 字节），
/// 到 0x3505540 正好是指令边界。
const DEFAULT_PATCH: usize = 17;

/// 目标处只放「绝对跳到桩子」，至少要放得下 `mov rax,imm64; jmp rax`。
const JUMP_LEN: usize = 12;

const MEM_COMMIT_RESERVE: u32 = 0x1000 | 0x2000;
const PAGE_EXECUTE_READWRITE: u32 = 0x40;
const MEM_COMMIT: u32 = 0x1000;

unsafe extern "system" {
    fn VirtualAlloc(address: *mut c_void, size: usize, kind: u32, protect: u32) -> *mut c_void;
    fn VirtualProtect(address: *mut c_void, size: usize, protect: u32, old: *mut u32) -> i32;
    fn FlushInstructionCache(process: *mut c_void, address: *const c_void, size: usize) -> i32;
    fn VirtualQuery(address: *const c_void, info: *mut MemBasic, size: usize) -> usize;
}

/// `MEMORY_BASIC_INFORMATION`（x64）：只关心基址、区域大小、状态与保护位。
#[repr(C)]
#[derive(Clone, Copy)]
struct MemBasic {
    base: usize,
    alloc_base: usize,
    alloc_protect: u32,
    _pad: u32,
    region: usize,
    state: u32,
    protect: u32,
    kind: u32,
    _tail: u32,
}

/// 补丁装上没有：装过就不再装第二遍（蹦床会互相踩）。
static INSTALLED: AtomicUsize = AtomicUsize::new(0);
/// 钩子被打中的次数。
static HITS: AtomicUsize = AtomicUsize::new(0);
/// 最近一次看到的 payload 长度，方便确认「钩子确实看到了真东西」。
static LAST_LEN: AtomicUsize = AtomicUsize::new(0);
/// 导出目录：非空就把每次发送的原始字节写到这儿。
static DUMP_DIR: Mutex<Option<String>> = Mutex::new(None);
/// 待替换的字节：宿主放进来、钩子取走，取走即空。
static PAYLOAD: Mutex<Option<Vec<u8>>> = Mutex::new(None);
/// 最近一次看到的原始请求体：宿主「先捕获、再改写、再重发」时靠它把客户端
/// 刚拼好的那份包取走。
static LAST_BODY: Mutex<Option<Vec<u8>>> = Mutex::new(None);
/// 客户端自己的分配函数 RVA：替换长串时得用它的 `operator new`。
static ALLOC_RVA: AtomicUsize = AtomicUsize::new(0);

/// 这段内存能不能安全地整段读出来：逐区域问系统，遇到未提交或不可读就放弃。
///
/// 堆对象是不定长结构，多读几十字节就可能踩到未提交的页；
/// 导出快照必须走这条路，否则钩子本身会把客户端读崩。
unsafe fn readable(at: usize, want: usize) -> Option<*const u8> {
    if at == 0 || want == 0 {
        return None;
    }
    let mut info = unsafe { std::mem::zeroed::<MemBasic>() };
    let mut cursor = at;
    let end = at.checked_add(want)?;
    while cursor < end {
        let got = unsafe {
            VirtualQuery(
                cursor as *const c_void,
                &mut info,
                std::mem::size_of::<MemBasic>(),
            )
        };
        if got == 0 || info.state != MEM_COMMIT {
            return None;
        }
        // 低 8 位是基础保护位：只读、读写、写时复制、可执行只读/读写
        let ok = matches!(info.protect & 0xff, 0x02 | 0x04 | 0x08 | 0x20 | 0x40 | 0x80);
        if !ok {
            return None;
        }
        let region_end = info.base.saturating_add(info.region);
        if region_end <= cursor {
            return None;
        }
        cursor = region_end;
    }
    Some(at as *const u8)
}

/// 把 `at` 处的对象当成 MSVC 的 `std::string` 读出来：返回 (数据指针, 长度)。
///
/// 32 字节布局：+0x00 是 16 字节缓冲（容量够时直接存内容，否则存指针）、
/// +0x10 是长度、+0x18 是容量。容量小于 16 说明内容就在原地。
unsafe fn msvc_string(at: usize) -> Option<(usize, usize)> {
    let ptr = unsafe { *(at as *const usize) };
    let len = unsafe { *((at + 0x10) as *const usize) };
    let cap = unsafe { *((at + 0x18) as *const usize) };
    if cap >= 0x10 {
        if ptr == 0 || len == 0 || len > 64 * 1024 * 1024 {
            None
        } else {
            Some((ptr, len))
        }
    } else if len == 0 || len > 0x10 {
        None
    } else {
        Some((at, len))
    }
}

/// 客户端自定义 string 的读法：低位是长短标记，短的直接内联在后面。
unsafe fn sso_string(at: usize) -> Option<(usize, usize)> {
    let flag = unsafe { *(at as *const u8) };
    if flag & 1 != 0 {
        let len = unsafe { *((at + 8) as *const usize) };
        let ptr = unsafe { *((at + 0x10) as *const usize) };
        if ptr == 0 || len == 0 || len > 64 * 1024 * 1024 {
            None
        } else {
            Some((ptr, len))
        }
    } else {
        let len = (flag >> 1) as usize;
        if len == 0 { None } else { Some((at + 1, len)) }
    }
}

/// 钩子本体：`SsoSendLongMsg` 的发送函数一进来就被叫一次。
///
/// Windows x64 下参数依次是 rcx/rdx/r8/r9：rdx 是 payload，rcx 是发送上下文。
unsafe extern "system" fn on_send(rcx: usize, rdx: usize, r8: usize, r9: usize) {
    let hits = HITS.fetch_add(1, Ordering::Relaxed) + 1;
    if rdx == 0 {
        return;
    }

    // 先按 `vector<char>` 认：{起址, 终址, 容量} 三连，客户端拼好的请求体就在里面。
    let mut found = None;
    let mut is_vec = false;
    if unsafe { readable(rdx, 0x18) }.is_some() {
        let begin = unsafe { *(rdx as *const usize) };
        let end = unsafe { *((rdx + 8) as *const usize) };
        let cap = unsafe { *((rdx + 0x10) as *const usize) };
        if begin != 0
            && end > begin
            && end - begin < (1 << 20)
            && cap >= end
            && unsafe { readable(begin, end - begin) }.is_some()
        {
            found = Some((begin, end - begin, "vector"));
            is_vec = true;
        }
    }
    // 认不出来再退回字符串/裸缓冲那几种读法
    if found.is_none() {
        if let Some((ptr, len)) = unsafe { msvc_string(rdx) } {
            if unsafe { readable(ptr, len) }.is_some() {
                found = Some((ptr, len, "string"));
            }
        }
    }
    if found.is_none() {
        if let Some((ptr, len)) = unsafe { sso_string(rdx) } {
            if unsafe { readable(ptr, len) }.is_some() {
                found = Some((ptr, len, "sso"));
            }
        }
    }
    if found.is_none() {
        // 裸缓冲：不知道长度，先按 0x40 字节看个开头
        if unsafe { readable(rdx, 0x40) }.is_some() {
            found = Some((rdx, 0x40, "raw"));
        }
    }
    let Some((ptr, len, how)) = found else { return };
    LAST_LEN.store(len, Ordering::Relaxed);

    // 一、先留底：宿主可能要拿这份原始字节改写后再发一遍。
    // 必须在替换之前拷走——替换之后 ptr 指向的就已经不是客户端那份了。
    if len <= (1 << 20) {
        let copy = unsafe { std::slice::from_raw_parts(ptr as *const u8, len) }.to_vec();
        if let Ok(mut slot) = LAST_BODY.lock() {
            *slot = Some(copy);
        }
    }

    // 二、要换就把字节换掉：客户端随后发出去的就是我们这份
    // 先把原来的 {起址, 终址} 记下来，替换之后就变了，留底得用旧值
    let body_begin = unsafe { *(rdx as *const usize) };
    let body_finish = unsafe { *((rdx + 8) as *const usize) };
    let mut replaced = None;
    if let Ok(mut slot) = PAYLOAD.lock() {
        if let Some(mine) = slot.take() {
            replaced = Some(mine.len());
            // 诊断：把替换进去的字节也留底，方便离线核对改写结果
            if let Some(dir) = DUMP_DIR.lock().ok().and_then(|slot| slot.clone()) {
                if let Ok(mut file) =
                    std::fs::File::create(format!("{dir}\\replaced_{hits:03}.bin"))
                {
                    let _ = file.write_all(&mine);
                }
            }
            unsafe { replace(rdx, ptr, &mine, is_vec) };
        }
    }

    // 二、要导出就落盘
    let dir = DUMP_DIR.lock().ok().and_then(|slot| slot.clone());
    let Some(dir) = dir else { return };
    let bytes = unsafe { std::slice::from_raw_parts(ptr as *const u8, len) };
    if let Ok(mut file) = std::fs::File::create(format!("{dir}\\send_{hits:03}.bin")) {
        let _ = file.write_all(bytes);
    }
    let note = format!(
        "{hits}\thow={how}\tlen={len}\treplaced={replaced:?}\trcx={rcx:x}\trdx={rdx:x}\tr8={r8:x}\tr9={r9:x}\n"
    );
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(format!("{dir}\\send.log"))
    {
        let _ = file.write_all(note.as_bytes());
    }
    // 诊断：rdx 其实是 {起址, 终址} 形式的视图，把它指向的整段请求体留底，
    // 真正的 pb（gzip 后）就在这段里
    let begin = body_begin;
    let finish = body_finish;
    if finish > begin && finish - begin < (1 << 20) {
        let span = finish - begin;
        if let Some(inner) = unsafe { readable(begin, span) } {
            let body = unsafe { std::slice::from_raw_parts(inner, span) };
            if let Ok(mut file) = std::fs::File::create(format!("{dir}\\body_{hits:03}.bin")) {
                let _ = file.write_all(body);
            }
            let head = format!("{hits}\tbody\tbegin={begin:x}\tlen={span}\n");
            if let Ok(mut file) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(format!("{dir}\\send.log"))
            {
                let _ = file.write_all(head.as_bytes());
            }
        }
    }
    // 诊断：四个入参各留底，并把对象里看着像指针的字段解引用一份，
    // 好一眼看出 payload 藏在第几层——真正的字节不一定就在 rdx 上。
    for (tag, at) in [("rcx", rcx), ("rdx", rdx), ("r8", r8), ("r9", r9)] {
        let Some(obj) = (unsafe { readable(at, 0x100) }) else {
            continue;
        };
        let peek = unsafe { std::slice::from_raw_parts(obj, 0x100) };
        if let Ok(mut file) = std::fs::File::create(format!("{dir}\\{tag}_{hits:03}.bin")) {
            let _ = file.write_all(peek);
        }
        let mut lines = String::new();
        for off in (0..0x100).step_by(8) {
            let v = unsafe { *((at + off) as *const usize) };
            if v < 0x1_0000 || v > 0x0000_7fff_ffff_ffff {
                continue;
            }
            let Some(inner) = (unsafe { readable(v, 0x20) }) else {
                continue;
            };
            let head = unsafe { std::slice::from_raw_parts(inner, 0x20) };
            let hex: Vec<String> = head.iter().map(|b| format!("{b:02x}")).collect();
            lines.push_str(&format!(
                "{hits}\t{tag}\toff={off:03x}\taddr={v:x}\thead={}\n",
                hex.join("")
            ));
        }
        if !lines.is_empty() {
            if let Ok(mut file) = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(format!("{dir}\\scan.log"))
            {
                let _ = file.write_all(lines.as_bytes());
            }
        }
    }
}

/// 把 payload 换成我们这份。
///
/// 两种布局：`vector<char>`（+0 起址、+8 终址、+0x10 容量）和 MSVC `std::string`
/// （+0 缓冲/指针、+0x10 长度、+0x18 容量）。新块一律用客户端自己的分配器要，
/// 这样它析构时用的 `operator delete` 才认得这块内存；旧块先不管（每次泄漏
/// 两百来字节，比冒险在别人的堆上乱放安全得多）。
unsafe fn replace(at: usize, old_ptr: usize, mine: &[u8], is_vec: bool) {
    let Some(alloc) = client_new() else {
        return;
    };
    let size = mine.len().max(0x20);
    let fresh = unsafe { alloc(size) };
    if fresh == 0 {
        return;
    }
    unsafe {
        std::ptr::copy_nonoverlapping(mine.as_ptr(), fresh as *mut u8, mine.len());
        if is_vec {
            // vector<char>：起址、终址、容量
            *(at as *mut usize) = fresh;
            *((at + 8) as *mut usize) = fresh + mine.len();
            *((at + 0x10) as *mut usize) = fresh + size;
        } else {
            // 长串：+0 放指针，+0x10 放长度，+0x18 放容量
            *(at as *mut usize) = fresh;
            *((at + 0x10) as *mut usize) = mine.len();
            *((at + 0x18) as *mut usize) = size;
        }
    }
    let _ = old_ptr;
}

/// 客户端自己的分配函数：从 `std::string` 的构造函数里反出来的地址。
fn client_new() -> Option<unsafe extern "system" fn(usize) -> usize> {
    let base = module_base()?;
    let rva = ALLOC_RVA.load(Ordering::Relaxed);
    if rva == 0 {
        return None;
    }
    let address = base + rva;
    Some(unsafe { std::mem::transmute::<usize, unsafe extern "system" fn(usize) -> usize>(address) })
}

fn module_base() -> Option<usize> {
    let name = wide("wrapper.node");
    let module = unsafe { crate::GetModuleHandleW(name.as_ptr()) } as usize;
    if module == 0 { None } else { Some(module) }
}

/// 装补丁：`rva` 为目标函数在 wrapper.node 里的偏移，`patch` 为可安全搬走的字节数。
pub fn install(rva: usize, patch: usize, dump: Option<String>, alloc_rva: usize) -> Result<Json, String> {
    if INSTALLED.load(Ordering::SeqCst) != 0 {
        return Ok(json!({ "installed": true, "again": true }));
    }
    if patch < JUMP_LEN {
        return Err(format!("补丁长度 {patch} 太短，放不下绝对跳转"));
    }
    let base = module_base().ok_or("进程里没有 wrapper.node")?;
    let target = base + rva;
    ALLOC_RVA.store(alloc_rva, Ordering::SeqCst);
    if let Ok(mut slot) = DUMP_DIR.lock() {
        *slot = dump;
    }

    // 蹦床：原样搬 patch 字节，末尾接「绝对跳到原函数 + patch」
    let tramp = unsafe {
        VirtualAlloc(
            std::ptr::null_mut(),
            128,
            MEM_COMMIT_RESERVE,
            PAGE_EXECUTE_READWRITE,
        )
    } as usize;
    if tramp == 0 {
        return Err("蹦床内存分配失败".into());
    }
    unsafe {
        std::ptr::copy_nonoverlapping(target as *const u8, tramp as *mut u8, patch);
        let mut tail = Vec::with_capacity(12);
        tail.extend_from_slice(&[0x48, 0xB8]);
        tail.extend_from_slice(&((target + patch) as u64).to_le_bytes());
        tail.extend_from_slice(&[0xFF, 0xE0]);
        std::ptr::copy_nonoverlapping(tail.as_ptr(), (tramp + patch) as *mut u8, tail.len());
    }

    // 桩子单独放：保存 rcx/rdx/r8/r9 → 调用处理函数 → 恢复 → 跳蹦床
    let stub_mem = unsafe {
        VirtualAlloc(
            std::ptr::null_mut(),
            128,
            MEM_COMMIT_RESERVE,
            PAGE_EXECUTE_READWRITE,
        )
    } as usize;
    if stub_mem == 0 {
        return Err("桩子内存分配失败".into());
    }
    let mut stub: Vec<u8> = Vec::with_capacity(64);
    stub.push(0x51); // push rcx
    stub.push(0x52); // push rdx
    stub.extend_from_slice(&[0x41, 0x50]); // push r8
    stub.extend_from_slice(&[0x41, 0x51]); // push r9
    stub.extend_from_slice(&[0x48, 0x83, 0xEC, 0x28]); // sub rsp, 0x28（影子空间 + 对齐）
    stub.extend_from_slice(&[0x48, 0xB8]); // mov rax, 处理函数
    stub.extend_from_slice(&(on_send as *const () as usize as u64).to_le_bytes());
    stub.extend_from_slice(&[0xFF, 0xD0]); // call rax
    stub.extend_from_slice(&[0x48, 0x83, 0xC4, 0x28]); // add rsp, 0x28
    stub.extend_from_slice(&[0x41, 0x59]); // pop r9
    stub.extend_from_slice(&[0x41, 0x58]); // pop r8
    stub.push(0x5A); // pop rdx
    stub.push(0x59); // pop rcx
    stub.extend_from_slice(&[0x48, 0xB8]); // mov rax, 蹦床
    stub.extend_from_slice(&(tramp as u64).to_le_bytes());
    stub.extend_from_slice(&[0xFF, 0xE0]); // jmp rax
    unsafe {
        std::ptr::copy_nonoverlapping(stub.as_ptr(), stub_mem as *mut u8, stub.len());
    }

    // 目标处只放「绝对跳到桩子」，剩下的字节用 nop 填满
    let mut entry: Vec<u8> = Vec::with_capacity(patch);
    entry.extend_from_slice(&[0x48, 0xB8]);
    entry.extend_from_slice(&(stub_mem as u64).to_le_bytes());
    entry.extend_from_slice(&[0xFF, 0xE0]);
    while entry.len() < patch {
        entry.push(0x90);
    }

    let mut old = 0u32;
    unsafe {
        if VirtualProtect(
            target as *mut c_void,
            patch,
            PAGE_EXECUTE_READWRITE,
            &mut old,
        ) == 0
        {
            return Err("目标页改成可写失败".into());
        }
        std::ptr::copy_nonoverlapping(entry.as_ptr(), target as *mut u8, patch);
        let _ = VirtualProtect(target as *mut c_void, patch, old, &mut old);
        let _ = FlushInstructionCache(-1isize as *mut c_void, target as *const c_void, patch);
    }
    INSTALLED.store(1, Ordering::SeqCst);
    Ok(json!({
        "installed": true,
        "target": format!("{target:x}"),
        "trampoline": format!("{tramp:x}"),
        "stub": format!("{stub_mem:x}"),
        "patch": patch,
    }))
}

/// 桥上的入口：`{"op":"hook","do":"install|payload|clear|last|status", …}`。
pub fn command(args: &Json) -> Result<Json, String> {
    let what = args.get("do").and_then(Json::as_str).unwrap_or("status");
    match what {
        "install" => {
            let rva = args
                .get("rva")
                .and_then(Json::as_str)
                .and_then(|text| usize::from_str_radix(text.trim_start_matches("0x"), 16).ok())
                .unwrap_or(DEFAULT_RVA);
            let patch = args
                .get("patch")
                .and_then(Json::as_str)
                .and_then(|text| usize::from_str_radix(text.trim_start_matches("0x"), 16).ok())
                .unwrap_or(DEFAULT_PATCH);
            let alloc = args
                .get("alloc")
                .and_then(Json::as_str)
                .and_then(|text| usize::from_str_radix(text.trim_start_matches("0x"), 16).ok())
                .unwrap_or(0);
            let dump = args
                .get("dump")
                .and_then(Json::as_str)
                .map(str::to_string);
            install(rva, patch, dump, alloc)
        }
        "payload" => {
            let bytes: Vec<u8> = args
                .get("bytes")
                .and_then(Json::as_array)
                .map(|list| {
                    list.iter()
                        .filter_map(|item| item.as_u64())
                        .map(|byte| byte as u8)
                        .collect()
                })
                .ok_or("缺少 bytes")?;
            let len = bytes.len();
            let mut slot = PAYLOAD.lock().map_err(|_| "状态锁坏了")?;
            *slot = Some(bytes);
            Ok(json!({ "payload": len }))
        }
        "clear" => {
            // 告诉宿主「撤掉的时候还有没有没被取走的字节」：有就说明那次发送
            // 没走钩子，改写没生效，宿主据此报错而不是假装成功
            let had = PAYLOAD
                .lock()
                .map(|mut slot| slot.take().is_some())
                .unwrap_or(false);
            Ok(json!({ "cleared": had }))
        }
        // 把钩子最近看到的那份原始请求体交给宿主：自定义发送者靠它「捕获 → 改写 → 重发」
        "last" => {
            let body = LAST_BODY
                .lock()
                .map_err(|_| "状态锁坏了")?
                .clone()
                .unwrap_or_default();
            Ok(json!({
                "hits": HITS.load(Ordering::Relaxed),
                "bytes": body,
            }))
        }
        _ => Ok(json!({
            "installed": INSTALLED.load(Ordering::SeqCst) != 0,
            "hits": HITS.load(Ordering::Relaxed),
            "last_len": LAST_LEN.load(Ordering::Relaxed),
            "pending": PAYLOAD.lock().map(|slot| slot.is_some()).unwrap_or(false),
        })),
    }
}
