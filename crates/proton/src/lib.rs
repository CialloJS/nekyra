//! 客户端主进程里的桥：一个 N-API 模块，两种进入方式。
//!
//! 同一份代码在两个平台以两种身份进来：
//!   * Windows —— 顶替客户端 `require` 的私有模块 `qq-proton.node`。它不在
//!     `application.json` 的哈希清单里，实测也没有签名或内容校验。这里先按
//!     「自身路径 + `.orig`」加载原模块、把调用原样转发，客户端功能一点不少，
//!     注册完成后再挂桥；
//!   * Linux —— 客户端没有可插的模块位，由部署写下的入口脚本
//!     `app_launcher/nk_entry.js` 直接 `require` 这个 `nk_bridge.node`。
//!     没有原模块可顶替，注册完直接挂桥，随后脚本再把控制权交回客户端原入口。
//!
//! 两边的桥完全一样：全程原生调用宿主的 N-API，不执行任何脚本、不往客户端
//! 目录投放 JS。不写注册表、不装服务、不建远程线程、不改任何受保护文件。
#![allow(non_snake_case)]
// cdylib 链接时会打印「正在创建库 xxx.lib」这类提示，属于链接器输出而非代码问题
#![allow(linker_messages)]

mod bridge;
/// 内联钩子只在 Windows 上有目标：Linux 客户端的合并没有这段 C++ 路径
#[cfg(windows)]
mod hook;
mod napi;
// 静默只对 Windows 有意义：Linux 客户端跑在无图形环境里，没有窗口要藏
#[cfg(windows)]
mod silence;
mod value;

use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

type NapiEnv = *mut c_void;
type NapiValue = *mut c_void;

// ------------------------------------------------------------------ Windows

/// `GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT`
#[cfg(windows)]
const GET_MODULE_BY_ADDRESS: u32 = 0x0000_0004 | 0x0000_0002;

#[cfg(windows)]
unsafe extern "system" {
    pub(crate) fn LoadLibraryW(name: *const u16) -> *mut c_void;
    pub(crate) fn GetProcAddress(module: *mut c_void, name: *const std::ffi::c_char)
    -> *mut c_void;
    pub(crate) fn GetModuleHandleW(name: *const u16) -> *mut c_void;
    fn GetModuleHandleExW(flags: u32, name: *const u16, out: *mut *mut c_void) -> i32;
    fn GetModuleFileNameW(module: *mut c_void, buf: *mut u16, size: u32) -> u32;
}

#[cfg(windows)]
pub(crate) fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(windows)]
pub(crate) fn narrow(text: &str) -> Vec<u8> {
    text.bytes().chain(std::iter::once(0)).collect()
}

/// 本模块自身的完整路径。
#[cfg(windows)]
fn own_path() -> Option<PathBuf> {
    let mut module: *mut c_void = std::ptr::null_mut();
    let address = own_path as *const () as *const u16;
    if unsafe { GetModuleHandleExW(GET_MODULE_BY_ADDRESS, address, &mut module) } == 0 {
        return None;
    }
    let mut buffer = vec![0u16; 1024];
    let len = unsafe { GetModuleFileNameW(module, buffer.as_mut_ptr(), buffer.len() as u32) };
    if len == 0 {
        return None;
    }
    buffer.truncate(len as usize);
    Some(PathBuf::from(String::from_utf16_lossy(&buffer)))
}

// -------------------------------------------------------------------- Linux

/// 本模块自身的完整路径：在 `/proc/self/maps` 里找覆盖自身地址的那一段。
///
/// 客户端会用绝对路径 `require` 我们，映射项里就是那个路径，不用猜。
#[cfg(unix)]
fn own_path() -> Option<PathBuf> {
    let address = own_path as *const () as usize;
    let maps = std::fs::read_to_string("/proc/self/maps").ok()?;
    for line in maps.lines() {
        // 形如 `7f8a2c000000-7f8a2c021000 r-xp 00000000 08:01 1234 /path/to/nk_bridge.node`
        let mut fields = line.split_whitespace();
        let Some(range) = fields.next() else { continue };
        let Some((start, end)) = range.split_once('-') else {
            continue;
        };
        let (Ok(start), Ok(end)) = (
            usize::from_str_radix(start, 16),
            usize::from_str_radix(end, 16),
        ) else {
            continue;
        };
        if address < start || address >= end {
            continue;
        }
        // 剩下的依次是权限、偏移、设备、inode，第 5 项才是文件路径（匿名映射没有）
        let rest: Vec<&str> = fields.collect();
        let Some(path) = rest.get(4) else { continue };
        if !path.starts_with('/') {
            continue;
        }
        // 文件被换掉后旧映射会带上这个后缀
        return Some(PathBuf::from(path.trim_end_matches(" (deleted)")));
    }
    None
}

// --------------------------------------------------------------------- 公共

/// 桥所在的目录：`<客户端 app 目录>\nekyra`（Linux 下是入口脚本旁边的 `nekyra`）。
pub(crate) fn home_dir() -> Option<PathBuf> {
    let path = own_path()?;
    Some(path.parent()?.join("nekyra"))
}

/// 加载原模块 `<自身路径>.orig`，只做一次。
#[cfg(windows)]
fn real_module() -> usize {
    static REAL: OnceLock<usize> = OnceLock::new();
    *REAL.get_or_init(|| {
        let Some(path) = own_path() else { return 0 };
        let mut original = path.into_os_string();
        original.push(".orig");
        let name = wide(&original.to_string_lossy());
        unsafe { LoadLibraryW(name.as_ptr()) as usize }
    })
}

/// 原模块里的某个导出地址。
#[cfg(windows)]
fn real_export(name: &str) -> usize {
    let module = real_module();
    if module == 0 {
        return 0;
    }
    unsafe {
        GetProcAddress(
            module as *mut c_void,
            narrow(name).as_ptr() as *const std::ffi::c_char,
        ) as usize
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn node_api_module_get_api_version_v1() -> i32 {
    #[cfg(windows)]
    {
        let address = real_export("node_api_module_get_api_version_v1");
        if address != 0 {
            let forward: extern "system" fn() -> i32 = unsafe { std::mem::transmute(address) };
            return forward();
        }
    }
    // 原模块不在（或 Linux 上没有原模块）时给一个当前 Node 都支持的版本号，
    // 别让宿主直接放弃加载
    8
}

#[unsafe(no_mangle)]
pub extern "system" fn napi_register_module_v1(env: NapiEnv, exports: NapiValue) -> NapiValue {
    // Windows 上先让原模块完成注册，客户端功能不受影响
    let result = forward_register(env, exports);
    // 再挂我们自己的桥
    bridge::start(env);
    result
}

/// 把注册转给原模块。Linux 上没有原模块，原样返回宿主给的 exports。
#[cfg(windows)]
fn forward_register(env: NapiEnv, exports: NapiValue) -> NapiValue {
    let address = real_export("napi_register_module_v1");
    if address == 0 {
        return exports;
    }
    let forward: extern "system" fn(NapiEnv, NapiValue) -> NapiValue =
        unsafe { std::mem::transmute(address) };
    forward(env, exports)
}

#[cfg(unix)]
fn forward_register(_env: NapiEnv, exports: NapiValue) -> NapiValue {
    exports
}

/// 供 `bridge` 判断目录用：桥自己就躺在客户端 app 目录里。
#[allow(dead_code)]
fn app_dir() -> Option<&'static Path> {
    static DIR: OnceLock<Option<PathBuf>> = OnceLock::new();
    DIR.get_or_init(|| own_path()?.parent().map(PathBuf::from))
        .as_deref()
}
