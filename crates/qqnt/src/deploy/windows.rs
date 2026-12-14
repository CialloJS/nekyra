//! Windows 投放：顶替客户端会 `require` 的私有模块 `qq-proton.node`。
//!
//! 它不在 `application.json` 的哈希清单里，实测也没有签名或内容校验，
//! 于是「换成我们的代理 DLL」是整套方案里唯一需要改动的文件。

use std::ffi::c_void;
use std::path::{Path, PathBuf};

use nekyra_core::{Error, Result};

use super::{PROTON, write_boot};

type Handle = *mut c_void;

/// 进程快照里的一条记录，字段顺序必须与 Win32 的 PROCESSENTRY32W 一致。
#[repr(C)]
struct ProcessEntry32W {
    dw_size: u32,
    cnt_usage: u32,
    th32_process_id: u32,
    th32_default_heap_id: usize,
    th32_module_id: u32,
    cnt_threads: u32,
    th32_parent_process_id: u32,
    pc_pri_class_base: i32,
    dw_flags: u32,
    sz_exe_file: [u16; 260],
}

/// `STARTUPINFOW`：只有 `cb` 与 `lpDesktop` 会被用到，其余留零。
#[repr(C)]
struct StartupInfoW {
    cb: u32,
    reserved: *mut u16,
    desktop: *mut u16,
    title: *mut u16,
    x: u32,
    y: u32,
    width: u32,
    height: u32,
    columns: u32,
    rows: u32,
    fill: u32,
    flags: u32,
    show: u16,
    reserved2: u16,
    reserved3: *mut u8,
    stdin: Handle,
    stdout: Handle,
    stderr: Handle,
}

#[repr(C)]
struct ProcessInformation {
    process: Handle,
    thread: Handle,
    pid: u32,
    tid: u32,
}

/// `PROCESS_BASIC_INFORMATION`：只要 PEB 地址。
#[repr(C)]
struct ProcessBasicInformation {
    exit_status: i32,
    peb: *mut c_void,
    affinity: usize,
    priority: i32,
    pid: usize,
    parent: usize,
}

const TH32CS_SNAPPROCESS: u32 = 0x0000_0002;
const INVALID_HANDLE: Handle = !0 as Handle;

const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
const DETACHED_PROCESS: u32 = 0x0000_0008;
const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;

const GENERIC_ALL: u32 = 0x1000_0000;
const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
const PROCESS_VM_READ: u32 = 0x0010;
const PROCESS_TERMINATE: u32 = 0x0001;
/// 等进程真正退出要用：没有它 `WaitForSingleObject` 会直接失败返回。
const SYNCHRONIZE: u32 = 0x0010_0000;

/// 独立桌面的名字：客户端的窗口与托盘都长在这个桌面上，
/// 用户当前桌面既看不到窗口，也不会多出托盘图标。
const DESKTOP: &str = "Nekyra";

unsafe extern "system" {
    fn CreateToolhelp32Snapshot(flags: u32, pid: u32) -> Handle;
    fn Process32FirstW(snapshot: Handle, entry: *mut ProcessEntry32W) -> i32;
    fn Process32NextW(snapshot: Handle, entry: *mut ProcessEntry32W) -> i32;
    fn CloseHandle(handle: Handle) -> i32;
    fn OpenProcess(access: u32, inherit: i32, pid: u32) -> Handle;
    fn TerminateProcess(process: Handle, code: u32) -> i32;
    fn WaitForSingleObject(handle: Handle, millis: u32) -> u32;
    fn ReadProcessMemory(
        process: Handle,
        address: *const c_void,
        buffer: *mut c_void,
        size: usize,
        read: *mut usize,
    ) -> i32;
    fn CreateProcessW(
        application: *const u16,
        command: *mut u16,
        process_attrs: *const c_void,
        thread_attrs: *const c_void,
        inherit: i32,
        flags: u32,
        environment: *const c_void,
        dir: *const u16,
        startup: *mut StartupInfoW,
        info: *mut ProcessInformation,
    ) -> i32;
}

#[link(name = "user32")]
unsafe extern "system" {
    fn CreateDesktopW(
        name: *const u16,
        device: *const u16,
        mode: *const c_void,
        flags: u32,
        access: u32,
        attrs: *const c_void,
    ) -> Handle;
    fn OpenDesktopW(name: *const u16, flags: u32, inherit: i32, access: u32) -> Handle;
}

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtQueryInformationProcess(
        process: Handle,
        class: u32,
        info: *mut c_void,
        size: u32,
        needed: *mut u32,
    ) -> i32;
}

