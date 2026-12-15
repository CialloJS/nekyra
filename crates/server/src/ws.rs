use std::sync::Arc;
use std::time::Duration;

use axum::extract::ws::{Message, WebSocket};
use futures_util::{SinkExt, StreamExt};
use nekyra_config::ReverseWsConfig;
use nekyra_core::{Error, Result};
use nekyra_onebot::convert;
use serde_json::Value;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

use crate::App;
use crate::Stats;

/// 正向客户端的计数守卫：不管从哪儿退出（正常关闭、读失败、发失败）都会减一。
struct ClientGuard<'a>(&'a Stats);

impl Drop for ClientGuard<'_> {
    fn drop(&mut self) {
        self.0.ws_leave();
    }
}

/// 反向节点的在线标记守卫：连上之后才建，断开时自动置回离线。
struct ReverseGuard<'a> {
    stats: &'a Stats,
    url: &'a str,
}

impl Drop for ReverseGuard<'_> {
    fn drop(&mut self) {
        self.stats.set_reverse(self.url, false);
    }
}

/// 等客户端桥掉线：桥一断，这个 future 就结束，下游连接该跟着断。
///
/// 取消安全：`changed()` 本身可取消，放进 `select!` 里没问题。
async fn link_gone(link: &mut watch::Receiver<bool>) {
    while *link.borrow_and_update() {
        // 桥那一头没了（通道被丢）：一样算断开
        if link.changed().await.is_err() {
            return;
        }
    }
}

/// 等客户端桥上线：桥不在线时反向连接不该连，连上也只能推心跳。
async fn link_ready(link: &mut watch::Receiver<bool>) {
    while !*link.borrow_and_update() {
        if link.changed().await.is_err() {
            std::future::pending::<()>().await;
        }
    }
}

/// 正向 WebSocket：接收动作，推送事件。
pub async fn serve(app: Arc<App>, socket: WebSocket) {
    app.stats.ws_enter();
    let _guard = ClientGuard(&app.stats);
    let (mut sink, mut source) = socket.split();
    let mut events = app.bus.subscribe();

    // 连上先播 lifecycle，之后按间隔发心跳：下游靠这两样判断连接可用
    if sink
        .send(Message::Text(
            convert::lifecycle(app.router.self_id()).to_string().into(),
        ))
        .await
        .is_err()
    {
        return;
    }
    let interval = app.live.heartbeat_ms().max(1);
    let beat = tokio::time::sleep(Duration::from_millis(interval));
    tokio::pin!(beat);

    // 客户端桥一断，这个连接就没用了：跟下游说清楚，别让它以为还连着
    let mut link = app.link();
    let gone = link_gone(&mut link);
    tokio::pin!(gone);

    loop {
        tokio::select! {
            incoming = source.next() => {
                match incoming {
                    Some(Ok(Message::Text(text))) => {
                        let Ok(request) = serde_json::from_str::<Value>(&text) else { continue };
                        let response = app.router.handle(&request).await;
                        if sink.send(Message::Text(response.to_string().into())).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Err(err)) => {
                        tracing::debug!(error = %err, "WebSocket 读取失败");
                        break;
                    }
                    _ => {}
                }
            }
            event = events.recv() => {
                let Ok(event) = event else { continue };
                let Some(payload) = convert::event_with(&event, app.router.self_id(), app.live.report_self(), app.router.format()) else { continue };
                if sink.send(Message::Text(payload.to_string().into())).await.is_err() {
                    break;
                }
            }
            _ = &mut beat, if app.live.heartbeat_ms() > 0 => {
                let interval = app.live.heartbeat_ms();
                let payload = convert::heartbeat(app.router.self_id(), interval);
                if sink.send(Message::Text(payload.to_string().into())).await.is_err() {
                    break;
                }
                beat.as_mut().reset(tokio::time::Instant::now() + Duration::from_millis(interval));
            }
            // 客户端退出了：给下游发个关闭帧，让它明确看到连接没了
            _ = &mut gone => {
                tracing::debug!("客户端桥已断开，正向 WebSocket 随之关闭");
                let _ = sink.send(Message::Close(None)).await;
                break;
            }
        }
    }
}

