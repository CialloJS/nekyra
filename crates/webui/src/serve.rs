//! 起一个 HTTP 服务：接口 + 事件流 + 前端页面。
//!
//! 独立端口、独立开关：OneBot 那套是给机器人程序用的，这套是给人看的，
//! 混在一起既不好鉴权也不好排错。

use std::net::SocketAddr;
use std::sync::{Arc, RwLock};

use axum::Router;
use axum::extract::Request;
use axum::http::StatusCode;
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use nekyra_config::Config;
use nekyra_core::{Bus, Error, QqntApi, Result};
use tokio::sync::broadcast;

use crate::hub::Hub;
use crate::routes::{self, AppState};

/// 启动控制台。`hub` 与登录流程共享，`api` 用来转发动作。
///
/// 收整份配置（可写）而不是只收 `[webui]`：控制台的「节点配置」页要把
/// OneBot 那几段摆出来改，改完还要写回同一个文件。
///
/// `onebot` 是 OneBot 端点的共享状态：调试台要直接把动作喂进去，
/// 节点配置保存后也要靠它热更。没启用时传 `None`。
pub async fn serve(
    config: Arc<RwLock<Config>>,
    hub: Hub,
    api: Arc<dyn QqntApi>,
    bus: Bus,
    onebot: Option<Arc<nekyra_server::App>>,
) -> Result<()> {
    // 只取启动时需要的几项，锁不跨 await
    let (host, port, token) = {
        let config = config.read().unwrap();
        (
            config.webui.host.clone(),
            config.webui.port,
            config.webui.token.clone(),
        )
    };
    // 总线 → 中枢：先把对话攒下来，浏览器什么时候连上来都能看到最近的
    let sink = hub.clone();
    let mut rx = bus.subscribe();
    tokio::spawn(async move {
        loop {
            match rx.recv().await {
                Ok(event) => sink.ingest((*event).clone()),
                Err(broadcast::error::RecvError::Lagged(count)) => {
                    tracing::warn!(count, "WebUI 漏掉了 {count} 条事件");
                }
                Err(broadcast::error::RecvError::Closed) => break,
            }
        }
    });

    // 左栏预览补齐：客户端快照里的摘要很多只是「[消息]」这种占位，
    // 让后台慢慢把每个会话的最新一条真消息补进来
    let backfill = hub.clone();
    let backfill_api = api.clone();
    tokio::spawn(async move { backfill.run_summary_backfill(backfill_api).await });

    let state = AppState {
        hub,
        api,
        config,
        onebot,
    };
    let app = Router::new()
        .route("/api/session", get(routes::session))
        .route("/api/login/refresh", post(routes::refresh_qr))
        .route("/api/login/accounts", get(routes::login_accounts))
        .route("/api/login/quick", post(routes::login_quick))
        .route("/api/login/password", post(routes::login_password))
        .route("/api/login/auto", post(routes::login_auto))
        .route("/api/login/logout", post(routes::logout))
        .route("/api/contacts", get(routes::contacts))
        .route("/api/contacts/refresh", post(routes::refresh_contacts))
        .route("/api/chats", get(routes::chats))
        .route("/api/chats/more", post(routes::more_chats))
        .route("/api/chats/top", post(routes::set_top))
        .route("/api/chats/history", post(routes::pull_history))
        .route("/api/chats/{scene}/{peer}", get(routes::history))
        .route("/api/messages", post(routes::send))
        // 上传放宽体积限制：图片和文件都比接口默认的 2MB 大得多
        .route(
            "/api/upload",
            post(routes::upload).layer(axum::extract::DefaultBodyLimit::max(128 * 1024 * 1024)),
        )
        .route("/api/poke", post(routes::poke))
        .route("/api/events", get(routes::events))
        // 控制台：总览 / 节点配置 / 日志 / 系统设置 / 调试
        .route("/api/console/overview", get(crate::console::overview))
        .route(
            "/api/console/nodes",
            get(crate::console::nodes).post(crate::console::nodes_save),
        )
        .route("/api/console/logs", get(crate::console::logs))
        // 实时状态：主机资源、内核通道、OneBot 各端点的在线情况
        .route("/api/console/runtime", get(crate::console::runtime))
        .route("/api/console/settings", get(crate::console::settings))
        .route("/api/console/debug", post(crate::console::debug))
        // 调试台：动作清单 + 直接调 OneBot 动作
        .route("/api/console/actions", get(crate::console::actions))
        .route("/api/console/onebot", post(crate::console::onebot))
        // 口令只挡接口：页面本身要能打开，否则浏览器连首页都进不来
        .layer(middleware::from_fn(move |request: Request, next: Next| {
            let token = token.clone();
            async move { guard(token, request, next).await }
        }))
        .fallback(crate::assets::static_handler)
        .with_state(state);

    let addr: SocketAddr = format!("{host}:{port}")
        .parse()
        .map_err(|e| Error::Config(format!("WebUI 地址 {host}:{port} 不合法: {e}")))?;
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .map_err(|e| Error::Config(format!("WebUI 监听 {addr} 失败: {e}")))?;
    tracing::info!("WebUI 已启动：http://{addr}");
    // 听全网卡时 0.0.0.0 不能直接贴进浏览器，把本机局域网地址也报一遍，
    // 省得再去 ipconfig 里翻
    if host == "0.0.0.0" || host == "::" {
        for ip in lan_ips() {
            tracing::info!("局域网可访问：http://{ip}:{port}");
        }
    }
    axum::serve(listener, app)
        .await
        .map_err(|e| Error::Config(format!("WebUI 停止: {e}")))
}

/// 口令校验：`?token=` 或 `x-nekyra-token` 头，二选一。
///
/// 事件流用的是浏览器 `EventSource`，它加不了请求头，所以查询参数必须支持。
async fn guard(token: String, request: Request, next: Next) -> Response {
    if token.is_empty() || given(&token, &request) {
        return next.run(request).await;
    }
    (
        StatusCode::UNAUTHORIZED,
        "口令不对：请在地址后加 ?token=… 或带上 x-nekyra-token 头",
    )
        .into_response()
}

fn given(expected: &str, request: &Request) -> bool {
    let header = request
        .headers()
        .get("x-nekyra-token")
        .and_then(|value| value.to_str().ok());
    let query = request.uri().query().and_then(|query| {
        query.split('&').find_map(|pair| {
            let (key, value) = pair.split_once('=')?;
            (key == "token").then_some(value)
        })
    });
    header == Some(expected) || query == Some(expected)
}

/// 本机的局域网地址。
///
/// UDP 的 `connect` 只让系统挑出口网卡、并不真的发包，所以断网也不会卡住。
fn lan_ips() -> Vec<std::net::IpAddr> {
    let mut out = Vec::new();
    if let Ok(socket) = std::net::UdpSocket::bind("0.0.0.0:0") {
        if socket.connect("8.8.8.8:80").is_ok() {
            if let Ok(local) = socket.local_addr() {
                let ip = local.ip();
                if !ip.is_loopback() && !ip.is_unspecified() {
                    out.push(ip);
                }
            }
        }
    }
    out
}
