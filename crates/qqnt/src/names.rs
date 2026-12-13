//! uid → 号码的换算表。
//!
//! 灰条、入群申请这类载荷里，内核只给 `u_xxx` 这种 uid，而 OneBot 的
//! `user_id` 必须是号码。换算得问客户端，一次问一批，答案留在这里给解析用。

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{OnceLock, RwLock};

use serde_json::Value;

fn table() -> &'static RwLock<HashMap<String, i64>> {
    static TABLE: OnceLock<RwLock<HashMap<String, i64>>> = OnceLock::new();
    TABLE.get_or_init(|| RwLock::new(HashMap::new()))
}

/// 当前登录的号码。戳一戳这类「自己 ↔ 对方」成对出现的载荷，要知道哪一方
/// 是自己才能定出会话；登录流程拿到账号时写进来。
fn myself() -> &'static AtomicI64 {
    static SELF: AtomicI64 = AtomicI64::new(0);
    &SELF
}

/// 记下当前登录的号码。
pub fn set_self(uin: i64) {
    myself().store(uin, Ordering::Relaxed);
}

/// 当前登录的号码；还不知道时为 None。
pub fn self_uin() -> Option<i64> {
    match myself().load(Ordering::Relaxed) {
        0 => None,
        uin => Some(uin),
    }
}

/// 已经问过客户端的 uid：问不出来（不是好友、群成员没缓存）的就别再问了，
/// 否则每来一条消息都要为同一个 uid 打一趟桥。
fn asked() -> &'static RwLock<HashSet<String>> {
    static ASKED: OnceLock<RwLock<HashSet<String>>> = OnceLock::new();
    ASKED.get_or_init(|| RwLock::new(HashSet::new()))
}

/// 已知的 uid → 号码。
pub fn uin(uid: &str) -> Option<i64> {
    table().read().ok()?.get(uid).copied()
}

/// 记一批换算结果，同时把这些 uid 标成问过。
pub fn remember(pairs: Vec<(String, i64)>) {
    let mut table = table().write().unwrap();
    let mut asked = asked().write().unwrap();
    for (uid, uin) in pairs {
        asked.insert(uid.clone());
        table.insert(uid, uin);
    }
}

/// 撤掉「问过」的标记：这趟没问出来是桥出错（临时故障），下次还得再试。
pub fn forget(uids: &[String]) {
    let mut asked = asked().write().unwrap();
    for uid in uids {
        asked.remove(uid);
    }
}

/// 载荷里还没问过的 uid。
///
/// 顺手把它们标成问过：换算失败（比如对方不是好友）也算问过，不然同一条
/// 消息的每次重复投递都要再打一趟桥。
pub fn gaps(payload: &Value, limit: usize) -> Vec<String> {
    let mut found = Vec::new();
    collect(payload, &mut found);
    let mut asked = asked().write().unwrap();
    found.retain(|uid| asked.insert(uid.clone()));
    found.truncate(limit);
    found
}

fn collect(node: &Value, out: &mut Vec<String>) {
    match node {
        Value::String(text) => {
            // `jsonGrayTipElement.jsonStr` 这类字段是一段 JSON 文本，uid 裹在
            // 里面；按 JSON 解一层再找，不靠字符串匹配
            if text.starts_with('{') || text.starts_with('[') {
                if let Ok(inner) = serde_json::from_str::<Value>(text) {
                    collect(&inner, out);
                    return;
                }
            }
            if text.starts_with("u_") && text.len() > 2 && !out.iter().any(|seen| seen == text) {
                out.push(text.clone());
            }
        }
        Value::Array(items) => items.iter().for_each(|item| collect(item, out)),
        Value::Object(map) => map.values().for_each(|item| collect(item, out)),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn 灰条_json_里的_uid_也要问() {
        // 戳一戳灰条的双方只写在 `jsonStr` 这段 JSON 文本里
        let payload = json!({
            "elements": [{
                "grayTipElement": {
                    "subElementType": "17",
                    "jsonGrayTipElement": {
                        "busiId": "1061",
                        "jsonStr": "{\"items\":[{\"type\":\"qq\",\"uid\":\"u_gray_owner\"},{\"type\":\"qq\",\"uid\":\"u_gray_peer\"}]}"
                    }
                }
            }]
        });
        assert_eq!(
            gaps(&payload, 8),
            vec!["u_gray_owner".to_string(), "u_gray_peer".to_string()]
        );
        // 问过的不再重复问
        assert!(gaps(&payload, 8).is_empty());
    }
}
