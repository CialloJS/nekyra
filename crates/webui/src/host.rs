//! 主机资源：CPU、内存、本进程占用、磁盘。
//!
//! 控制台总览要显示「这台机器现在累不累」，这些值系统接口各平台各不相同，
//! 交给 `sysinfo` 统一；我们只保留一个全局 `System` 反复刷新——每次都新建
//! 会把 CPU 采样的基线清零，读出来永远是 0。
//!
//! 数字一律给字节与百分比的原值，单位换算交给前端：这样接口不需要跟着
//! 前端改显示方式而改。

use std::sync::{LazyLock, Mutex};

use serde_json::{Value, json};
use sysinfo::{Disks, Pid, ProcessesToUpdate, System};

/// 全局采样器。`Mutex` 是因为 `System` 的刷新要 `&mut self`，
/// 而控制台可能有几个标签页同时在轮询。
static SYSTEM: LazyLock<Mutex<System>> = LazyLock::new(|| Mutex::new(System::new()));

/// 此刻的主机资源快照。
pub fn snapshot() -> Value {
    let mut system = SYSTEM.lock().unwrap();
    system.refresh_cpu_usage();
    system.refresh_memory();

    // 本进程常驻内存：光看系统总占用分不清「是我们吃的还是别人吃的」
    let pid = Pid::from_u32(std::process::id());
    system.refresh_processes(ProcessesToUpdate::Some(&[pid]), true);
    let process = system.process(pid);
    let process_memory = process.map(|item| item.memory()).unwrap_or(0);
    let process_virtual = process.map(|item| item.virtual_memory()).unwrap_or(0);

    let (disk_total, disk_free) = disk_usage();

    // sysinfo 的占用率是 f32：直接序列化会带出 73.59999847… 这种精度残渣，
    // 先升到 f64 再舍入到一位小数。
    let usage = |raw: f32| ((raw as f64) * 10.0).round() / 10.0;

    // 每个核心的占用：前端画成核心小方块，一格一核
    let cpus: Vec<Value> = system
        .cpus()
        .iter()
        .map(|core| json!(usage(core.cpu_usage())))
        .collect();

    json!({
        // 首次采样没有上一帧做差，会是 0，第二次起才准
        "cpu": usage(system.global_cpu_usage()),
        "cores": system.cpus().len(),
        "cpus": cpus,
        "memory_used": system.used_memory(),
        "memory_total": system.total_memory(),
        "pid": std::process::id(),
        "process_memory": process_memory,
        "process_virtual": process_virtual,
        "disk_total": disk_total,
        "disk_free": disk_free,
    })
}

/// 磁盘：优先取可执行文件所在的那个分区，取不到就退回第一块。
fn disk_usage() -> (u64, u64) {
    let disks = Disks::new_with_refreshed_list();
    let exe = std::env::current_exe().ok();
    let picked = exe
        .as_ref()
        .and_then(|path| {
            disks
                .iter()
                .find(|disk| path.starts_with(disk.mount_point()))
        })
        .or_else(|| disks.iter().next());
    match picked {
        Some(disk) => (disk.total_space(), disk.available_space()),
        None => (0, 0),
    }
}
