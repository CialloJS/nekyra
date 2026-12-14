//! Linux 投放：客户端没有可插的模块位，只能改它自己的启动入口。
//!
//! 客户端启动时读 `resources/app/package.json` 的 `main`，然后 `require` 那个
//! 文件。于是把 `main` 指到我们自己的 `app_launcher/nk_entry.js`：脚本先加载
//! 桥（`nk_bridge.node`），再把控制权交回客户端原来的入口 —— 客户端照常启动，
//! 我们只搭了个便车。
//!
//! 实测客户端不校验 `main` 指向哪里（`application.json` 里那份哈希只在别处用），
//! 原文件留底成 `package.json.nekyra`，删掉新增的东西即回到出厂状态。

use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use nekyra_core::{Error, Result};

use super::{PROTON, write_boot};

/// 我们的入口脚本：客户端从 `package.json` 的 `main` 找到它。
pub const ENTRY: &str = "nk_entry.js";
/// 入口脚本所在的目录，与客户端自带的 `app_launcher` 同一个地方。
const LAUNCHER: &str = "app_launcher";
/// `package.json` 的留底。
const BACKUP: &str = "package.json.nekyra";
/// 客户端原来的入口（`package.json` 里的 `main` 形状），留底取不到时兜底。
const ORIGINAL_MAIN: &str = "./application.asar/app_launcher/index.js";

/// 入口脚本。`__MAIN__` 由部署时替换成客户端原来的入口。
///
/// 桥加载失败绝不能把客户端弄坏：出问题只写一行日志，然后照常走原入口。
const ENTRY_SCRIPT: &str = r#"// Nekyra 入口：先挂桥，再把控制权交回客户端原来的入口。
const path = require('path');
const fs = require('fs');

const here = __dirname;
try {
  require(path.join(here, 'nk_bridge.node'));
} catch (error) {
  try {
    fs.appendFileSync(path.join(here, 'nekyra', 'boot.log'), '[entry] 桥加载失败: ' + (error && error.stack ? error.stack : error) + '\n');
  } catch (_) {}
}

require(path.join(here, '..', __MAIN__));
"#;

unsafe extern "C" {
    /// 新建会话：客户端脱离我们的终端，我们退出也不连累它。
    fn setsid() -> i32;
    /// 给进程发信号：关掉多开的客户端用。
    fn kill(pid: i32, signal: i32) -> i32;
}

/// 礼貌关：让客户端自己收尾。
const SIGTERM: i32 = 15;
/// 不走就强杀。
const SIGKILL: i32 = 9;

/// 留空时按常见安装位置探测客户端：官方 deb 装在 `/opt/QQ`。
pub fn detect_exe() -> Option<PathBuf> {
    ["/opt/QQ/qq", "/opt/qq/qq"]
        .into_iter()
        .map(PathBuf::from)
        .find(|path| path.is_file())
}

