//! 网页控制台的 HTTP 接口。
//!
//! 分两类：读的是中枢里的快照（登录态、会话、历史、联系人），写的是转发给
//! 客户端的动作（发消息、刷新二维码、刷新联系人）。返回值一律是 JSON，
//! 出错也给 JSON，前端不必区分两套错误处理。

use std::sync::Arc;

use axum::Json;
use axum::extract::{Multipart, Path, State};
use axum::http::StatusCode;
use axum::response::sse::{Event as SseEvent, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use futures_util::Stream;
use nekyra_core::{ContactId, Element, Error, QqntApi, RECENT_MAX};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;
use tokio::sync::broadcast;

use crate::hub::{ContactsSnapshot, Hub};

/// 路由共享的状态。
#[derive(Clone)]
pub struct AppState {
    pub hub: Hub,
    pub api: Arc<dyn QqntApi>,
    /// 整份配置：控制台读它、改节点时写回同一个文件，所以要能改
    pub config: Arc<std::sync::RwLock<nekyra_config::Config>>,
    /// OneBot 端点：调试台把动作直接喂给它。配置里没开时是 `None`
    pub onebot: Option<Arc<nekyra_server::App>>,
}

/// 当前登录状态。
pub async fn session(State(state): State<AppState>) -> Json<Value> {
    Json(json!({
        "login": state.hub.login(),
        "self_id": state.hub.self_id(),
    }))
}

/// 登录页的「刷新二维码」：让客户端重新要一张。
///
/// 新二维码不会直接返回，而是经事件流推过去——扫码状态本来就该一条一条地推。
pub async fn refresh_qr(State(state): State<AppState>) -> Response {
    match state.api.request_qr().await {
        Ok(()) => {
            state.hub.set_phase("waiting", "正在向客户端要新的二维码…");
            Json(json!({ "ok": true })).into_response()
        }
        Err(error) => fail(error),
    }
}

/// 登录页的账号列表：客户端记住的那些账号。
///
/// 只在登录页有意义——进了主界面内核会把这份列表清空。
pub async fn login_accounts(State(state): State<AppState>) -> Response {
    match state.api.accounts().await {
        Ok(list) => Json(json!(list)).into_response(),
        Err(error) => fail(error),
    }
}

#[derive(Deserialize)]
pub struct QuickBody {
    pub uin: i64,
}

/// 用已存账号快速登录（免扫码）。
pub async fn login_quick(State(state): State<AppState>, Json(body): Json<QuickBody>) -> Response {
    state.hub.set_phase("waiting", "正在登录…");
    match state.api.quick_login(body.uin).await {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(error) => fail(error),
    }
}

#[derive(Deserialize)]
pub struct PasswordBody {
    pub uin: i64,
    pub password: String,
}

/// 账号密码登录。内核没有这个入口时会把原因原样带回登录页。
pub async fn login_password(
    State(state): State<AppState>,
    Json(body): Json<PasswordBody>,
) -> Response {
    if body.uin <= 0 {
        return bad_request("请填写账号");
    }
    if body.password.is_empty() {
        return bad_request("请填写密码");
    }
    state.hub.set_phase("waiting", "正在用密码登录…");
    match state.api.password_login(body.uin, &body.password).await {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(error) => fail(error),
    }
}

#[derive(Deserialize)]
pub struct AutoBody {
    pub uin: i64,
    pub enabled: bool,
}

/// 勾选/取消某个账号的「自动登录」。
pub async fn login_auto(State(state): State<AppState>, Json(body): Json<AutoBody>) -> Response {
    match state.api.set_auto_login(body.uin, body.enabled).await {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(error) => fail(error),
    }
}

/// 退出登录：主界面右上角那个「退出」。
pub async fn logout(State(state): State<AppState>) -> Response {
    match state.api.logout().await {
        Ok(()) => {
            state.hub.set_offline("已退出登录");
            Json(json!({ "ok": true })).into_response()
        }
        Err(error) => fail(error),
    }
}

/// 联系人快照（读缓存）。
pub async fn contacts(State(state): State<AppState>) -> Json<ContactsSnapshot> {
    Json(state.hub.contacts())
}

/// 重新拉一遍好友与群列表。
pub async fn refresh_contacts(State(state): State<AppState>) -> Response {
    let friends = state.api.friend_list().await;
    let groups = state.api.group_list().await;
    match (friends, groups) {
        (Ok(friends), Ok(groups)) => {
            let snapshot = ContactsSnapshot { friends, groups };
            state.hub.set_contacts(snapshot.clone());
            Json(snapshot).into_response()
        }
        (Err(error), _) | (_, Err(error)) => fail(error),
    }
}

/// 会话列表。
pub async fn chats(State(state): State<AppState>) -> Json<Value> {
    Json(json!(state.hub.chats()))
}

/// 会话列表「加载更多」：左栏滚到底时前端来要下一批。
///
/// 客户端的最近会话接口只有「最近 N 条」一个参数、没有翻页游标，所以这里
/// 不是「接着上一页往下取」，而是把 N 加一档、重取整张表（中枢会把新的
/// 会话并进来，返回的仍是从头开始的完整列表）。
///
/// 还有没有更多的依据是「加大量之后会话数是不是比之前多」，而不是「拿到
/// 的条数够不够 N」——解析层会剔掉换不出号码的私聊，条数天然可能不足，
/// 拿它当到头信号会误判成「已经到底」。
pub async fn more_chats(State(state): State<AppState>) -> Response {
    let before = state.hub.chats().len();
    // 已经加到上限：再要也是同一张表，直接告诉前端没有更多了
    if state.hub.recent_limit() >= RECENT_MAX {
        return Json(json!({ "chats": state.hub.chats(), "more": false })).into_response();
    }
    let count = state.hub.bump_recent_limit();
    match state.api.recent_contacts(count).await {
        Ok(list) => {
            // 要到的量已经顶满请求数，说明客户端那边还有没给的
            let full = list.len() as u32 >= count;
            state.hub.ingest(nekyra_core::Event::Recent(list));
            let chats = state.hub.chats();
            let more = full && chats.len() > before;
            Json(json!({ "chats": chats, "more": more })).into_response()
        }
        Err(error) => fail(error),
    }
}

/// 打开会话时补拉多少条：一屏够用，再多只是白等一趟桥。
const DEFAULT_HISTORY: u32 = 50;

/// 一个会话的历史消息；顺手把未读清零。
///
/// 中枢里没有（回填还没轮到，或超出回填上限的会话）就现拉一次——用户点进来
/// 至少得看见最近几条，不能是空白页。拉不到就照旧返回空：那多半是会话本身
/// 就没消息，不是故障。
pub async fn history(
    State(state): State<AppState>,
    Path((scene, peer)): Path<(String, i64)>,
) -> Response {
    let Some(contact) = contact_of(&scene, peer) else {
        return bad_request("scene 只能是 private 或 group");
    };
    if state.hub.history(contact).is_empty() {
        match state.api.history(contact, None, DEFAULT_HISTORY).await {
            Ok(list) => state.hub.ingest(nekyra_core::Event::History(list)),
            Err(error) => tracing::debug!(error = %error, "打开会话时补拉历史失败"),
        }
    }
    let list = state.hub.history(contact);
    state.hub.mark_read(contact);
    Json(json!(list)).into_response()
}

#[derive(Deserialize)]
pub struct HistoryBody {
    pub scene: String,
    pub peer: i64,
    /// 这一批要多少条，缺省按一屏算
    #[serde(default)]
    pub count: Option<u32>,
    /// 往上翻：给当前最早那条的消息 id，拉它之前的一批；不给就是从最新拉
    #[serde(default)]
    pub before: Option<String>,
}

/// 从客户端拉一段历史消息（「往上翻」或「刚打开还没回填完」时用）。
///
/// 只返回**这一批**（按时间升序），不返回中枢里的全量：中枢只是个滚动窗口，
/// 翻深了会被裁；前端拿到这一批直接 prepend 到自己的列表上最省事。中枢仍然
/// 收一份，用于会话列表的最后一条与未读。
pub async fn pull_history(
    State(state): State<AppState>,
    Json(body): Json<HistoryBody>,
) -> Response {
    let Some(contact) = contact_of(&body.scene, body.peer) else {
        return bad_request("scene 只能是 private 或 group");
    };
    let count = body.count.unwrap_or(DEFAULT_HISTORY).clamp(1, 200);
    match state
        .api
        .history(contact, body.before.as_deref(), count)
        .await
    {
        Ok(list) => {
            // 和 GET 走同一套扁平结构：内核原生的形状是
            // `{contact, sender, timestamp}`，前端只认扁平的 ChatMessage，
            // 直接吐出去会渲染成空白。
            let rows: Vec<crate::hub::ChatMessage> = list
                .iter()
                .cloned()
                .map(|message| state.hub.chat_of(message))
                .collect();
            state.hub.ingest(nekyra_core::Event::History(list));
            state.hub.mark_read(contact);
            Json(json!(rows)).into_response()
        }
        Err(error) => fail(error),
    }
}

#[derive(Deserialize)]
pub struct TopBody {
    pub scene: String,
    pub peer: i64,
    pub top: bool,
}

/// 置顶 / 取消置顶一个会话。
///
/// 先改客户端（那才是权威），成功了再对齐中枢里那份，顺序反了会出现
/// 「网页显示已置顶、客户端其实没变」的假象。
pub async fn set_top(State(state): State<AppState>, Json(body): Json<TopBody>) -> Response {
    let Some(contact) = contact_of(&body.scene, body.peer) else {
        return bad_request("scene 只能是 private 或 group");
    };
    match state.api.set_top(contact, body.top).await {
        Ok(()) => {
            state.hub.set_top(contact, body.top);
            Json(json!({ "ok": true })).into_response()
        }
        Err(error) => fail(error),
    }
}

#[derive(Deserialize)]
pub struct SendBody {
    pub scene: String,
    pub peer: i64,
    #[serde(default)]
    pub text: String,
    /// 给了元素就按元素发，否则把 `text` 当纯文本
    #[serde(default)]
    pub elements: Option<Vec<Element>>,
}

/// 发一条消息。
pub async fn send(State(state): State<AppState>, Json(body): Json<SendBody>) -> Response {
    let Some(contact) = contact_of(&body.scene, body.peer) else {
        return bad_request("scene 只能是 private 或 group");
    };
    let elements = match body.elements {
        Some(elements) if !elements.is_empty() => elements,
        _ if !body.text.is_empty() => vec![Element::Text { text: body.text }],
        _ => return bad_request("消息是空的"),
    };
    // 先把要发的内容留一份：下面 `send` 会把 elements 交出去
    let sent = elements.clone();
    match state.api.send(contact, elements).await {
        Ok(message_id) => {
            // 客户端不会把我们发出去的消息再推一遍事件，这里自己补一条，
            // 否则网页等不到气泡，看着就像「发出去了但看不到」
            state.hub.record_sent(contact, message_id.clone(), sent);
            Json(json!({ "message_id": message_id })).into_response()
        }
        Err(error) => fail(error),
    }
}

/// 戳一戳。
pub async fn poke(State(state): State<AppState>, Json(body): Json<PokeBody>) -> Response {
    let Some(contact) = contact_of(&body.scene, body.peer) else {
        return bad_request("scene 只能是 private 或 group");
    };
    if body.user <= 0 {
        return bad_request("要指定戳谁");
    }
    match state.api.poke(contact, body.user).await {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(error) => fail(error),
    }
}

#[derive(Deserialize)]
pub struct PokeBody {
    pub scene: String,
    pub peer: i64,
    /// 戳谁：私聊就是对方，群里要指到具体成员
    pub user: i64,
}

/// 收一个文件到系统临时目录：网页选了图片或文件先传到这里，
/// 拿到服务器上的路径再当消息元素发出去。
///
/// 只落在 `%TEMP%/nekyra-upload/` 下，跟消息历史的存储无关；
/// 名字前缀加毫秒时间戳，同名文件互相覆盖不了。
pub async fn upload(mut multipart: Multipart) -> Response {
    let mut field = match multipart.next_field().await {
        Ok(Some(field)) => field,
        Ok(None) => return bad_request("没有收到文件"),
        Err(error) => return bad_request(&format!("上传数据不对: {error}")),
    };
    // 原始文件名只留文件名那一段，路径分隔符剥掉，防着客户端构造怪名字
    let raw = field
        .file_name()
        .map(|name| name.replace(['\\', '/'], "_"))
        .unwrap_or_else(|| "file".to_string());
    let name = if raw.is_empty() {
        "file".to_string()
    } else {
        raw
    };
    let path = std::env::temp_dir()
        .join("nekyra-upload")
        .join(format!("{}-{}", now_ms(), name));

    let mut file = match tokio::fs::File::create(&path).await {
        Ok(file) => file,
        Err(error) => return fail(Error::Io(error)),
    };
    let mut size: u64 = 0;
    loop {
        match field.chunk().await {
            Ok(Some(chunk)) => {
                size += chunk.len() as u64;
                if let Err(error) = file.write_all(&chunk).await {
                    return fail(Error::Io(error));
                }
            }
            Ok(None) => break,
            Err(error) => return bad_request(&format!("上传中断: {error}")),
        }
    }
    if size == 0 {
        return bad_request("文件是空的");
    }
    let shown = path.display().to_string();
    Json(json!({ "path": shown, "name": name, "size": size })).into_response()
}

/// 当前毫秒时刻：给上传文件的名字盖戳用。
fn now_ms() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|span| span.as_millis())
        .unwrap_or(0)
}

