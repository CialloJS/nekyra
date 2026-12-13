//! 让客户端彻底安静：窗口一个都不显示。
//!
//! 客户端是 Electron 应用，登录窗与主窗都是 `BrowserWindow`（新版还可能是它的
//! 父类 `BaseWindow`）。接管之后所有交互都走 OneBot，窗口只剩「碍事」一个用途，
//! 所以新建即藏、永不显示。
//!
//! 只给 Windows 用。Linux 那边客户端本来就跑在无图形环境里（Xvfb 或纯无头），
//! 没有要藏的东西；硬去封显示方法反而让 Chromium 把页面当后台页节流，登录页
//! 连二维码都不去取，扫码永远等不到图。
//!
//! 两道保险：
//!
//!   * JS 层把 `show` / `showInactive` / `focus` / `setVisible` 换成空操作，
//!     并把已开出来的窗口藏掉 —— 窗口从创建那一刻起就不会露面；
//!   * 再挂一个守护线程，把本进程任何冒头的可见窗口按回去。万一客户端绕开
//!     这两个类直接显窗（或换了显示路径），也不至于漏。

use std::ffi::CString;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use crate::bridge;
use crate::napi::{self, CallInfo, Env, T_FUNCTION, Value};
use crate::value;

/// 窗口类：新版 Electron 的窗口可能建在 `BaseWindow` 上，两个都要管。
const CLASSES: [&str; 2] = ["BrowserWindow", "BaseWindow"];

/// 会让人看见窗口的方法，一律换成空操作。
const SILENCED: [&str; 4] = ["show", "showInactive", "focus", "setVisible"];

/// 守护线程隔多久扫一次可见窗口。
const GUARD_INTERVAL: Duration = Duration::from_millis(200);

/// `SW_HIDE`
const SW_HIDE: i32 = 0;

/// 守护线程要盯的进程：桥就在客户端主进程里，所以就是自己。
static TARGET: AtomicU32 = AtomicU32::new(0);

fn found() -> &'static Mutex<Vec<isize>> {
    static FOUND: OnceLock<Mutex<Vec<isize>>> = OnceLock::new();
    FOUND.get_or_init(|| Mutex::new(Vec::new()))
}

#[link(name = "user32")]
unsafe extern "system" {
    fn EnumWindows(callback: unsafe extern "system" fn(isize, isize) -> i32, param: isize) -> i32;
    fn GetWindowThreadProcessId(window: isize, pid: *mut u32) -> u32;
    fn IsWindowVisible(window: isize) -> i32;
    fn ShowWindow(window: isize, command: i32) -> i32;
}

/// 从 JS 层把窗口按下去，返回一句描述给日志。
pub fn apply(env: Env) -> Result<String, String> {
    let electron = bridge::require(env, "electron")?;
    let mut hidden = 0u32;
    let mut sealed = 0u32;

    for name in CLASSES {
        let Some(class) = value::named(env, electron, name) else {
            continue;
        };
        hidden += hide_all(env, class);
        let Some(proto) = value::named(env, class, "prototype") else {
            continue;
        };
        for method in SILENCED {
            if seal(env, proto, method).is_ok() {
                sealed += 1;
            }
        }
    }
    // 原型万一被客户端换掉，还有「一创建就藏」这条
    watch_created(env, electron)?;
    Ok(format!("藏了 {hidden} 个窗口，封住 {sealed} 个显示方法"))
}

/// 把本进程任何冒头的可见窗口按回去。JS 层失效时这是最后一道。
pub fn guard() {
    std::thread::spawn(|| {
        TARGET.store(std::process::id(), Ordering::Relaxed);
        loop {
            std::thread::sleep(GUARD_INTERVAL);
            for window in visible() {
                unsafe { ShowWindow(window, SW_HIDE) };
            }
        }
    });
}

/// 本进程当前可见的顶层窗口。
fn visible() -> Vec<isize> {
    if let Ok(mut list) = found().lock() {
        list.clear();
    }
    unsafe { EnumWindows(collect, 0) };
    found()
        .lock()
        .map(|mut list| std::mem::take(&mut *list))
        .unwrap_or_default()
}

unsafe extern "system" fn collect(window: isize, _param: isize) -> i32 {
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(window, &mut pid) };
    if pid == TARGET.load(Ordering::Relaxed) && unsafe { IsWindowVisible(window) } != 0 {
        if let Ok(mut list) = found().lock() {
            list.push(window);
        }
    }
    1
}

