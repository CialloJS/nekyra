//! 投放与拉起：把桥放进客户端目录，然后把客户端叫起来。
//!
//! 桥要进到客户端主进程里，各平台的路子不一样：
//!   * Windows 上客户端会 `require` 私有模块 `qq-proton.node`，它不在哈希清单里，
//!     于是把代理 DLL 顶到那个位置（见 `windows`）；
//!   * Linux 上客户端只从 `package.json` 的 `main` 启动，没有可插的模块位，
//!     于是把 `main` 指到我们自己的入口脚本，再由脚本交回原入口（见 `linux`）。
//!
//! 两边都只动客户端本来就不校验的东西：受签名保护的 `application.asar` /
//! `application.json` / `major.node` / `wrapper.node` 一个字节都不改，
//! 删掉新增的东西即回到出厂状态。

use std::path::{Path, PathBuf};

use nekyra_core::{Error, Result};
use serde_json::{Value, json};

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::*;

#[cfg(unix)]
mod linux;
#[cfg(unix)]
pub use linux::*;

/// 桥在客户端里装好后的文件名，两个平台的落点不一样：
/// Windows 顶替客户端会 `require` 的私有模块 `qq-proton.node`，
/// Linux 是入口脚本（`app_launcher/nk_entry.js`）旁边被 `require` 的桥模块。
#[cfg(windows)]
pub const PROTON: &str = "qq-proton.node";
#[cfg(unix)]
pub const PROTON: &str = "nk_bridge.node";

/// 从客户端可执行文件推断出 `resources/app`。
///
/// 新版把 app 放在 `versions/<版本>/resources/app`（支持多版本共存），取最新的
/// 那份；老版与 Linux 版直接放在 `resources/app`。
pub fn locate_app(exe: &Path, override_dir: &str) -> Result<PathBuf> {
    if !override_dir.trim().is_empty() {
        return ensure_app(Path::new(override_dir.trim()));
    }

    let root = exe
        .parent()
        .ok_or_else(|| Error::Qqnt("客户端路径没有上级目录".into()))?;
    let versions = root.join("versions");
    let mut best: Option<(Vec<u32>, PathBuf)> = None;
    if let Ok(entries) = std::fs::read_dir(&versions) {
        for entry in entries.flatten() {
            let dir = entry.path().join("resources").join("app");
            if !dir.join("application.asar").is_file() {
                continue;
            }
            // 版本号按数字段比较，9.9.37-54395 这种形状也能排对
            let rank: Vec<u32> = entry
                .file_name()
                .to_string_lossy()
                .split(|c: char| !c.is_ascii_digit())
                .filter(|part| !part.is_empty())
                .filter_map(|part| part.parse().ok())
                .collect();
            if best
                .as_ref()
                .map(|(current, _)| rank > *current)
                .unwrap_or(true)
            {
                best = Some((rank, dir));
            }
        }
    }

    if let Some((_, dir)) = best {
        return Ok(dir);
    }
    ensure_app(&root.join("resources").join("app"))
        .map_err(|_| Error::Qqnt("没找到客户端版本目录，请在配置 qqnt.app_dir 里指定".into()))
}

fn ensure_app(dir: &Path) -> Result<PathBuf> {
    if dir.join("application.asar").is_file() && dir.join("package.json").is_file() {
        return Ok(dir.to_path_buf());
    }
    Err(Error::Qqnt(format!(
        "{} 不像是客户端的 app 目录",
        dir.display()
    )))
}

/// 客户端里装着的桥，是不是当前这份构建。
///
/// 桥是客户端启动时 `require` 进进程的，进程不重启就一直跑旧代码：改了桥却没
/// 重启客户端，日志里只会冒出一堆「未知动作」，白查半天。所以复用之前比字节。
pub fn bridge_current(app_dir: &Path, proxy: &Path) -> bool {
    let installed = app_dir.join(PROTON);
    match (std::fs::read(&installed), std::fs::read(proxy)) {
        (Ok(installed), Ok(built)) => installed == built,
        _ => false,
    }
}

/// 往桥目录写 `boot.json`：客户端结构、通道端口、自己人凭证全在这里。
fn write_boot(app_dir: &Path, home: &Path, port: u16, silent: bool, instance: &Path) -> Result<()> {
    std::fs::create_dir_all(home)
        .map_err(|e| Error::Qqnt(format!("创建 {} 失败: {e}", home.display())))?;

    let boot = json!({
        "host": "127.0.0.1",
        "port": port,
        // 客户端 app 目录：桥从这里按名字找 wrapper.node
        "dir": app_dir.to_string_lossy(),
        "log": home.join("boot.log").to_string_lossy(),
        // 桥据此决定要不要把客户端窗口藏起来
        "silent": silent,
        // 命令行里带这个目录的进程才是我们拉起的实例，桥据此放行
        "instance": instance.to_string_lossy(),
        "roots": roots(),
    });
    std::fs::write(home.join("boot.json"), serde_json::to_string_pretty(&boot)?)
        .map_err(|e| Error::Qqnt(format!("写入桥配置失败: {e}")))
}

/// 客户端里的根对象。桥脚本不认识客户端结构，这些全部由宿主给出：
/// 从哪个模块取、类叫什么、怎么拿到实例、按什么顺序试。
///
/// 会话 id 实测是 `nt_1`，客户端多开时依次往后，所以按序试到取到为止；
/// 登录服务不在会话上，挂在 wrapper 的静态入口后面。
fn roots() -> Value {
    // 客户端每登录一次就往后排一个会话（`nt_1`…`nt_9`），顺序只用来兜底：
    // 真正用哪个由桥自己试出来（`pick`），只有正在登录的那个被初始化过。
    // 上限放宽到 32：多登几次就会排到两位数，试一个空会话的代价可以忽略。
    let attempts: Vec<Value> = (1..=32)
        .map(|index| json!({ "call": "getNTWrapperSession", "args": [format!("nt_{index}")] }))
        .collect();

    json!({
        "session": {
            "module": "wrapper.node",
            "factory": "NodeIQQNTWrapperSession",
            "attempts": attempts,
            "pick": true,
        },
        "login": {
            "module": "wrapper.node",
            "factory": "NodeIKernelLoginService",
            "attempts": [{ "call": "get", "args": [] }],
        },
        // 富媒体发送要把文件搬进客户端自己的数据目录，只有这个工具类能干
        "util": {
            "module": "wrapper.node",
            "factory": "NodeQQNTWrapperUtil",
            "attempts": [{ "call": "get", "args": [] }],
            // 这个版本的 NodeQQNTWrapperUtil 没有 get()：copyFile 等是类上的静态方法，
            // 直接用类本身当根（`direct`），否则整个 util 根会取不到（富媒体发送全挂）
            "direct": true,
        },
    })
}