/// 反向 WebSocket：由本程序主动连上游，断线后按配置间隔重试。
///
/// 返回任务句柄：配置里删掉这个节点时，外面直接 `abort` 就能断开重连。
pub fn spawn_reverse(app: Arc<App>, cfg: ReverseWsConfig) -> JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            // 每轮重连前先记成离线：连上之后再翻回在线
            app.stats.set_reverse(&cfg.url, false);
            // 客户端不在线就先等着：连上去也只能推心跳，问不动客户端
            let mut link = app.link();
            link_ready(&mut link).await;
            match connect(&app, &cfg).await {
                Ok(()) => tracing::debug!(url = %cfg.url, "反向连接已结束"),
                Err(err) => tracing::warn!(url = %cfg.url, error = %err, "反向连接失败"),
            }
            tokio::time::sleep(Duration::from_millis(cfg.reconnect_ms)).await;
        }
    })
}

async fn connect(app: &Arc<App>, cfg: &ReverseWsConfig) -> Result<()> {
    let mut request = cfg
        .url
        .clone()
        .into_client_request()
        .map_err(|e| Error::Protocol(format!("反向连接地址不合法: {e}")))?;

    if !cfg.token.is_empty() {
        let value = format!("Bearer {}", cfg.token)
            .parse()
            .map_err(|e| Error::Protocol(format!("口令格式不合法: {e}")))?;
        request.headers_mut().insert("authorization", value);
    }

    let (stream, _) = tokio_tungstenite::connect_async(request)
        .await
        .map_err(|e| Error::Protocol(format!("连接上游失败: {e}")))?;

    tracing::info!(url = %cfg.url, "反向连接已建立");

    // 握手成了才算在线；后面任何一条退出路径都由守卫置回离线
    app.stats.set_reverse(&cfg.url, true);
    let _online = ReverseGuard {
        stats: &app.stats,
        url: &cfg.url,
    };

    let (mut sink, mut source) = stream.split();
    let mut events = app.bus.subscribe();

    // 与正向一致：先 lifecycle，再按间隔心跳
    if sink
        .send(axum_message(convert::lifecycle(app.router.self_id())))
        .await
        .is_err()
    {
        return Ok(());
    }
    let beat = tokio::time::sleep(Duration::from_millis(app.live.heartbeat_ms().max(1)));
    tokio::pin!(beat);

    // 客户端桥断了：反向连接也没了意义，主动断开，等桥回来再连
    let mut link = app.link();
    let gone = link_gone(&mut link);
    tokio::pin!(gone);

    loop {
        tokio::select! {
            incoming = source.next() => {
                match incoming {
                    Some(Ok(tokio_tungstenite::tungstenite::Message::Text(text))) => {
                        let Ok(request) = serde_json::from_str::<Value>(&text) else { continue };
                        let response = app.router.handle(&request).await;
                        if sink.send(axum_message(response)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(tokio_tungstenite::tungstenite::Message::Close(_))) | None => break,
                    Some(Err(err)) => {
                        tracing::debug!(error = %err, "反向连接读取失败");
                        break;
                    }
                    _ => {}
                }
            }
            event = events.recv() => {
                let Ok(event) = event else { continue };
                let Some(payload) = convert::event_with(&event, app.router.self_id(), app.live.report_self(), app.router.format()) else { continue };
                if sink.send(axum_message(payload)).await.is_err() {
                    break;
                }
            }
            _ = &mut beat, if app.live.heartbeat_ms() > 0 => {
                let interval = app.live.heartbeat_ms();
                let payload = convert::heartbeat(app.router.self_id(), interval);
                if sink.send(axum_message(payload)).await.is_err() {
                    break;
                }
                beat.as_mut().reset(tokio::time::Instant::now() + Duration::from_millis(interval));
            }
            // 客户端桥断了：主动断掉这条反向连接，等桥回来再重连
            _ = &mut gone => {
                tracing::debug!(url = %cfg.url, "客户端桥已断开，反向连接随之断开");
                let _ = sink
                    .send(tokio_tungstenite::tungstenite::Message::Close(None))
                    .await;
                break;
            }
        }
    }

    Ok(())
}

fn axum_message(value: Value) -> tokio_tungstenite::tungstenite::Message {
    tokio_tungstenite::tungstenite::Message::Text(value.to_string().into())
}