/// Rust 字符串 → 以 0 结尾的 UTF-16，Win32 的宽字符入口都要。
fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// 比对命令行用：小写、去引号、斜杠统一成反斜杠。
fn normalize(text: &str) -> String {
    text.chars()
        .filter(|c| *c != '"')
        .map(|c| if c == '/' { '\\' } else { c })
        .collect::<String>()
        .to_ascii_lowercase()
}

/// 留空时按常见安装位置探测客户端：QQNT 默认装在当前用户目录，个别装进 Program Files。
pub fn detect_exe() -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        candidates.push(
            PathBuf::from(local)
                .join("Programs")
                .join("Tencent")
                .join("QQNT")
                .join("QQ.exe"),
        );
    }
    candidates.push(PathBuf::from(r"C:\Program Files\Tencent\QQNT\QQ.exe"));
    candidates.push(PathBuf::from(r"C:\Program Files (x86)\Tencent\QQNT\QQ.exe"));
    candidates.into_iter().find(|path| path.is_file())
}

/// 客户端自己的数据目录：与用户那个 QQ 的 profile 完全分开。
///
/// 配置留空时落在 `%APPDATA%\nekyra\qqnt`。这份目录同时充当「自己人」的凭证：
/// 命令行里带它的进程才是我们拉起的实例。
pub fn data_dir(configured: &str) -> Result<PathBuf> {
    let dir = if configured.trim().is_empty() {
        let base = std::env::var("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|_| std::env::temp_dir());
        base.join("nekyra").join("qqnt")
    } else {
        PathBuf::from(configured.trim())
    };
    std::fs::create_dir_all(&dir)
        .map_err(|e| Error::Qqnt(format!("创建 {} 失败: {e}", dir.display())))?;
    Ok(dir)
}

/// 所有「命令行里带我们数据目录」的客户端主进程。
///
/// 用户自己也开着 QQ（同一个 exe），只按映像名找会把他的实例当成我们的，
/// 于是既不拉起自己的，还会去接管用户正在用的那个 —— 必须按数据目录认人。
/// 返回多个说明之前拉重了：客户端没有单实例保护，多开既多窗口，又会抢同一个桥端口。
pub fn instances(exe: &Path, instance: &Path) -> Vec<u32> {
    let Some(want) = exe
        .file_name()
        .map(|name| name.to_string_lossy().to_ascii_lowercase())
    else {
        return Vec::new();
    };
    let marker = normalize(&instance.to_string_lossy());
    // 主进程的父进程就是我们自己：命令行读不到（对方权限更高）时靠这条认人
    let me = std::process::id();
    let mut found = Vec::new();
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot == INVALID_HANDLE {
            return Vec::new();
        }
        let mut entry: ProcessEntry32W = std::mem::zeroed();
        entry.dw_size = std::mem::size_of::<ProcessEntry32W>() as u32;
        let mut ok = Process32FirstW(snapshot, &mut entry);
        while ok != 0 {
            let raw: Vec<u16> = entry
                .sz_exe_file
                .iter()
                .copied()
                .take_while(|c| *c != 0)
                .collect();
            let pid = entry.th32_process_id;
            let parent = entry.th32_parent_process_id;
            if String::from_utf16_lossy(&raw).to_ascii_lowercase() == want {
                let line = command_line(pid);
                // 子进程（renderer / gpu / utility）也带同一个数据目录，靠 `--type=` 排掉。
                // 只杀子进程的话主进程还活着，界面就停在「连接已断开」不动。
                let child = line
                    .as_deref()
                    .map(|text| text.contains("--type="))
                    .unwrap_or(false);
                let ours = parent == me
                    || line
                        .as_deref()
                        .map(|text| normalize(text).contains(&marker))
                        .unwrap_or(false);
                if ours && !child {
                    found.push(pid);
                }
            }
            ok = Process32NextW(snapshot, &mut entry);
        }
        CloseHandle(snapshot);
    }
    found.sort_unstable();
    found
}

/// 关掉一个客户端实例。Windows 上没有礼貌关的说法，直接结束进程。
///
/// 结束之后要等它真退干净：调用方紧接着就要扫进程，扫到残影会误判「还在跑」，
/// 于是既不重新拉起，也永远回不到登录页。
pub fn stop(pid: u32) -> bool {
    unsafe {
        let process = OpenProcess(PROCESS_TERMINATE | SYNCHRONIZE, 0, pid);
        if process.is_null() {
            return false;
        }
        let ok = TerminateProcess(process, 1) != 0;
        if ok {
            WaitForSingleObject(process, 3000);
        }
        CloseHandle(process);
        ok
    }
}

/// 读目标进程的命令行：x64 上 PEB → ProcessParameters → CommandLine。
fn command_line(pid: u32) -> Option<String> {
    // 偏移是按 64 位写的，别的位宽直接放弃，宁可不认也不误认
    if std::mem::size_of::<usize>() != 8 {
        return None;
    }
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_VM_READ, 0, pid);
        if process.is_null() {
            return None;
        }
        let text = command_line_of(process);
        CloseHandle(process);
        text
    }
}

