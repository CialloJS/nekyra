//! 日志环形缓冲：控制台「日志」页要能翻最近几百行，可日志本来是直接打到终端的。
//!
//! 办法是给 `tracing` 换一个 writer：同一条记录照旧打到终端，另外留一份进内存。
//! 不额外加 layer，免得和 `fmt` 那套现成配置（颜色、过滤、target）打架。

use std::collections::VecDeque;
use std::io::{self, Write};
use std::sync::{LazyLock, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;

/// 最多留多少行：再多就把最老的挤出去。控制台只需要看最近这一段。
const CAPACITY: usize = 2_000;

/// 一行日志。
#[derive(Clone, Serialize)]
pub struct LogLine {
    /// 记下来的时刻（Unix 毫秒），前端按本地时区渲染
    pub time: u64,
    /// 去掉颜色转义后的正文
    pub text: String,
}

static LINES: LazyLock<Mutex<VecDeque<LogLine>>> = LazyLock::new(|| Mutex::new(VecDeque::new()));

/// 最近的日志，按时间正序（老的在前）。
pub fn recent(limit: usize) -> Vec<LogLine> {
    let guard = lock();
    let skip = guard.len().saturating_sub(limit);
    guard.iter().skip(skip).cloned().collect()
}

/// 清空缓冲：控制台上的「清空」按钮。
pub fn clear() {
    lock().clear();
}

/// 锁中毒也照常用：这里只是丢几行日志，不值得把整个进程带崩。
fn lock() -> std::sync::MutexGuard<'static, VecDeque<LogLine>> {
    match LINES.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// 交给 `tracing_subscriber::fmt().with_writer(...)` 的 writer。
pub fn writer() -> LogWriter {
    LogWriter
}

#[derive(Clone, Copy)]
pub struct LogWriter;

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for LogWriter {
    type Writer = LogSink;

    fn make_writer(&'a self) -> Self::Writer {
        LogSink
    }
}

pub struct LogSink;

impl Write for LogSink {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        // 终端照旧：先写出去，缓冲出问题也不能让日志消失
        let _ = io::stdout().write_all(buf);
        let plain = strip_ansi(&String::from_utf8_lossy(buf));
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|span| span.as_millis() as u64)
            .unwrap_or(0);
        let mut guard = lock();
        // 一条记录可能分几次 write 过来，按行切开逐行存
        for line in plain.split('\n') {
            let line = line.trim_end_matches('\r');
            if line.trim().is_empty() {
                continue;
            }
            if guard.len() >= CAPACITY {
                guard.pop_front();
            }
            guard.push_back(LogLine {
                time: now,
                text: line.to_string(),
            });
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        io::stdout().flush()
    }
}

/// 去掉 ANSI 颜色序列：终端要色，网页里是纯文本。
fn strip_ansi(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            out.push(c);
            continue;
        }
        // ESC 后面跟 '[' 才是一段颜色：跳到收尾字母为止
        if chars.peek() == Some(&'[') {
            chars.next();
            for c in chars.by_ref() {
                if c.is_ascii_alphabetic() {
                    break;
                }
            }
        }
    }
    out
}
