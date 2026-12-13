//! HTTP 上报：OneBot 当客户端，把事件 POST 到用户配置的地址。
//!
//! 只订阅一次事件总线，配置随时可改：每发一条都重新取一遍当前目标，
//! 所以网页上增删上报地址不需要重启进程。

use std::sync::Arc;
use std::time::Duration;

use nekyra_config::HttpPostConfig;
use nekyra_onebot::convert;
use serde_json::Value;

use crate::App;
use crate::Stats;

/// 起后台任务，把总线上的事件转发给所有已开启的上报地址。
pub fn spawn(app: Arc<App>) {
    tokio::spawn(async move {
        let mut events = app.bus.subscribe();
        let client = reqwest::Client::new();

        loop {
            let Ok(event) = events.recv().await else {
                continue;
            };

            let targets = app.live.http_post_targets();
            if targets.is_empty() {
                continue;
            }
            let Some(payload) = convert::event_with(
                &event,
                app.router.self_id(),
                app.live.report_self(),
                app.router.format(),
            ) else {
                continue;
            };
            let self_id = app.router.self_id();

            // 每个目标各发各的，一个地址慢不拖累其他地址
            for target in targets {
                let client = client.clone();
                let payload = payload.clone();
                let app = app.clone();
                tokio::spawn(async move {
                    post(&client, &target, self_id, &payload, &app.stats).await;
                });
            }
        }
    });
}

async fn post(
    client: &reqwest::Client,
    target: &HttpPostConfig,
    self_id: i64,
    payload: &Value,
    stats: &Stats,
) {
    let mut request = client
        .post(&target.url)
        .header("Content-Type", "application/json")
        .header("X-Self-ID", self_id.to_string())
        .header("X-Client-Role", "Universal")
        .timeout(Duration::from_millis(target.timeout_ms.max(1)))
        .body(payload.to_string());

    if !target.token.is_empty() {
        request = request.bearer_auth(&target.token);
    }

    match request.send().await {
        Ok(response) => {
            let status = response.status();
            let body = response.text().await.unwrap_or_default();
            if status.is_success() {
                stats.post_ok();
                tracing::debug!(url = %target.url, %status, "HTTP 上报成功");
                // 回执体按 OneBot 11 可能带快速操作，这里先只记录下来
                if !body.trim().is_empty() {
                    tracing::debug!(url = %target.url, body = %body, "HTTP 上报回执");
                }
            } else {
                stats.post_err();
                tracing::warn!(url = %target.url, %status, "HTTP 上报被拒绝");
            }
        }
        Err(err) => {
            stats.post_err();
            tracing::warn!(url = %target.url, error = %err, "HTTP 上报失败");
        }
    }
}