unsafe fn command_line_of(process: Handle) -> Option<String> {
    let mut info: ProcessBasicInformation = unsafe { std::mem::zeroed() };
    let status = unsafe {
        NtQueryInformationProcess(
            process,
            0,
            &mut info as *mut ProcessBasicInformation as *mut c_void,
            std::mem::size_of::<ProcessBasicInformation>() as u32,
            std::ptr::null_mut(),
        )
    };
    if status != 0 || info.peb.is_null() {
        return None;
    }

    // PEB.ProcessParameters，再到 RTL_USER_PROCESS_PARAMETERS.CommandLine
    let mut params = 0usize;
    if !unsafe { read(process, info.peb as usize + 0x20, &mut params) } || params == 0 {
        return None;
    }
    // UNICODE_STRING：先是字节长度，指针在 0x78
    let mut head = [0u16; 4];
    if !unsafe { read(process, params + 0x70, &mut head) } {
        return None;
    }
    let len = head[0] as usize;
    if len == 0 {
        return None;
    }
    let mut buffer = vec![0u16; len / 2];
    if !unsafe { read_words(process, params + 0x78, &mut buffer) } {
        return None;
    }
    Some(String::from_utf16_lossy(&buffer))
}

unsafe fn read<T>(process: Handle, address: usize, out: &mut T) -> bool {
    let size = std::mem::size_of::<T>();
    let mut done = 0usize;
    unsafe {
        ReadProcessMemory(
            process,
            address as *const c_void,
            out as *mut T as *mut c_void,
            size,
            &mut done,
        ) != 0
            && done == size
    }
}

unsafe fn read_words(process: Handle, address: usize, out: &mut [u16]) -> bool {
    let size = std::mem::size_of_val(out);
    let mut done = 0usize;
    unsafe {
        ReadProcessMemory(
            process,
            address as *const c_void,
            out.as_mut_ptr() as *mut c_void,
            size,
            &mut done,
        ) != 0
            && done == size
    }
}

/// 独立桌面是否可用。可用就不必再封窗：窗口本来就长在用户看不见的地方，
/// 让客户端照常渲染反而更稳。
pub fn isolated() -> bool {
    desktop().is_some()
}

/// 拉起客户端。
///
/// `hide` 为真时落在独立桌面上，窗口和托盘都不会出现在用户眼前；为假时
/// 就像用户自己双击一样，正常长在当前桌面上 —— 需要扫码、需要看界面调试时用。
pub fn launch(exe: &Path, args: &[String], hide: bool) -> Result<u32> {
    let line = command_line_text(exe, args);
    if hide {
        match desktop() {
            Some(name) => match spawn(&line, exe, Some(name)) {
                Ok(pid) => {
                    tracing::info!(pid, desktop = DESKTOP, exe = %exe.display(), "客户端已在独立桌面拉起");
                    return Ok(pid);
                }
                Err(error) => tracing::warn!(%error, "独立桌面拉起失败，退回当前桌面"),
            },
            None => tracing::warn!(desktop = DESKTOP, "独立桌面建不起来，退回当前桌面"),
        }
    }
    let pid = spawn(&line, exe, None)?;
    tracing::info!(pid, exe = %exe.display(), "客户端已拉起");
    Ok(pid)
}

fn command_line_text(exe: &Path, args: &[String]) -> String {
    let mut line = format!("\"{}\"", exe.display());
    for arg in args {
        line.push(' ');
        // 带空格的参数必须加引号，CreateProcessW 才拆得对
        if arg.contains(' ') {
            line.push('"');
            line.push_str(arg);
            line.push('"');
        } else {
            line.push_str(arg);
        }
    }
    line
}

/// 建一次独立桌面，句柄一直开着 —— 桌面没有句柄就会被系统回收。
fn desktop() -> Option<Vec<u16>> {
    static HANDLE: std::sync::OnceLock<Option<usize>> = std::sync::OnceLock::new();
    let handle = *HANDLE.get_or_init(|| {
        let name = wide(DESKTOP);
        // 上一轮留下的桌面直接打开，不重复建
        let mut handle = unsafe {
            CreateDesktopW(
                name.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                0,
                GENERIC_ALL,
                std::ptr::null(),
            )
        };
        if handle.is_null() {
            handle = unsafe { OpenDesktopW(name.as_ptr(), 0, 0, GENERIC_ALL) };
        }
        if handle.is_null() {
            None
        } else {
            Some(handle as usize)
        }
    });
    handle.map(|_| wide(DESKTOP))
}

