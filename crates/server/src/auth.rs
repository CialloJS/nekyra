use std::collections::HashMap;

use axum::http::HeaderMap;

/// 口令为空表示不校验。兼容 `Authorization: Bearer` 与 `?access_token=` 两种写法。
pub fn authorized(token: &str, headers: &HeaderMap, query: &HashMap<String, String>) -> bool {
    if token.is_empty() {
        return true;
    }

    if let Some(value) = headers
        .get("authorization")
        .and_then(|value| value.to_str().ok())
    {
        let value = value.trim();
        if let Some(rest) = value
            .strip_prefix("Bearer ")
            .or_else(|| value.strip_prefix("bearer "))
        {
            if rest.trim() == token {
                return true;
            }
        }
        if value == token {
            return true;
        }
    }

    query
        .get("access_token")
        .map(|value| value == token)
        .unwrap_or(false)
}
