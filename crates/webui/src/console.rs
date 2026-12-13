//! 控制台各页的数据：总览、节点配置、日志、系统设置、调试。
//!
//! 节点配置是唯一可写的一页：四类 OneBot 连接（HTTP 服务端、HTTP 上报、
//! 正向 WS、反向 WS）都在这里增删改，保存后写回同一个配置文件并立刻热更，
//! 只有 HTTP 监听地址改不了（端口已经 bind 出去），会在回执里提示要重启。
//!
//! 调试页直接调用 OneBot 动作：走的是和 HTTP 接口同一个 `Router`，
//! 所以看到的结果跟真实下游拿到的一模一样。

use std::sync::LazyLock;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use axum::Json;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use nekyra_config::{HttpConfig, HttpPostConfig, ReverseWsConfig, WsConfig};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::logbuf;
use crate::routes::{AppState, bad_request, fail};

/// 进程起来的时刻：算运行时长用。
static STARTED: LazyLock<Instant> = LazyLock::new(Instant::now);

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|span| span.as_millis() as u64)
        .unwrap_or(0)
}

/// 总览：把「现在是什么状态」压成一屏。
pub async fn overview(State(state): State<AppState>) -> Json<Value> {
    let login = state.hub.login();
    let chats = state.hub.chats();
    let contacts = state.hub.contacts();
    Json(json!({
        "version": env!("CARGO_PKG_VERSION"),
        // 运行时长（秒）：前端自己格式化成「3 小时 12 分」
        "uptime": STARTED.elapsed().as_secs(),
        "time": now_ms(),
        "phase": login.phase,
        "message": login.message,
        "self_id": state.hub.self_id(),
        "account": login.account,
        "chats": chats.len(),
        "unread": chats.iter().map(|chat| chat.unread).sum::<u32>(),
        "folded": chats.iter().filter(|chat| chat.folded).count(),
        "friends": contacts.friends.len(),
        "groups": contacts.groups.len(),
        "messages": state.hub.message_total(),
        "recent_limit": state.hub.recent_limit(),
    }))
}

/// 实时状态：主机资源 + 内核通道 + OneBot 各端点此刻的连接情况。
///
/// 和 `nodes` 的区别很清楚：那边是「配置里写了什么」，这里是「现在实际怎样」。
/// 前端按秒轮询这个接口，`nodes` 只在手动刷新时才拉。
pub async fn runtime(State(state): State<AppState>) -> Json<Value> {
    // 内核通道：桥上有客户端接上才算连着
    let kernel = state.api.connected().await;

    let onebot = match &state.onebot {
        Some(app) => json!({
            "live": true,
            "ws_clients": app.stats.ws_clients(),
            "http_requests": app.stats.http_requests(),
            "http_post_ok": app.stats.http_post_ok(),
            "http_post_err": app.stats.http_post_err(),
            // 地址 → 此刻是否连着，前端按节点逐条显示
            "reverse": app.stats.reverse(),
        }),
        // 端点整体没起来（比如启动阶段就失败了）：给一份全零，别让前端猜
        None => json!({
            "live": false,
            "ws_clients": 0,
            "http_requests": 0,
            "http_post_ok": 0,
            "http_post_err": 0,
            "reverse": {},
        }),
    };

    Json(json!({
        "host": crate::host::snapshot(),
        "kernel": kernel,
        "onebot": onebot,
    }))
}