/// 客户端自己的数据目录：与用户那个 QQ 的 profile 完全分开。
///
/// 配置留空时落在 `$XDG_CONFIG_HOME/nekyra/qqnt`（默认 `~/.config`）。
/// 这份目录同时充当「自己人」的凭证：命令行里带它的进程才是我们拉起的实例。
pub fn data_dir(configured: &str) -> Result<PathBuf> {
    let dir = if configured.trim().is_empty() {
        let base = std::env::var("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|_| std::env::var("HOME").map(|home| PathBuf::from(home).join(".config")))
            .unwrap_or_else(|_| std::env::temp_dir());
        base.join("nekyra").join("qqnt")
    } else {
        PathBuf::from(configured.trim())
    };
    std::fs::create_dir_all(&dir)
        .map_err(|e| Error::Qqnt(format!("创建 {} 失败: {e}", dir.display())))?;
    Ok(dir)
}

/// 读一个进程的命令行。
///
/// WSL 的 `/proc/<pid>/cmdline` 有时不给 NUL 分隔，整条命令行是一个空格连起来的
/// 字符串（按 NUL 切会切出 `qqdata` 这种假名字）。所以先把 NUL 换成空格再按空白
/// 切词 —— 两种形状都能取到真正的可执行文件路径。
fn argv_of(pid: u32) -> Option<Vec<String>> {
    let raw = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
    let line = String::from_utf8_lossy(&raw).replace('\0', " ");
    let argv: Vec<String> = line.split_whitespace().map(str::to_string).collect();
    (!argv.is_empty()).then_some(argv)
}

/// 所有「命令行里带我们数据目录」的客户端主进程。
///
/// 用户自己也开着 QQ（同一个可执行文件），只按进程名找会把他的实例当成我们的，
/// 于是既不拉起自己的，还会去接管用户正在用的那个 —— 必须按数据目录认人。
/// 返回多个说明之前拉重了：客户端没有单实例保护，多开既抢同一个桥端口，
/// 又会让桥挂到已经登出/被顶掉的那个实例上，表现就是「监听挂上了却永远没消息」。
pub fn instances(exe: &Path, instance: &Path) -> Vec<u32> {
    let Some(want) = exe
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
    else {
        return Vec::new();
    };
    let marker = instance.to_string_lossy().trim_end_matches('/').to_string();
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for entry in entries.flatten() {
        let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() else {
            continue;
        };
        let Some(argv) = argv_of(pid) else { continue };
        // 子进程（zygote / gpu / utility）也带同一个数据目录，靠 `--type=` 排掉
        let is_main = argv.iter().all(|arg| !arg.starts_with("--type="));
        let is_client = argv
            .first()
            .and_then(|first| {
                Path::new(first)
                    .file_name()
                    .map(|name| name.to_string_lossy() == want)
            })
            .unwrap_or(false);
        if is_main && is_client && argv.iter().any(|arg| arg.contains(&marker)) {
            found.push(pid);
        }
    }
    found.sort_unstable();
    found
}

/// 关掉一个客户端实例：先礼后兵，超时就强杀。
pub fn stop(pid: u32) -> bool {
    unsafe {
        if kill(pid as i32, SIGTERM) != 0 {
            return false;
        }
    }
    for _ in 0..30 {
        std::thread::sleep(std::time::Duration::from_millis(100));
        if !Path::new(&format!("/proc/{pid}")).exists() {
            return true;
        }
    }
    unsafe { kill(pid as i32, SIGKILL) != 0 }
}

/// Linux 没有独立桌面可用：窗口要么在用户屏幕上，要么在虚拟屏里。
/// 所以这里恒为假，静默一律走桥里的封窗。
pub fn isolated() -> bool {
    false
}

/// 拉起客户端：独立会话、无控制台，我们退出或按 Ctrl+C 都不连累它。
///
/// `hide` 只在 Windows 上有意义（独立桌面），这里收下不用。
pub fn launch(exe: &Path, args: &[String], _hide: bool) -> Result<u32> {
    let mut command = Command::new(exe);
    command.args(args);
    if let Some(dir) = exe.parent() {
        command.current_dir(dir);
    }
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    unsafe {
        command.pre_exec(|| {
            setsid();
            Ok(())
        });
    }
    let child = command
        .spawn()
        .map_err(|e| Error::Qqnt(format!("拉起客户端失败: {e}")))?;
    let pid = child.id();
    tracing::info!(pid, exe = %exe.display(), "客户端已拉起");
    Ok(pid)
}

/// 桥模块的来源：配置优先，默认取可执行文件同目录的 `libnekyra_proton.so`。
pub fn proxy_source(configured: &str) -> Result<PathBuf> {
    let path = if configured.trim().is_empty() {
        std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(|dir| dir.join("libnekyra_proton.so")))
            .ok_or_else(|| Error::Qqnt("定位可执行文件失败".into()))?
    } else {
        PathBuf::from(configured.trim())
    };

    if path.is_file() {
        Ok(path)
    } else {
        Err(Error::Qqnt(format!(
            "桥模块不存在: {}（先执行 cargo build -p nekyra-proton）",
            path.display()
        )))
    }
}

