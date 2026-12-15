//! OneBot 11 端点：HTTP 动作、正向 WebSocket、反向 WebSocket、HTTP 上报。
//!
//! 这四项都能在网页控制台里改，改完立刻生效，所以配置不能只在启动时读一遍：
//! 会变的部分放在 [`Live`] 里，用锁护着；只有 HTTP 监听地址换不了（端口已经
//! bind 出去了），改它会在回执里提示需要重启。

pub mod auth;
pub mod http;
pub mod http_post;
pub mod ws;

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};

use axum::http::HeaderMap;
use nekyra_config::{HttpConfig, HttpPostConfig, OneBotConfig, ReverseWsConfig, WsConfig};
use nekyra_core::{Bus, Error, Result};
use nekyra_onebot::Router;
use tokio::sync::watch;
use tokio::task::JoinHandle;

/// 运行时可改的那部分配置。
///
/// 读多写少，用 `RwLock`；两个高频读的开关用原子量，免得每次发事件都抢锁。
pub struct Live {
    http: RwLock<HttpConfig>,
    ws: RwLock<WsConfig>,
    http_post: RwLock<Vec<HttpPostConfig>>,
    reverse: RwLock<Vec<ReverseWsConfig>>,
    /// 每个反向节点的任务句柄，按地址索引：配置删了或改了就把旧任务掐掉
    reverse_tasks: RwLock<HashMap<String, JoinHandle<()>>>,
    report_self: AtomicBool,
    heartbeat_ms: AtomicU64,
}

impl Default for Live {
    fn default() -> Self {
        Self {
            http: RwLock::new(HttpConfig::default()),
            ws: RwLock::new(WsConfig::default()),
            http_post: RwLock::new(Vec::new()),
            reverse: RwLock::new(Vec::new()),
            reverse_tasks: RwLock::new(HashMap::new()),
            report_self: AtomicBool::new(false),
            heartbeat_ms: AtomicU64::new(5_000),
        }
    }
}

impl Live {
    pub fn ws_enabled(&self) -> bool {
        self.ws.read().unwrap().enabled
    }

    pub fn http_enabled(&self) -> bool {
        self.http.read().unwrap().enabled
    }

    pub fn report_self(&self) -> bool {
        self.report_self.load(Ordering::Relaxed)
    }

    pub fn heartbeat_ms(&self) -> u64 {
        self.heartbeat_ms.load(Ordering::Relaxed)
    }

    /// 当前要推送的 HTTP 上报目标（已开启、地址非空）。
    pub fn http_post_targets(&self) -> Vec<HttpPostConfig> {
        self.http_post
            .read()
            .unwrap()
            .iter()
            .filter(|item| item.enabled && !item.url.is_empty())
            .cloned()
            .collect()
    }

    /// 把一份新配置装上，能热更的热更，换不了的返回一句「要重启」。
    ///
    /// 返回的每一行都会显示在控制台的回执里，用户据此决定要不要重启。
    pub fn apply(&self, app: &Arc<App>, cfg: &OneBotConfig) -> Vec<String> {
        let mut restart = Vec::new();

        // HTTP 服务端：口令、开关能热换；监听地址已经在 bind 上，换不了
        {
            let mut current = self.http.write().unwrap();
            if current.host != cfg.http.host || current.port != cfg.http.port {
                restart.push(format!(
                    "HTTP 服务端监听地址改为 {}:{}，需要重启进程才生效",
                    cfg.http.host, cfg.http.port
                ));
            }
            let mut next = cfg.http.clone();
            next.host = current.host.clone();
            next.port = current.port;
            *current = next;
        }

        *self.ws.write().unwrap() = cfg.ws.clone();
        *self.http_post.write().unwrap() = cfg.http_post.clone();
        self.report_self.store(cfg.report_self, Ordering::Relaxed);
        self.heartbeat_ms.store(cfg.heartbeat_ms, Ordering::Relaxed);

        // 反向 WS：按地址对齐。删掉的掐掉，改过的重连，新增的连上，没动的保持原样
        let mut tasks = self.reverse_tasks.write().unwrap();
        let old = self.reverse.read().unwrap().clone();
        for endpoint in &old {
            let kept = cfg
                .reverse_ws
                .iter()
                .any(|next| next.url == endpoint.url && next == endpoint);
            if kept {
                continue;
            }
            if let Some(task) = tasks.remove(&endpoint.url) {
                task.abort();
                app.stats.forget_reverse(&endpoint.url);
                tracing::info!(url = %endpoint.url, "反向连接已停止");
            }
        }
        for endpoint in &cfg.reverse_ws {
            if tasks.contains_key(&endpoint.url) {
                continue;
            }
            let task = ws::spawn_reverse(app.clone(), endpoint.clone());
            tasks.insert(endpoint.url.clone(), task);
        }
        drop(tasks);
        *self.reverse.write().unwrap() = cfg.reverse_ws.clone();

        restart
    }
}

