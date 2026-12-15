//! 宿主侧的本地通道。
//!
//! 客户端内的启动桥主动连过来，之后双向往来 NDJSON：
//!   请求  {"id":1,"action":"invoke","args":{...}}
//!   应答  {"id":1,"ok":true,"data":...}
//!   事件  {"kind":"event","name":"...","data":[...]}
//! 只监听回环地址，不对外暴露端口。

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::Mutex as StdMutex;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use nekyra_core::{Error, Result};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::tcp::OwnedWriteHalf;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Mutex, broadcast, oneshot, watch};

type Reply = std::result::Result<Value, String>;

/// 桥离开多久算掉线：重连间隔是 1 秒，抖动几拍不算。
const OFFLINE: Duration = Duration::from_secs(30);

/// 桥说「会话还没初始化」时用的那句话，用来认出 `Error::NotReady`。
///
/// 这是跟 `crates/proton/src/bridge.rs` 的 `NOT_READY` 对好的同一句约定：
/// proton 是注入客户端的独立模块，两个 crate 不共享常量，改一边要同步改另一边。
const NOT_READY: &str = "客户端还没就绪";

/// 桥断开时回给还在等的请求那句话：它们不会再有回音了。
///
/// 跟 `NOT_READY` 一样是句约定：认得出来就归成「接管失败」而不是「协议错误」。
const LINK_GONE: &str = "客户端桥已断开";

/// 心跳多久看一次。
const BEAT: Duration = Duration::from_secs(15);

pub struct Channel {
    /// 当前写入端连同连接序号：新连接接管，旧连接断开时不能把新连接清掉
    writer: Mutex<Option<(u64, OwnedWriteHalf)>>,
    next_conn: AtomicU64,
    /// 还没兑现的请求：id → 等结果的那一头。
    ///
    /// 用普通锁而不是异步锁：摘等待位是个同步动作，要在 `Drop` 里做
    /// （见 `Waiting`），而 `Drop` 里没法 `.await`。
    pending: StdMutex<HashMap<u64, oneshot::Sender<Reply>>>,
    events: broadcast::Sender<Value>,
    hello: broadcast::Sender<Value>,
    handshake: StdMutex<Option<Value>>,
    next_id: AtomicU64,
    /// 最近一次桥有动静的毫秒时刻，0 表示还没连过
    alive: AtomicI64,
    /// 掉线告警已经喊过，重连成功前不再重复
    offline: AtomicBool,
    /// 桥在线与否：连上就是 true，断开就是 false。
    ///
    /// OneBot 那边订阅它：桥没了，下游连接就该跟着断，不能留一个只会推心跳、
    /// 问不动客户端的空壳。
    link: watch::Sender<bool>,
}

impl Channel {
    /// 先占住端口，再去拉起客户端；顺序不能反，否则桥连过来会扑空。
    pub async fn listen(port: u16) -> Result<Arc<Self>> {
        let listener = TcpListener::bind(("127.0.0.1", port))
            .await
            .map_err(|e| Error::Qqnt(format!("监听通道端口 {port} 失败: {e}")))?;

        let (events, _) = broadcast::channel(256);
        let (hello, _) = broadcast::channel(8);
        let (link, _) = watch::channel(false);
        let channel = Arc::new(Self {
            writer: Mutex::new(None),
            next_conn: AtomicU64::new(1),
            pending: StdMutex::new(HashMap::new()),
            events,
            hello,
            handshake: StdMutex::new(None),
            next_id: AtomicU64::new(1),
            alive: AtomicI64::new(0),
            offline: AtomicBool::new(false),
            link,
        });

        let weak = Arc::downgrade(&channel);
        tokio::spawn(async move {
            loop {
                let Ok((stream, peer)) = listener.accept().await else {
                    break;
                };
                let Some(current) = weak.upgrade() else { break };
                current.touch();
                // 抖动时桥会连了又断，连入与断开只留痕，不往日志里刷
                tracing::trace!(%peer, "客户端桥已连入");
                tokio::spawn(current.serve(stream));
            }
        });

        Ok(channel)
    }

    async fn serve(self: Arc<Self>, stream: TcpStream) {
        let conn = self.next_conn.fetch_add(1, Ordering::Relaxed);
        let since = tokio::time::Instant::now();
        let (read, write) = stream.into_split();
        *self.writer.lock().await = Some((conn, write));
        self.link.send_replace(true);

        let mut lines = BufReader::new(read).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            self.touch();
            self.handle(&line).await;
        }