/// 真正创建进程。进程组 + 无控制台 + 脱离作业：我们退出、按 Ctrl+C、
/// 被任务管理器结束，都不会连累它。
fn spawn(line: &str, exe: &Path, desktop: Option<Vec<u16>>) -> Result<u32> {
    let mut command = wide(line);
    let dir = exe
        .parent()
        .map(|path| wide(&path.to_string_lossy()))
        .unwrap_or_else(|| wide(""));
    // 名字要在 CreateProcessW 期间一直活着，所以放在函数作用域里
    let desktop = desktop.unwrap_or_default();
    let mut info: ProcessInformation = unsafe { std::mem::zeroed() };

    // 外面套着没开 BREAKAWAY_OK 的作业对象时，带脱离标志会被直接拒，去掉再试一次
    let base = CREATE_NEW_PROCESS_GROUP | DETACHED_PROCESS;
    let mut ok = 0;
    for flags in [base | CREATE_BREAKAWAY_FROM_JOB, base] {
        let mut startup: StartupInfoW = unsafe { std::mem::zeroed() };
        startup.cb = std::mem::size_of::<StartupInfoW>() as u32;
        startup.desktop = if desktop.is_empty() {
            std::ptr::null_mut()
        } else {
            desktop.as_ptr() as *mut u16
        };
        ok = unsafe {
            CreateProcessW(
                std::ptr::null(),
                command.as_mut_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                0,
                flags,
                std::ptr::null(),
                dir.as_ptr(),
                &mut startup,
                &mut info,
            )
        };
        if ok != 0 {
            break;
        }
    }
    if ok == 0 {
        return Err(Error::Qqnt(format!(
            "拉起客户端失败: {}",
            std::io::Error::last_os_error()
        )));
    }
    unsafe {
        CloseHandle(info.thread);
        CloseHandle(info.process);
    }
    Ok(info.pid)
}

/// 代理 DLL 的来源：配置优先，默认取可执行文件同目录的 `nekyra_proton.dll`。
pub fn proxy_source(configured: &str) -> Result<PathBuf> {
    let path = if configured.trim().is_empty() {
        std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(|dir| dir.join("nekyra_proton.dll")))
            .ok_or_else(|| Error::Qqnt("定位可执行文件失败".into()))?
    } else {
        PathBuf::from(configured.trim())
    };

    if path.is_file() {
        Ok(path)
    } else {
        Err(Error::Qqnt(format!(
            "代理 DLL 不存在: {}（先执行 cargo build -p nekyra-proton）",
            path.display()
        )))
    }
}

/// 往 app 目录投放桥配置。
///
/// 只新增 `nekyra` 子目录，里面只有一份 `boot.json` —— 桥本身在代理 DLL 里，
/// 客户端目录里不放任何脚本。
pub fn deploy(app_dir: &Path, port: u16, silent: bool, instance: &Path) -> Result<PathBuf> {
    let home = app_dir.join("nekyra");
    write_boot(app_dir, &home, port, silent, instance)?;
    Ok(home)
}

/// 把私有模块代理顶上去。
///
/// 原模块先留底成 `<模块名>.orig` —— 代理要靠它转发，所以只在第一次部署时
/// 备份：之后再看到的 `qq-proton.node` 已经是我们自己了。
pub fn deploy_proton(app_dir: &Path, proxy: &Path) -> Result<PathBuf> {
    let target = app_dir.join(PROTON);
    let original = app_dir.join(format!("{PROTON}.orig"));
    let stale = app_dir.join(format!("{PROTON}.stale"));

    if !original.is_file() {
        if !target.is_file() {
            return Err(Error::Qqnt(format!(
                "{} 不存在，无法部署私有模块代理",
                target.display()
            )));
        }
        std::fs::copy(&target, &original)
            .map_err(|e| Error::Qqnt(format!("备份原模块失败: {e}")))?;
    }

    // 内容一致就不重写：客户端运行时这个文件可能正被占用
    if std::fs::read(&target).ok() == std::fs::read(proxy).ok() {
        return Ok(target);
    }

    // 用户自己那个 QQ 可能正加载着旧代理，文件锁着写不进去。
    // 已加载的映像允许改名：挪到一边再放新的，老进程继续用老映像，新起的用新的。
    let _ = std::fs::remove_file(&stale);
    if std::fs::copy(proxy, &target).is_err() {
        std::fs::rename(&target, &stale)
            .map_err(|e| Error::Qqnt(format!("旧代理改名让位失败: {e}")))?;
        std::fs::copy(proxy, &target)
            .map_err(|e| Error::Qqnt(format!("投放私有模块代理失败: {e}")))?;
        tracing::warn!("旧代理正被运行中的客户端占用，已改名让位，新代理对下次启动生效");
    }
    Ok(target)
}