/// 运行计数：控制台总览要的「此刻有几个连接、发了多少请求」。
///
/// 热路径上只做一次原子加，不抢锁；反向连接的在线表很小（配几个节点就几条），
/// 用 `RwLock<HashMap>` 足够。
#[derive(Default)]
pub struct Stats {
    ws_clients: AtomicUsize,
    http_requests: AtomicU64,
    http_post_ok: AtomicU64,
    http_post_err: AtomicU64,
    /// 反向 WebSocket：地址 → 此刻是否连着
    reverse_online: RwLock<HashMap<String, bool>>,
}

impl Stats {
    /// 一个正向 WS 客户端接上来了。
    pub fn ws_enter(&self) {
        self.ws_clients.fetch_add(1, Ordering::Relaxed);
    }

    /// 一个正向 WS 客户端断开了。用饱和减法，避免计数被减成天文数字。
    pub fn ws_leave(&self) {
        let _ = self
            .ws_clients
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |value| {
                Some(value.saturating_sub(1))
            });
    }

    pub fn ws_clients(&self) -> usize {
        self.ws_clients.load(Ordering::Relaxed)
    }

    /// 有人打了一次 HTTP 动作接口。
    pub fn http_hit(&self) {
        self.http_requests.fetch_add(1, Ordering::Relaxed);
    }

    pub fn http_requests(&self) -> u64 {
        self.http_requests.load(Ordering::Relaxed)
    }

    pub fn post_ok(&self) {
        self.http_post_ok.fetch_add(1, Ordering::Relaxed);
    }

    pub fn post_err(&self) {
        self.http_post_err.fetch_add(1, Ordering::Relaxed);
    }

    pub fn http_post_ok(&self) -> u64 {
        self.http_post_ok.load(Ordering::Relaxed)
    }

    pub fn http_post_err(&self) -> u64 {
        self.http_post_err.load(Ordering::Relaxed)
    }

    /// 记下某个反向节点此刻在线与否。
    pub fn set_reverse(&self, url: &str, online: bool) {
        self.reverse_online
            .write()
            .unwrap()
            .insert(url.to_string(), online);
    }

    /// 节点从配置里删掉了：把它的状态一并清掉，别留一条幽灵记录。
    pub fn forget_reverse(&self, url: &str) {
        self.reverse_online.write().unwrap().remove(url);
    }

    pub fn reverse(&self) -> HashMap<String, bool> {
        self.reverse_online.read().unwrap().clone()
    }
}

/// 端点共享状态：动作分发 + 事件源 + 运行时可改的配置。
pub struct App {
    pub router: Arc<Router>,
    pub bus: Bus,
    pub live: Live,
    /// 运行计数：控制台总览要显示「此刻有几个连接、发出去多少条」
    pub stats: Stats,
    /// 客户端桥在线与否：桥一断，下游连接全跟着断，别留空壳
    link: watch::Receiver<bool>,
}

impl App {
    pub fn new(router: Arc<Router>, bus: Bus, link: watch::Receiver<bool>) -> Self {
        Self {
            router,
            bus,
            live: Live::default(),
            stats: Stats::default(),
            link,
        }
    }

    /// 客户端桥此刻在不在线。
    pub fn online(&self) -> bool {
        *self.link.borrow()
    }

    /// 订阅客户端桥的在线状态：掉线时在等的一方立刻就知道。
    pub fn link(&self) -> watch::Receiver<bool> {
        self.link.clone()
    }

    pub fn authorized(&self, headers: &HeaderMap, query: &HashMap<String, String>) -> bool {
        let token = self.live.http.read().unwrap().token.clone();
        auth::authorized(&token, headers, query)
    }

    /// WebSocket 单独配置口令时用它，留空则沿用 HTTP 口令。
    pub fn authorized_ws(&self, headers: &HeaderMap, query: &HashMap<String, String>) -> bool {
        let ws = self.live.ws.read().unwrap();
        let http = self.live.http.read().unwrap();
        let token = if ws.token.is_empty() {
            http.token.as_str()
        } else {
            ws.token.as_str()
        };
        auth::authorized(token, headers, query)
    }
}

pub async fn serve(cfg: &OneBotConfig, app: Arc<App>) -> Result<()> {
    // 先把配置装进去：反向节点在这一步就连上了，HTTP 上报的订阅也跟着起
    let _ = app.live.apply(&app, cfg);
    http_post::spawn(app.clone());

    let addr: SocketAddr = format!("{}:{}", cfg.http.host, cfg.http.port)
        .parse()
        .map_err(|e| Error::Config(format!("监听地址不合法: {e}")))?;

    let listener = tokio::net::TcpListener::bind(addr).await?;
    tracing::info!(%addr, "OneBot 端点已监听");

    axum::serve(listener, http::routes(app)).await?;
    Ok(())
}
