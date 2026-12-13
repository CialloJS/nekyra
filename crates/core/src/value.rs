//! JSON 取值兜底。
//!
//! 同一个字段在两端形态并不稳定：内核把数字写成 `"123"`，OneBot 客户端
//! 有时又给回 `123`；布尔时而是 `true`，时而是 `1`。所有跨边界的取值都走
//! 这里，免得每个调用点各写一套 match。

use serde_json::Value;

/// 文本投影：数字与布尔也当文本收，避免 id 的数字形态直接丢失。
pub fn text(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Number(number)) => number.to_string(),
        Some(Value::Bool(flag)) => flag.to_string(),
        _ => String::new(),
    }
}

/// 整数投影：接受数字、数字字符串与布尔。
pub fn int(value: Option<&Value>) -> Option<i64> {
    match value? {
        Value::Number(number) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|v| v as i64)),
        Value::String(text) => text.trim().parse().ok(),
        Value::Bool(flag) => Some(i64::from(*flag)),
        _ => None,
    }
}

/// 布尔投影：接受布尔、数字与 `"true"` / `"1"`。
pub fn flag(value: Option<&Value>) -> bool {
    match value {
        Some(Value::Bool(flag)) => *flag,
        Some(Value::Number(number)) => number.as_i64().unwrap_or(0) != 0,
        Some(Value::String(text)) => text == "true" || text == "1",
        _ => false,
    }
}

/// 非空文本：空串一律当作没有，省掉调用点的 `filter`。
pub fn text_or_none(value: Option<&Value>) -> Option<String> {
    let text = text(value);
    if text.is_empty() { None } else { Some(text) }
}
