use std::collections::HashMap;
use std::sync::Arc;

use axum::extract::ws::WebSocketUpgrade;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router as AxumRouter};
use serde_json::{Value, json};

use crate::App;
use crate::ws;

/// 路由一次挂好，`/ws` 不再按配置决定挂不挂：
/// 正反向开关是运行时可改的，挂在外面反而没法热开热关。
pub fn routes(app: Arc<App>) -> AxumRouter {
    AxumRouter::new()
        .route("/", get(info).post(action))
        .route("/ws", get(upgrade))
        .with_state(app)
}

async fn info(State(app): State<Arc<App>>) -> Json<Value> {
    let self_id = app.router.self_id();
    Json(json!({ "app": "nekyra", "self_id": self_id, "online": self_id != 0 }))
}

async fn action(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    Json(body): Json<Value>,
) -> Response {
    // 计数先记：被拒的请求也是请求，总览上看得出「有没有人在打」
    app.stats.http_hit();
    // 网页上把 HTTP 服务端关掉之后，这个口子就该真的关上
    if !app.live.http_enabled() {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    if !app.authorized(&headers, &query) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    Json(app.router.handle(&body).await).into_response()
}

async fn upgrade(
    State(app): State<Arc<App>>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
    upgrade: WebSocketUpgrade,
) -> Response {
    if !app.live.http_enabled() || !app.live.ws_enabled() {
        return StatusCode::FORBIDDEN.into_response();
    }
    if !app.authorized_ws(&headers, &query) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    // 客户端不在线就别让下游连上来：连上也只能推心跳，问不动客户端
    if !app.online() {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    upgrade.on_upgrade(move |socket| ws::serve(app, socket))
}