/// 节点配置：把配置文件里真正在用的值摆出来。
///
/// OneBot 那几段的口令原样回传——这一页要能改，遮起来就没法改了；
/// 控制台本身有口令挡在外面。WebUI 自己的口令不参与编辑，仍旧只回「有没有」。
pub async fn nodes(State(state): State<AppState>) -> Json<Value> {
    let config = state.config.read().unwrap();
    Json(json!({
        "qqnt": {
            "exe": config.qqnt.exe,
            "app_dir": config.qqnt.app_dir,
            "proxy_dll": config.qqnt.proxy_dll,
            "channel_port": config.qqnt.channel_port,
        },
        "onebot": {
            "http": {
                "enabled": config.onebot.http.enabled,
                "host": config.onebot.http.host,
                "port": config.onebot.http.port,
                "token": config.onebot.http.token,
            },
            "ws": {
                "enabled": config.onebot.ws.enabled,
                "token": config.onebot.ws.token,
            },
            "http_post": config.onebot.http_post,
            "reverse_ws": config.onebot.reverse_ws,
            "report_self": config.onebot.report_self,
            "heartbeat_ms": config.onebot.heartbeat_ms,
            "post_format": config.onebot.post_format,
        },
        "webui": {
            "host": config.webui.host,
            "port": config.webui.port,
            "token": secret(&config.webui.token),
        },
        "log": {
            "level": config.log.level,
            "color": config.log.color,
        },
        // OneBot 端点没起来时，改配置只能等下次启动
        "live": state.onebot.is_some(),
    }))
}

/// 口令只回「有没有」，不回内容。
fn secret(value: &str) -> &'static str {
    if value.is_empty() {
        "（未设置）"
    } else {
        "已设置"
    }
}

/// 保存节点配置的请求体：只收 OneBot 那几段，别的段落不归这一页管。
#[derive(Deserialize)]
pub struct NodesBody {
    #[serde(default)]
    pub http: HttpConfig,
    #[serde(default)]
    pub ws: WsConfig,
    #[serde(default)]
    pub http_post: Vec<HttpPostConfig>,
    #[serde(default)]
    pub reverse_ws: Vec<ReverseWsConfig>,
    #[serde(default)]
    pub report_self: bool,
    #[serde(default = "default_heartbeat")]
    pub heartbeat_ms: u64,
    #[serde(default = "default_post_format")]
    pub post_format: String,
}

fn default_heartbeat() -> u64 {
    5_000
}

fn default_post_format() -> String {
    "array".to_string()
}

/// 保存节点配置：写回文件 → 热更 → 回执里列出「哪些要重启」。
pub async fn nodes_save(State(state): State<AppState>, Json(body): Json<NodesBody>) -> Response {
    // 先把明显填错的挡下来，别把配置写坏
    if body.http.host.trim().is_empty() {
        return bad_request("HTTP 监听地址不能为空");
    }
    if body.http.port == 0 {
        return bad_request("HTTP 监听端口不能为 0");
    }
    for item in &body.reverse_ws {
        if !(item.url.starts_with("ws://") || item.url.starts_with("wss://")) {
            return bad_request("反向 WebSocket 地址要以 ws:// 或 wss:// 开头");
        }
    }
    for item in &body.http_post {
        if !(item.url.starts_with("http://") || item.url.starts_with("https://")) {
            return bad_request("HTTP 上报地址要以 http:// 或 https:// 开头");
        }
    }
    if body.post_format != "array" && body.post_format != "string" {
        return bad_request("上报格式只能是 array 或 string");
    }

    let mut restart = Vec::new();
    {
        let mut config = state.config.write().unwrap();
        // 上报格式在 Router 里是定死的，改了只能重启
        if config.onebot.post_format != body.post_format {
            restart.push(format!(
                "上报格式改为 {}，需要重启进程才生效",
                body.post_format
            ));
        }
        config.onebot.http = body.http;
        config.onebot.ws = body.ws;
        config.onebot.http_post = body.http_post;
        config.onebot.reverse_ws = body.reverse_ws;
        config.onebot.report_self = body.report_self;
        config.onebot.heartbeat_ms = body.heartbeat_ms;
        config.onebot.post_format = body.post_format;

        if let Err(err) = config.save(nekyra_config::config_path()) {
            return fail(err);
        }
    }

    match &state.onebot {
        Some(app) => {
            // 拿一份副本再热更：`apply` 里要起任务，不能一直占着配置锁
            let onebot = state.config.read().unwrap().onebot.clone();
            restart.extend(app.live.apply(app, &onebot));
        }
        None => restart.push("OneBot 端点未启动，改动将在下次启动时生效".to_string()),
    }

    tracing::info!(count = restart.len(), "控制台保存了节点配置");
    Json(json!({ "ok": true, "restart": restart })).into_response()
}

