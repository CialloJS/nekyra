//! 事件的一行人话。
//!
//! 上报体是给下游看的，日志是给人看的：这里把同一条事件压成一行——
//! 谁、在哪、做了什么，扫一眼就能明白。字段取值与上报体保持一致。

use nekyra_core::{Element, Event, FileBrief, Notice, Request, Scene};

/// 一条事件 → 一行文本。
pub fn event(event: &Event, self_id: i64) -> String {
    match event {
        Event::Message(message) => {
            let scene = match message.contact.scene {
                Scene::Group => format!("群 {}", message.contact.peer),
                Scene::Private => format!("私聊 {}", message.contact.peer),
            };
            let who = if message.sender.nickname.is_empty() {
                message.sender.uin.to_string()
            } else {
                format!("{}({})", message.sender.nickname, message.sender.uin)
            };
            let mark = if self_id != 0 && message.sender.uin == self_id {
                "（自己）"
            } else {
                ""
            };
            let body = flat(&message.plain_text());
            let body = if body.is_empty() {
                hint(&message.elements)
            } else {
                body
            };
            format!("消息/{scene} {who}{mark}: {body}")
        }
        Event::Notice(notice) => notice_line(notice),
        Event::Request(request) => request_line(request),
        // 回填与快照只是补显示，不是用户看得见的「发生了一件事」
        Event::History(list) => format!("历史/{} 条", list.len()),
        Event::Recent(list) => format!("会话列表/{} 个", list.len()),
    }
}

fn notice_line(notice: &Notice) -> String {
    match notice {
        Notice::GroupIncrease {
            contact,
            operator,
            user,
            approve,
            ..
        } => format!(
            "通知/群成员增加 群={} 操作者={operator} 成员={user} 方式={}",
            contact.peer,
            if *approve {
                "管理员放行"
            } else {
                "邀请"
            }
        ),
        Notice::GroupDecrease {
            contact,
            operator,
            user,
            ..
        } => {
            format!(
                "通知/群成员减少 群={} 操作者={operator} 成员={user}",
                contact.peer
            )
        }
        Notice::GroupAdmin {
            contact, user, set, ..
        } => format!(
            "通知/{} 群={} 成员={user}",
            if *set {
                "设置管理员"
            } else {
                "取消管理员"
            },
            contact.peer
        ),
        Notice::GroupBan {
            contact,
            operator,
            user,
            duration,
            ..
        } => format!(
            "通知/{} 群={} 操作者={operator} 成员={user} 时长={duration}s",
            if *duration > 0 {
                "禁言"
            } else {
                "解除禁言"
            },
            contact.peer
        ),
        Notice::GroupRecall {
            contact,
            operator,
            user,
            message_id,
            ..
        } => format!(
            "通知/群撤回 群={} 操作者={operator} 发送者={user} 消息={message_id}",
            contact.peer
        ),
        Notice::FriendRecall {
            user, message_id, ..
        } => {
            format!("通知/私聊撤回 用户={user} 消息={message_id}")
        }
        Notice::Poke {
            contact,
            user,
            target,
            ..
        } => match contact.scene {
            Scene::Group => format!("通知/戳一戳 群={} 发起={user} 目标={target}", contact.peer),
            Scene::Private => format!(
                "通知/戳一戳 私聊={} 发起={user} 目标={target}",
                contact.peer
            ),
        },
        Notice::FriendAdd { user, .. } => format!("通知/通过好友 用户={user}"),
        Notice::OfflineFile { user, file, .. } => {
            format!("通知/离线文件 用户={user} 文件={}", brief(file))
        }
    }
}

fn request_line(request: &Request) -> String {
    match request {
        Request::Group {
            contact,
            user,
            invite,
            comment,
            flag,
            ..
        } => format!(
            "请求/{} 群={} 用户={user} 附言={} flag={flag}",
            if *invite {
                "入群邀请"
            } else {
                "入群申请"
            },
            contact.peer,
            quoted(comment)
        ),
        Request::Friend {
            user,
            comment,
            flag,
            ..
        } => {
            format!(
                "请求/加好友 用户={user} 附言={} flag={flag}",
                quoted(comment)
            )
        }
    }
}

fn brief(file: &FileBrief) -> String {
    format!("{}({} 字节)", file.name, file.size)
}

/// 没有正文时说明带了些什么，别只写「空」让人以为是丢包。
fn hint(elements: &[Element]) -> String {
    if elements.is_empty() {
        return "(空)".to_string();
    }
    let kinds: Vec<&str> = elements
        .iter()
        .map(|element| match element {
            Element::Text { .. } => "文本",
            Element::At { .. } => "@",
            Element::MentionAll => "@全体",
            Element::Reply { .. } => "引用",
            Element::Face { .. } => "表情",
            Element::Image { .. } => "图片",
            Element::Voice { .. } => "语音",
            Element::Video { .. } => "视频",
            Element::File { .. } => "文件",
            Element::Json { .. } | Element::Xml { .. } => "卡片",
            Element::Poke { .. } => "戳一戳",
            Element::Dice { .. } => "骰子",
            Element::Rps { .. } => "猜拳",
            Element::Mface { .. } => "表情包",
            Element::Markdown { .. } => "markdown",
            Element::Tip { .. } => "系统提示",
            Element::Music(_) => "音乐",
            Element::Contact { .. } => "推荐",
            Element::Location { .. } => "位置",
            Element::Share { .. } => "链接",
            Element::Forward { .. } => "合并转发",
            Element::Anonymous { .. } => "匿名",
        })
        .collect();
    format!("(空: {})", kinds.join("+"))
}

/// 附言常为空，空就写「无」，别留一串看不见的引号。
fn quoted(comment: &str) -> String {
    let comment = flat(comment);
    if comment.is_empty() {
        "无".to_string()
    } else {
        format!("\"{comment}\"")
    }
}

/// 压成一行：正文里的换行、制表符会把一行日志拆散，统一换成空格。
fn flat(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}