/// 投放：写桥配置与入口脚本，再把 `package.json` 的 `main` 指过去。
///
/// `silent` 是跨平台统一的参数：Linux 客户端跑在无图形环境里，桥不理会它。
pub fn deploy(app_dir: &Path, port: u16, silent: bool, instance: &Path) -> Result<PathBuf> {
    let launcher = app_dir.join(LAUNCHER);
    std::fs::create_dir_all(&launcher)
        .map_err(|e| Error::Qqnt(format!("创建 {} 失败: {e}", launcher.display())))?;
    // 桥按「自身目录 + nekyra」找配置，所以桥配置落在入口脚本旁边
    let home = launcher.join("nekyra");
    write_boot(app_dir, &home, port, silent, instance)?;

    let original = point_main(app_dir)?;
    let main = serde_json::to_string(&original)?;
    let script = ENTRY_SCRIPT.replace("__MAIN__", &main);
    std::fs::write(launcher.join(ENTRY), script)
        .map_err(|e| Error::Qqnt(format!("写入入口脚本失败: {e}")))?;
    Ok(home)
}

/// 把桥模块放到入口脚本旁边。
///
/// 运行中的客户端已经把旧模块映射进内存，直接覆写会拿到 `ETXTBSY`，
/// 所以先写临时文件再改名 —— 换的是目录项，老进程继续用老映像。
pub fn deploy_proton(app_dir: &Path, proxy: &Path) -> Result<PathBuf> {
    let target = app_dir.join(LAUNCHER).join(PROTON);
    if std::fs::read(&target).ok() == std::fs::read(proxy).ok() {
        return Ok(target);
    }

    let staging = target.with_extension("node.new");
    std::fs::copy(proxy, &staging).map_err(|e| Error::Qqnt(format!("投放桥模块失败: {e}")))?;
    std::fs::rename(&staging, &target).map_err(|e| Error::Qqnt(format!("替换桥模块失败: {e}")))?;
    Ok(target)
}

/// 把 `package.json` 的 `main` 指到我们的入口，返回客户端原来的入口。
///
/// 原文件只在改之前留底一次：留底里的 `main` 永远是客户端自己的。
fn point_main(app_dir: &Path) -> Result<String> {
    let file = app_dir.join("package.json");
    let text = std::fs::read_to_string(&file)
        .map_err(|e| Error::Qqnt(format!("读取 {} 失败: {e}", file.display())))?;
    let mut package: serde_json::Value = serde_json::from_str(&text)
        .map_err(|e| Error::Qqnt(format!("解析 {} 失败: {e}", file.display())))?;

    let want = format!("./{LAUNCHER}/{ENTRY}");
    let current = package
        .get("main")
        .and_then(|main| main.as_str())
        .unwrap_or_default()
        .to_string();
    if current == want {
        // 已经部署过：原入口从留底里取
        let backup = std::fs::read_to_string(app_dir.join(BACKUP)).unwrap_or_default();
        let original = serde_json::from_str::<serde_json::Value>(&backup)
            .ok()
            .and_then(|old| {
                old.get("main")
                    .and_then(|main| main.as_str())
                    .map(str::to_string)
            })
            .unwrap_or_else(|| ORIGINAL_MAIN.to_string());
        return Ok(original);
    }

    let original = if current.is_empty() {
        ORIGINAL_MAIN.to_string()
    } else {
        current
    };
    std::fs::copy(&file, app_dir.join(BACKUP))
        .map_err(|e| Error::Qqnt(format!("备份 package.json 失败: {e}")))?;

    package["main"] = serde_json::Value::String(want);
    let mut output = serde_json::to_string_pretty(&package)?;
    output.push('\n');
    std::fs::write(&file, output)
        .map_err(|e| Error::Qqnt(format!("改写 package.json 失败: {e}")))?;
    Ok(original)
}