        // 只有自己还占着写入端时才清空，避免旧连接把新连接踢掉
        {
            let mut guard = self.writer.lock().await;
            if matches!(guard.as_ref(), Some((id, _)) if *id == conn) {
                *guard = None;
                // 桥走了：还在等的请求不会再有回音，立刻回一句失败，
                // 别让调用方干等满 30 秒超时
                for (_, sender) in self.pending.lock().unwrap().drain() {
                    let _ = sender.send(Err(LINK_GONE.to_string()));
                }
                // 通知 OneBot 那边：客户端不在了，下游连接该跟着断
                self.link.send_replace(false);
            }
        }
        tracing::trace!(
            conn,
            held_ms = since.elapsed().as_millis() as u64,
            "客户端桥断开"
        );
    }

    /// 桥还连着没有。
    ///
    /// 「客户端还在不在跑」不能只看进程：客户端主进程的命令行读不出来，
    /// 按命令行认人的扫描会漏掉它。桥连得上才是硬证据 —— 它断了会自己重连。
    pub async fn connected(&self) -> bool {
        self.writer.lock().await.is_some()
    }

    /// 订阅桥的在线状态：连上为 true，断开为 false。
    ///
    /// 给 OneBot 端点用：客户端退出后桥就断了，下游连接得跟着断，
    /// 不能让它们挂在一个问不动客户端的空壳上。
    pub fn link(&self) -> watch::Receiver<bool> {
        self.link.subscribe()
    }

    /// 桥连上来时报的那份身份（pid 等）；还没连过就是 `None`。
    ///
    /// 只说明「上次连上来的那个是谁」，要判断现在还连着得配 `connected`。
    pub fn handshake(&self) -> Option<Value> {
        self.handshake.lock().unwrap().clone()
    }

    /// 等桥断开：进程退掉之后才会断，重新投放前要等它断干净。
    ///
    /// 返回 true 表示在时限内断了；超时还连着说明那个客户端没退掉。
    pub async fn wait_offline(&self, timeout: Duration) -> bool {
        let deadline = tokio::time::Instant::now() + timeout;
        while tokio::time::Instant::now() < deadline {
            if !self.connected().await {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        !self.connected().await
    }

    /// 桥有动静：连入、来报文都算。
    fn touch(&self) {
        self.alive.store(now_ms(), Ordering::Relaxed);
    }

    /// 桥多久没动静了；从没连过给一个很大的数。
    fn idle(&self) -> u64 {
        match self.alive.load(Ordering::Relaxed) {
            0 => u64::MAX,
            last => now_ms().saturating_sub(last) as u64,
        }
    }

    /// 心跳：桥断了不刷屏，只有久连不上才喊一次，恢复时再说一句。
    pub async fn heartbeat(&self) {
        loop {
            tokio::time::sleep(BEAT).await;
            let connected = self.writer.lock().await.is_some();
            if connected {
                if self.offline.swap(false, Ordering::Relaxed) {
                    tracing::info!("客户端桥已重连");
                }
                continue;
            }
            let idle = self.idle();
            if idle < OFFLINE.as_millis() as u64 {
                continue;
            }
            if !self.offline.swap(true, Ordering::Relaxed) {
                let seconds = if idle == u64::MAX { 0 } else { idle / 1000 };
                tracing::warn!(offline_s = seconds, "客户端桥离线，等它重连");
            }
        }
    }

    async fn handle(&self, line: &str) {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            tracing::debug!(line, "无法解析的通道报文");
            return;
        };

        match value.get("kind").and_then(Value::as_str) {
            Some("hello") => {
                // 同一个客户端重连时 pid 不变；变了说明有第二个实例也连上来了。
                // 两个实例共用一份 profile 会互相把对方踢下线（会话服务跟着失效），
                // 而且新连接会顶掉旧连接的写入端 —— 表现就是桥连了又断、一直抖。
                let pid = value.get("pid").and_then(Value::as_u64);
                let previous = self
                    .handshake
                    .lock()
                    .unwrap()
                    .as_ref()
                    .and_then(|old| old.get("pid").and_then(Value::as_u64));
                if let (Some(old), Some(new)) = (previous, pid) {
                    if old != new {
                        tracing::warn!(
                            old_pid = old,
                            new_pid = new,
                            "另一个客户端实例接管了桥，两个实例会互相踢"
                        );
                    }
                }
                *self.handshake.lock().unwrap() = Some(value.clone());
                let _ = self.hello.send(value);
            }
            // 异步调用的兑现报文：桥挂完 Promise 回调后，等它落定才发这条
            Some("resolve") => {
                let Some(id) = value.get("id").and_then(Value::as_u64) else {
                    return;
                };
                let Some(sender) = self.pending.lock().unwrap().remove(&id) else {
                    tracing::debug!(id, "通道兑现报文：没有等待者，丢弃");
                    return;
                };
                let reply = match value.get("error").and_then(Value::as_str) {
                    Some(error) => Err(error.to_string()),
                    None => Ok(value.get("data").cloned().unwrap_or(Value::Null)),
                };
                let _ = sender.send(reply);
            }
            // 事件类载荷：桥用 kind 区分「客户端原始事件 / 内核原始消息 / 统一事件」，
            // 只要没带 id 就是单向推送，一律进事件流，不能当应答处理掉。
            Some(_) if value.get("id").is_none() => {
                let _ = self.events.send(value);
            }
            _ => {
                let Some(id) = value.get("id").and_then(Value::as_u64) else {
                    return;
                };
                let ok = value.get("ok").and_then(Value::as_bool).unwrap_or(false);
                // 桥说「还在等 Promise」：真正的结果随后由 resolve 报文送来，
                // 这时候不能把等待者放走，否则异步接口全部拿不到值
                if ok
                    && value
                        .get("data")
                        .and_then(|data| data.get("$pending"))
                        .is_some()
                {
                    return;
                }
                let Some(sender) = self.pending.lock().unwrap().remove(&id) else {
                    tracing::debug!(id, ok, "通道应答：没有等待者，丢弃");
                    return;
                };
                let reply = if ok {
                    Ok(value.get("data").cloned().unwrap_or(Value::Null))
                } else {
                    Err(value
                        .get("error")
                        .and_then(Value::as_str)
                        .unwrap_or("未知错误")
                        .to_string())
                };
                let _ = sender.send(reply);
            }
        }
    }

    /// 等客户端把桥连上来。
    ///
    /// 桥是客户端里的原生模块自己连上来的，连上来的未必是我们刚拉起的那个实例：
    /// 同一份数据目录下可能还有几个正在退出的旧实例，它们会抢先连上来。那种握手
    /// 必须丢掉 —— 认了它，监听就挂在了一个已经死掉的进程上，看着「挂上了」却
    /// 永远没消息。`want_pid` 就是用来对号的；`None` 表示谁来都认。
    pub async fn wait_ready(&self, timeout_ms: u64, want_pid: Option<u32>) -> Result<Value> {
        let deadline = tokio::time::Instant::now() + Duration::from_millis(timeout_ms);
        let mut receiver = self.hello.subscribe();
        loop {
            // 已经握手过的那份先取走：取走即清空，对不上号就丢掉再等新的。
            // 注意锁必须在这个语句里就放掉 —— 跨 `.await` 拿着它，收报文的任务
            // 会卡在同一把锁上，握手永远进不来。
            let taken = { self.handshake.lock().unwrap().take() };
            let value = match taken {
                Some(value) => value,
                None => {
                    let left = deadline.saturating_duration_since(tokio::time::Instant::now());
                    if left.is_zero() {
                        return Err(Error::Qqnt("等待客户端连入超时".into()));
                    }
                    match tokio::time::timeout(left, receiver.recv()).await {
                        Ok(Ok(value)) => value,
                        Ok(Err(error)) => return Err(Error::Qqnt(format!("握手失败: {error}"))),
                        Err(_) => return Err(Error::Qqnt("等待客户端连入超时".into())),
                    }
                }
            };
            let got = value
                .get("pid")
                .and_then(Value::as_u64)
                .map(|pid| pid as u32);
            match (got, want_pid) {
                (Some(got), Some(want)) if got != want => {
                    tracing::debug!(got, want, "丢掉旧实例的握手，继续等新实例");
                    continue;
                }
                _ => return Ok(value),
            }
        }
    }

    pub async fn request(&self, action: &str, args: Value) -> Result<Value> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (sender, receiver) = oneshot::channel();
        self.pending.lock().unwrap().insert(id, sender);
        // 调用方可能半路不等了（比如改等事件确认）：守卫一掉就把等待位摘掉
        let _waiting = Waiting { channel: self, id };

        let payload = json!({ "id": id, "action": action, "args": args });
        {
            let mut guard = self.writer.lock().await;
            let Some((_, writer)) = guard.as_mut() else {
                return Err(Error::Qqnt("客户端桥未连接".into()));
            };
            writer
                .write_all(format!("{payload}\n").as_bytes())
                .await
                .map_err(|e| Error::Qqnt(format!("写入通道失败: {e}")))?;
            writer
                .flush()
                .await
                .map_err(|e| Error::Qqnt(format!("刷新通道失败: {e}")))?;
        }

        match tokio::time::timeout(Duration::from_secs(30), receiver).await {
            Ok(Ok(Ok(data))) => Ok(data),
            Ok(Ok(Err(error))) if error.contains(NOT_READY) => Err(Error::NotReady(error)),
            Ok(Ok(Err(error))) if error.contains(LINK_GONE) => Err(Error::Qqnt(error)),
            Ok(Ok(Err(error))) => Err(Error::Protocol(error)),
            Ok(Err(_)) => Err(Error::Qqnt("通道已关闭".into())),
            Err(_) => {
                tracing::debug!(id, action, "通道请求超时");
                Err(Error::Qqnt(format!("动作 {action} 超时")))
            }
        }
    }

    pub fn events(&self) -> broadcast::Receiver<Value> {
        self.events.subscribe()
    }
}

/// 一个还在等的请求位。掉的时候自己摘掉，省得调用方放弃了它还留在表里。
struct Waiting<'a> {
    channel: &'a Channel,
    id: u64,
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        self.channel.pending.lock().unwrap().remove(&self.id);
    }
}

/// 当前毫秒时刻。
fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as i64)
        .unwrap_or(0)
}