/// 藏掉这个类已经开出来的所有窗口。
fn hide_all(env: Env, class: Value) -> u32 {
    let Some(api) = napi::api() else { return 0 };
    let Some(all) = value::named(env, class, "getAllWindows") else {
        return 0;
    };
    if value::kind(env, all) != T_FUNCTION {
        return 0;
    }
    let Ok(list) = bridge::invoke(env, class, all, &[]) else {
        return 0;
    };
    let mut count = 0u32;
    if unsafe { (api.get_array_length)(env, list, &mut count) } != napi::OK {
        return 0;
    }
    for index in 0..count {
        let mut window: Value = std::ptr::null_mut();
        if unsafe { (api.get_element)(env, list, index, &mut window) } == napi::OK {
            hide(env, window);
        }
    }
    count
}

/// 藏一个窗口。
fn hide(env: Env, window: Value) {
    if let Some(method) = value::named(env, window, "hide") {
        let _ = bridge::invoke(env, window, method, &[]);
    }
}

/// 把 `object` 上的一个方法换成空操作。
///
/// Electron 的方法挂在 C++ 注册的原型上，`set_named_property` 遇到不可写的属性
/// 会静默失败，所以走 `Object.defineProperty` 明写可写、可重定义。
fn seal(env: Env, object: Value, name: &str) -> Result<(), String> {
    let api = napi::api().ok_or("N-API 未就绪")?;
    let key = CString::new(name).map_err(|e| e.to_string())?;
    let mut noop: Value = std::ptr::null_mut();
    if unsafe {
        (api.create_function)(
            env,
            key.as_ptr(),
            0,
            Some(crate::bridge::noop),
            std::ptr::null_mut(),
            &mut noop,
        )
    } != napi::OK
    {
        return Err(format!("造不了 {name}"));
    }

    let global = value::global(env).ok_or("拿不到全局对象")?;
    let object_class = value::named(env, global, "Object").ok_or("拿不到 Object")?;
    let define =
        value::named(env, object_class, "defineProperty").ok_or("拿不到 defineProperty")?;
    let field = value::string(env, name).ok_or("参数不合法")?;
    let argv = [object, field, descriptor(env, noop)?];
    bridge::invoke(env, object_class, define, &argv)?;
    Ok(())
}

/// `{ value, writable: true, configurable: true }`
fn descriptor(env: Env, noop: Value) -> Result<Value, String> {
    let api = napi::api().ok_or("N-API 未就绪")?;
    let mut out: Value = std::ptr::null_mut();
    if unsafe { (api.create_object)(env, &mut out) } != napi::OK {
        return Err("造不了属性描述符".into());
    }
    let mut yes: Value = std::ptr::null_mut();
    if unsafe { (api.get_boolean)(env, true, &mut yes) } != napi::OK {
        return Err("造不了布尔值".into());
    }
    for (name, item) in [("value", noop), ("writable", yes), ("configurable", yes)] {
        let key = CString::new(name).map_err(|e| e.to_string())?;
        unsafe { (api.set_named_property)(env, out, key.as_ptr(), item) };
    }
    Ok(out)
}

/// 挂 `browser-window-created`：新窗口一露头就藏。
fn watch_created(env: Env, electron: Value) -> Result<(), String> {
    let api = napi::api().ok_or("N-API 未就绪")?;
    let app = value::named(env, electron, "app").ok_or("electron 里没有 app")?;
    let on = value::named(env, app, "on").ok_or("app 上没有 on")?;
    let key = CString::new("browser-window-created").map_err(|e| e.to_string())?;
    let mut callback: Value = std::ptr::null_mut();
    if unsafe {
        (api.create_function)(
            env,
            key.as_ptr(),
            2,
            Some(on_created),
            std::ptr::null_mut(),
            &mut callback,
        )
    } != napi::OK
    {
        return Err("造不了窗口回调".into());
    }
    let event = value::string(env, "browser-window-created").ok_or("参数不合法")?;
    bridge::invoke(env, app, on, &[event, callback])?;
    Ok(())
}

/// `browser-window-created` 的回调，参数是 `(事件, 窗口)`。
unsafe extern "system" fn on_created(env: Env, info: CallInfo) -> Value {
    let Some(api) = napi::api() else {
        return value::undefined(env);
    };
    let mut argc = 2usize;
    let mut argv = [std::ptr::null_mut() as Value; 2];
    unsafe {
        (api.get_cb_info)(
            env,
            info,
            &mut argc,
            argv.as_mut_ptr(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    if argc >= 2 {
        hide(env, argv[1]);
    }
    value::undefined(env)
}