/// 事件流：总线来什么推什么。
pub async fn events(
    State(state): State<AppState>,
) -> Sse<impl Stream<Item = Result<SseEvent, std::convert::Infallible>>> {
    let rx = state.hub.subscribe();
    let stream = futures_util::stream::unfold(rx, |mut rx| async move {
        loop {
            match rx.recv().await {
                Ok(event) => {
                    let data = serde_json::to_string(&event).unwrap_or_default();
                    return Some((Ok(SseEvent::default().data(data)), rx));
                }
                // 浏览器慢了一点、丢了几条：接着往下推，不当作断开
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => return None,
            }
        }
    });
    Sse::new(stream).keep_alive(KeepAlive::default())
}

fn contact_of(scene: &str, peer: i64) -> Option<ContactId> {
    match scene {
        "private" => Some(ContactId::private(peer)),
        "group" => Some(ContactId::group(peer)),
        _ => None,
    }
}

pub fn bad_request(message: &str) -> Response {
    (StatusCode::BAD_REQUEST, Json(json!({ "error": message }))).into_response()
}

/// 内核/客户端报的错一律 500：网页上只用来提示，不区分种类。
pub fn fail(error: nekyra_core::Error) -> Response {
    tracing::warn!("WebUI 动作失败：{error}");
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(json!({ "error": error.to_string() })),
    )
        .into_response()
}