#[derive(Deserialize)]
pub struct LogQuery {
    #[serde(default = "default_limit")]
    pub limit: usize,
}

fn default_limit() -> usize {
    200
}

/// 日志：最近若干行。
pub async fn logs(Query(query): Query<LogQuery>) -> Json<Value> {
    // 上限跟缓冲容量一致，多要也没用
    let limit = query.limit.clamp(1, 2_000);
    Json(json!({ "lines": logbuf::recent(limit) }))
}

/// 系统设置：只回当前生效的值，改还是去配置文件改。
pub async fn settings(State(state): State<AppState>) -> Json<Value> {
    let config = state.config.read().unwrap();
    Json(json!({
        "log": { "level": config.log.level, "color": config.log.color },
        "onebot": {
            "report_self": config.onebot.report_self,
            "heartbeat_ms": config.onebot.heartbeat_ms,
            "post_format": config.onebot.post_format,
        },
        "webui": { "host": config.webui.host, "port": config.webui.port },
        "note": "这些值来自配置文件，网页上只做展示；要改请编辑配置后重启。",
    }))
}

/// 调试台的动作清单：名字 + 一句中文说明。
pub async fn actions() -> Json<Value> {
    let list: Vec<Value> = nekyra_onebot::ACTIONS
        .iter()
        .map(|(name, desc)| json!({ "name": name, "desc": desc }))
        .collect();
    Json(json!({ "actions": list }))
}

#[derive(Deserialize)]
pub struct OnebotBody {
    pub action: String,
    /// 动作参数，缺省当空对象
    #[serde(default)]
    pub params: Value,
}

/// 调试台：把一条 OneBot 动作直接喂给分发器，原样返回响应。
pub async fn onebot(State(state): State<AppState>, Json(body): Json<OnebotBody>) -> Response {
    let Some(app) = &state.onebot else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "error": "OneBot 端点未启动" })),
        )
            .into_response();
    };
    let action = body.action.trim();
    if action.is_empty() {
        return bad_request("请填写要调用的 action");
    }
    let params = if body.params.is_null() {
        json!({})
    } else {
        body.params
    };
    if !params.is_object() {
        return bad_request("params 必须是 JSON 对象");
    }

    // 与真实下游走同一条路：请求形状就是 OneBot 11 的那一套
    let request = json!({ "action": action, "params": params, "echo": "console" });
    let started = Instant::now();
    let response = app.router.handle(&request).await;
    Json(json!({
        "response": response,
        "elapsed_ms": started.elapsed().as_millis() as u64,
    }))
    .into_response()
}

#[derive(Deserialize)]
pub struct DebugAction {
    pub action: String,
}

/// 调试：几个能立刻生效的小动作。
pub async fn debug(State(state): State<AppState>, Json(body): Json<DebugAction>) -> Response {
    match body.action.as_str() {
        // 会话列表再要一档：翻页卡住时手动踢一下
        "more_recent" => {
            let count = state.hub.bump_recent_limit();
            match state.api.recent_contacts(count).await {
                Ok(list) => {
                    state.hub.ingest(nekyra_core::Event::Recent(list));
                    Json(json!({ "ok": true, "count": count })).into_response()
                }
                Err(error) => fail(error),
            }
        }
        // 清空日志缓冲：只清网页这份，终端那行照旧
        "clear_logs" => {
            logbuf::clear();
            Json(json!({ "ok": true })).into_response()
        }
        other => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": format!("不认识的调试动作：{other}") })),
        )
            .into_response(),
    }
}
