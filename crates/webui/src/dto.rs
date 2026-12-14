//! 通知与请求 → 网页用的 JSON。
//!
//! 只求前端一眼能看懂：`kind` 说是什么事，其余字段平铺。这里不套 OneBot 的
//! 事件格式——那是给机器人程序看的，网页要的是「谁、在哪个群、干了什么」。

use nekyra_core::{ContactId, Notice, Request};
use serde_json::{Value, json};

/// 会话摊平成两个字段，前端拿它定位会话。
fn contact(contact: ContactId) -> (Value, Value) {
    (json!(contact.scene.as_str()), json!(contact.peer))
}

pub fn notice(notice: &Notice) -> Value {
    match notice {
        Notice::GroupIncrease {
            contact: at,
            operator,
            user,
            approve,
            time,
        } => {
            let (scene, peer) = contact(*at);
            json!({
                "kind": "group_increase", "scene": scene, "peer": peer,
                "operator": operator, "user": user, "approve": approve, "time": time,
            })
        }
        Notice::GroupDecrease {
            contact: at,
            operator,
            user,
            time,
        } => {
            let (scene, peer) = contact(*at);
            json!({
                "kind": "group_decrease", "scene": scene, "peer": peer,
                "operator": operator, "user": user, "time": time,
            })
        }
        Notice::GroupAdmin {
            contact: at,
            user,
            set,
            time,
        } => {
            let (scene, peer) = contact(*at);
            json!({
                "kind": "group_admin", "scene": scene, "peer": peer,
                "user": user, "set": set, "time": time,
            })
        }
        Notice::GroupBan {
            contact: at,
            operator,
            user,
            duration,
            time,
        } => {
            let (scene, peer) = contact(*at);
            json!({
                "kind": "group_ban", "scene": scene, "peer": peer,
                "operator": operator, "user": user, "duration": duration, "time": time,
            })
        }
        Notice::GroupRecall {
            contact: at,
            operator,
            user,
            message_id,
            time,
        } => {
            let (scene, peer) = contact(*at);
            json!({
                "kind": "group_recall", "scene": scene, "peer": peer,
                "operator": operator, "user": user, "message_id": message_id, "time": time,
            })
        }
        Notice::FriendRecall {
            user,
            message_id,
            time,
        } => json!({
            "kind": "friend_recall", "scene": "private", "peer": user,
            "user": user, "message_id": message_id, "time": time,
        }),
        Notice::Poke {
            contact: at,
            user,
            target,
            text,
            time,
        } => {
            let (scene, peer) = contact(*at);
            json!({
                "kind": "poke", "scene": scene, "peer": peer,
                "user": user, "target": target, "text": text, "time": time,
            })
        }
        Notice::FriendAdd { user, time } => json!({
            "kind": "friend_add", "scene": "private", "peer": user, "user": user, "time": time,
        }),
        Notice::OfflineFile { user, file, time } => json!({
            "kind": "offline_file", "scene": "private", "peer": user, "user": user,
            "file": { "id": file.id, "name": file.name, "size": file.size, "url": file.url },
            "time": time,
        }),
    }
}

pub fn request(request: &Request) -> Value {
    match request {
        Request::Group {
            contact: at,
            user,
            invite,
            comment,
            flag,
            time,
        } => {
            let (scene, peer) = contact(*at);
            json!({
                "kind": "group", "scene": scene, "peer": peer, "user": user,
                "invite": invite, "comment": comment, "flag": flag, "time": time,
            })
        }
        Request::Friend {
            user,
            comment,
            flag,
            time,
        } => json!({
            "kind": "friend", "scene": "private", "peer": user, "user": user,
            "comment": comment, "flag": flag, "time": time,
        }),
    }
}
