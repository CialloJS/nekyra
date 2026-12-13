//! 前端产物：构建好的 `webui/dist` 在编译期嵌进二进制。
//!
//! 单页应用只有一份 `index.html`，路由都在前端做，所以任何认不出的路径
//! 都回 `index.html`，让前端自己解析。

use axum::body::Body;
use axum::http::{StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use rust_embed::RustEmbed;

#[derive(RustEmbed)]
#[folder = "../../webui/dist"]
struct Assets;

/// 静态文件：命中就给文件，没命中就交回首页。
pub async fn static_handler(uri: Uri) -> Response {
    let path = uri.path().trim_start_matches('/');
    let path = if path.is_empty() { "index.html" } else { path };
    match serve_file(path) {
        Some(response) => response,
        None => serve_file("index.html").unwrap_or_else(|| {
            (
                StatusCode::NOT_FOUND,
                "前端产物缺失：请先在 webui 目录执行 npm run build",
            )
                .into_response()
        }),
    }
}

fn serve_file(path: &str) -> Option<Response> {
    let file = Assets::get(path)?;
    let mime = mime_guess::from_path(path).first_or_octet_stream();
    Some(
        (
            // 前端构建产物带内容哈希，可以长缓存；首页必须每次回源
            [
                (header::CONTENT_TYPE, mime.as_ref()),
                (header::CACHE_CONTROL, cache_of(path)),
            ],
            Body::from(file.data.into_owned()),
        )
            .into_response(),
    )
}

fn cache_of(path: &str) -> &'static str {
    if path == "index.html" {
        "no-cache"
    } else {
        "public, max-age=31536000, immutable"
    }
}
