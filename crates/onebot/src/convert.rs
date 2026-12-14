use nekyra_core::{
    Element, Error, Event, FileBrief, ForwardNode, Message, Music, Notice, Request, Result, Scene,
    int, text,
};
use serde_json::{Value, json};

/// 上报体里 `message` 字段的形态。
///
/// OneBot 11 两种都允许：数组（消息段）最稳，字符串（CQ 码）兼容只认字符串的
/// 老客户端。默认给数组，配置里可以切。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Array,
    String,
}

impl Format {
    pub fn parse(value: &str) -> Self {
        if value.trim().eq_ignore_ascii_case("string") {
            Self::String
        } else {
            Self::Array
        }
    }
}

/// 内部事件 → OneBot 11 上报体（`message` 用消息段数组）。
///
/// `self_events` 为假时，本账号自己发出的消息不上报：OneBot 的下游只认
/// 「收到」，自己的话混进去就会被当成别人说的。
pub fn event(event: &Event, self_id: i64, self_events: bool) -> Option<Value> {
    event_with(event, self_id, self_events, Format::Array)
}

/// 同上，可指定 `message` 的形态。
pub fn event_with(event: &Event, self_id: i64, self_events: bool, format: Format) -> Option<Value> {
    match event {
        Event::Message(message) => {
            if !self_events && self_id != 0 && message.sender.uin == self_id {
                return None;
            }
            Some(message_event(message, self_id, now(), format))
        }
        Event::Notice(notice) => {
            // 自己发起的戳一戳不上报：下游会把它当成「别人戳我」再响应一遍，
            // 等于自己触发自己（和消息一样，是否上报自己交给 `report_self`）
            if let Notice::Poke { user, .. } = notice {
                if !self_events && self_id != 0 && *user == self_id {
                    return None;
                }
            }
            Some(notice_event(notice, self_id))
        }
        Event::Request(request) => Some(request_event(request, self_id)),
        // 历史消息与会话快照不是「刚发生的事」：上报上去下游会把旧消息当成
        // 新消息再处理一遍。要历史的走 `get_group_msg_history` 这类主动接口。
        Event::History(_) | Event::Recent(_) => None,
    }
}

/// 单条消息 → OneBot 消息对象（`get_msg` 用）。
///
/// 与事件里的那份同形，只去掉 `post_type`：它不是事件。
pub fn message_json(message: &Message, self_id: i64, format: Format) -> Value {
    let time = if message.timestamp > 0 {
        message.timestamp
    } else {
        now()
    };
    let mut body = message_event(message, self_id, time, format);
    if let Some(map) = body.as_object_mut() {
        map.remove("post_type");
    }
    body
}

fn message_event(message: &Message, self_id: i64, time: i64, format: Format) -> Value {
    let private = message.contact.scene == Scene::Private;
    let raw = to_cq(&message.elements);
    let body = match format {
        Format::Array => segments(&message.elements),
        Format::String => Value::String(raw.clone()),
    };

    json!({
        "time": time,
        "self_id": self_id,
        "post_type": "message",
        "message_type": if private { "private" } else { "group" },
        "sub_type": if private { "friend" } else { "normal" },
        "message_id": message.id,
        // 会话内序号：NapCat / go-cqhttp 都带这个字段，历史翻页时原样传回来
        "message_seq": message.seq,
        "user_id": message.sender.uin,
        "group_id": if private { Value::Null } else { json!(message.contact.peer) },
        "message": body,
        "raw_message": raw,
        "font": 0,
        "sender": {
            "user_id": message.sender.uin,
            "nickname": message.sender.nickname,
            "card": message.sender.card.clone().unwrap_or_default(),
        },
    })
}

/// 通知事件 → OneBot 上报体。
fn notice_event(notice: &Notice, self_id: i64) -> Value {
    match notice {
        Notice::GroupIncrease {
            contact,
            operator,
            user,
            approve,
            time,
        } => json!({
            "time": time, "self_id": self_id, "post_type": "notice",
            "notice_type": "group_increase",
            "sub_type": if *approve { "approve" } else { "invite" },
            "group_id": contact.peer, "operator_id": operator, "user_id": user,
        }),
        Notice::GroupDecrease {
            contact,
            operator,
            user,
            time,
        } => json!({
            "time": time, "self_id": self_id, "post_type": "notice",
            "notice_type": "group_decrease", "sub_type": "leave",
            "group_id": contact.peer, "operator_id": operator, "user_id": user,
        }),
        Notice::GroupAdmin {
            contact,
            user,
            set,
            time,
        } => json!({
            "time": time, "self_id": self_id, "post_type": "notice",
            "notice_type": "group_admin",
            "sub_type": if *set { "set" } else { "unset" },
            "group_id": contact.peer, "user_id": user,
        }),
        Notice::GroupBan {
            contact,
            operator,
            user,
            duration,
            time,
        } => json!({
            "time": time, "self_id": self_id, "post_type": "notice",
            "notice_type": "group_ban",
            "sub_type": if *duration > 0 { "ban" } else { "lift_ban" },
            "group_id": contact.peer, "operator_id": operator, "user_id": user,
            "duration": duration,
        }),
        Notice::GroupRecall {
            contact,
            operator,
            user,
            message_id,
            time,
        } => json!({
            "time": time, "self_id": self_id, "post_type": "notice",
            "notice_type": "group_recall",
            "group_id": contact.peer, "operator_id": operator, "user_id": user,
            "message_id": message_id,
        }),
        Notice::FriendRecall {
            user,
            message_id,
            time,
        } => json!({
            "time": time, "self_id": self_id, "post_type": "notice",
            "notice_type": "friend_recall", "user_id": user, "message_id": message_id,
        }),
        Notice::Poke {
            contact,
            user,
            target,
            time,
            ..
        } => {
            let mut body = json!({
                "time": time, "self_id": self_id, "post_type": "notice",
                "notice_type": "notify", "sub_type": "poke",
                "user_id": user, "target_id": target,
            });
            // 私聊没有群号，就不带这个字段，别让下游把 0 当成一个群
            if contact.scene == Scene::Group {
                body["group_id"] = json!(contact.peer);
            }
            body
        }
        Notice::FriendAdd { user, time } => json!({
            "time": time, "self_id": self_id, "post_type": "notice",
            "notice_type": "friend_add", "user_id": user,
        }),
        Notice::OfflineFile { user, file, time } => json!({
            "time": time, "self_id": self_id, "post_type": "notice",
            "notice_type": "offline_file", "user_id": user, "file": file_json(file),
        }),
    }
}

/// 请求事件 → OneBot 上报体。`flag` 下游要原样带回来才能应答。
fn request_event(request: &Request, self_id: i64) -> Value {
    match request {
        Request::Group {
            contact,
            user,
            invite,
            comment,
            flag,
            time,
        } => json!({
            "time": time, "self_id": self_id, "post_type": "request",
            "request_type": "group",
            "sub_type": if *invite { "invite" } else { "add" },
            "group_id": contact.peer, "user_id": user, "comment": comment, "flag": flag,
        }),
        Request::Friend {
            user,
            comment,
            flag,
            time,
        } => json!({
            "time": time, "self_id": self_id, "post_type": "request",
            "request_type": "friend", "user_id": user, "comment": comment, "flag": flag,
        }),
    }
}

/// 通知里的文件摘要。`busid` 是 OneBot 约定的文件业务号，离线文件沿用 102。
fn file_json(file: &FileBrief) -> Value {
    json!({
        "id": file.id,
        "name": file.name,
        "size": file.size,
        "busid": 102,
        "url": file.url,
    })
}

/// 传输就绪：每条新连接先播这一条，下游据此认为连接可用。
pub fn lifecycle(self_id: i64) -> Value {
    json!({
        "time": now(),
        "self_id": self_id,
        "post_type": "meta_event",
        "meta_event_type": "lifecycle",
        "sub_type": "enable",
    })
}

/// 心跳：`interval` 是配置的毫秒间隔，下游据此判断我们还在。
pub fn heartbeat(self_id: i64, interval: u64) -> Value {
    json!({
        "time": now(),
        "self_id": self_id,
        "post_type": "meta_event",
        "meta_event_type": "heartbeat",
        "interval": interval,
        "status": { "online": true, "good": true },
    })
}

/// 元素列表 → OneBot 消息段数组。
pub fn segments(elements: &[Element]) -> Value {
    Value::Array(elements.iter().map(segment).collect())
}

/// 单个元素 → 一个 OneBot 消息段。
fn segment(element: &Element) -> Value {
    match element {
        Element::Text { text } => json!({ "type": "text", "data": { "text": text } }),
        Element::At { uin, name } => json!({
            "type": "at",
            "data": { "qq": uin.to_string(), "name": name.clone().unwrap_or_default() }
        }),
        Element::MentionAll => json!({ "type": "at", "data": { "qq": "all" } }),
        Element::Face { id, big } => json!({
            "type": "face",
            "data": { "id": id, "big": if *big { "1" } else { "0" } }
        }),
        Element::Image {
            url,
            file,
            summary,
            sub_type,
            width,
            height,
        } => {
            let mut data = json!({
                "file": file.clone().unwrap_or_default(),
                "url": url,
                "summary": summary,
                "sub_type": sub_type.to_string(),
            });
            if let (Some(width), Some(height)) = (width, height) {
                data["width"] = json!(width.to_string());
                data["height"] = json!(height.to_string());
            }
            json!({ "type": "image", "data": data })
        }
        Element::Voice {
            url,
            file,
            duration,
            magic,
        } => json!({
            "type": "record",
            "data": {
                "file": file.clone().unwrap_or_default(),
                "url": url,
                "duration": duration,
                "magic": if *magic { "1" } else { "0" },
            }
        }),
        Element::Video {
            url,
            file,
            summary,
            width,
            height,
        } => {
            let mut data = json!({
                "file": file.clone().unwrap_or_default(),
                "url": url,
                "summary": summary,
            });
            if let (Some(width), Some(height)) = (width, height) {
                data["width"] = json!(width.to_string());
                data["height"] = json!(height.to_string());
            }
            json!({ "type": "video", "data": data })
        }
        Element::File {
            name, url, size, ..
        } => json!({
            "type": "file",
            "data": { "file": name, "url": url, "file_size": size }
        }),
        Element::Reply { id } => json!({ "type": "reply", "data": { "id": id } }),
        Element::Json { data } => json!({ "type": "json", "data": { "data": data } }),
        Element::Xml { data } => json!({ "type": "xml", "data": { "data": data } }),
        Element::Poke { id } => json!({ "type": "poke", "data": { "id": id } }),
        Element::Dice { id } => json!({ "type": "dice", "data": { "id": id } }),
        Element::Rps { id } => json!({ "type": "rps", "data": { "id": id } }),
        Element::Mface {
            emoji_id,
            emoji_package_id,
            key,
            summary,
        } => json!({
            "type": "mface",
            "data": {
                "emoji_id": emoji_id,
                "emoji_package_id": emoji_package_id,
                "key": key,
                "summary": summary,
            }
        }),
        Element::Markdown { content } => {
            json!({ "type": "markdown", "data": { "content": content } })
        }
        Element::Music(music) => json!({
            "type": "music",
            "data": {
                "type": music.kind,
                "id": music.id,
                "url": music.url,
                "audio": music.audio,
                "title": music.title,
                "content": music.content,
                "image": music.image,
            }
        }),
        Element::Contact { kind, id } => {
            json!({ "type": "contact", "data": { "type": kind, "id": id } })
        }
        Element::Location {
            lat,
            lon,
            title,
            content,
        } => json!({
            "type": "location",
            "data": { "lat": lat, "lon": lon, "title": title, "content": content }
        }),
        Element::Share {
            url,
            title,
            content,
            image,
        } => json!({
            "type": "share",
            "data": { "url": url, "title": title, "content": content, "image": image }
        }),
        Element::Forward { id, nodes } => {
            let mut data = json!({ "id": id.clone().unwrap_or_default() });
            // 自建的合并转发是 ark 卡片，没有 resId 可以回查：内容只剩每条
            // 被转发消息的一行摘要，随段一起给出去，下游才不会只看到一条空转发
            if !nodes.is_empty() {
                data["content"] = Value::Array(
                    nodes
                        .iter()
                        .map(|node| {
                            json!({
                                "type": "node",
                                "data": {
                                    "user_id": node.uin.to_string(),
                                    "nickname": node.nickname,
                                    "content": segments(&node.elements),
                                }
                            })
                        })
                        .collect(),
                );
            }
            json!({ "type": "forward", "data": data })
        }
        Element::Anonymous { ignore } => json!({
            "type": "anonymous",
            "data": { "ignore": if *ignore { "1" } else { "0" } }
        }),
        // 系统提示在 OneBot 侧没有对应段类型，按纯文本上报最不容易让调用方炸
        Element::Tip { text, .. } => json!({ "type": "text", "data": { "text": text } }),
    }
}

/// OneBot `message` 字段 → 元素列表，兼容纯字符串（含 CQ 码）与消息段数组。
pub fn parse_message(value: &Value) -> Result<Vec<Element>> {
    parse_message_escaped(value, false)
}

/// 同上；`auto_escape` 为真时字符串消息里的 CQ 码按纯文本处理。
pub fn parse_message_escaped(value: &Value, auto_escape: bool) -> Result<Vec<Element>> {
    match value {
        Value::String(text) => Ok(if auto_escape {
            vec![Element::Text { text: text.clone() }]
        } else {
            parse_cq(text)
        }),
        Value::Array(items) => parse_segments(items),
        Value::Null => Ok(Vec::new()),
        _ => Err(Error::Protocol("message 字段格式不合法".into())),
    }
}

/// OneBot 消息段数组 → 元素列表。
pub fn parse_segments(items: &[Value]) -> Result<Vec<Element>> {
    let list: Vec<Element> = items.iter().map(parse_segment).collect::<Result<_>>()?;
    Ok(merge_nodes(list))
}

/// 多个 `node` 段合起来才是一条合并转发，解析完要把它们并成一个。
///
/// OneBot 允许一条消息里排好几个 `node` 段（`send_msg` 里发合并转发就这么写），
/// 而客户端一次只认一个转发体，所以这里按首次出现的位置合成一段。
fn merge_nodes(list: Vec<Element>) -> Vec<Element> {
    let has_nodes = list.iter().any(
        |element| matches!(element, Element::Forward { id: None, nodes } if !nodes.is_empty()),
    );
    if !has_nodes {
        return list;
    }

    let mut out = Vec::with_capacity(list.len());
    let mut nodes = Vec::new();
    let mut slot = None;
    for element in list {
        match element {
            Element::Forward {
                id: None,
                nodes: mut part,
            } if !part.is_empty() => {
                if slot.is_none() {
                    slot = Some(out.len());
                }
                nodes.append(&mut part);
            }
            other => out.push(other),
        }
    }
    if let Some(index) = slot {
        out.insert(index, Element::Forward { id: None, nodes });
    }
    out
}

fn parse_segment(segment: &Value) -> Result<Element> {
    let kind = segment
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let data = segment.get("data").cloned().unwrap_or(Value::Null);
    build(kind, &data).ok_or_else(|| Error::Unsupported(format!("消息段类型 {kind}")))
}

/// 按类型名与参数建元素。认不出给 None，由调用方决定是报错还是降级。
fn build(kind: &str, data: &Value) -> Option<Element> {
    let text_of = |key: &str| text(data.get(key));
    let opt = |key: &str| {
        data.get(key)
            .and_then(Value::as_str)
            .map(str::to_string)
            .filter(|v| !v.is_empty())
    };

    Some(match kind {
        "text" => Element::Text {
            text: text_of("text"),
        },
        "at" => match text_of("qq").as_str() {
            // qq=all 是 @全体成员，别当成号码 0
            "all" => Element::MentionAll,
            qq => Element::At {
                uin: qq.parse().unwrap_or(0),
                name: opt("name"),
            },
        },
        "face" => Element::Face {
            id: text_of("id"),
            big: matches!(text_of("big").as_str(), "1" | "true"),
        },
        "image" => Element::Image {
            url: opt("url"),
            file: opt("file"),
            summary: opt("summary"),
            sub_type: int(data.get("sub_type")).unwrap_or(0).clamp(0, 255) as u8,
            width: int(data.get("width")).map(|v| v.max(0) as u32),
            height: int(data.get("height")).map(|v| v.max(0) as u32),
        },
        "record" => Element::Voice {
            url: opt("url"),
            file: opt("file"),
            duration: int(data.get("duration")).map(|v| v.max(0) as u32),
            magic: matches!(text_of("magic").as_str(), "1" | "true"),
        },
        "video" => Element::Video {
            url: opt("url"),
            file: opt("file"),
            summary: opt("summary"),
            width: int(data.get("width")).map(|v| v.max(0) as u32),
            height: int(data.get("height")).map(|v| v.max(0) as u32),
        },
        "file" => Element::File {
            name: text_of("file"),
            url: opt("url"),
            size: int(data.get("file_size")).map(|v| v.max(0) as u64),
            folder: None,
        },
        "reply" => Element::Reply { id: text_of("id") },
        "json" => Element::Json {
            data: text_of("data"),
        },
        "xml" => Element::Xml {
            data: text_of("data"),
        },
        "poke" | "shake" => Element::Poke { id: text_of("id") },
        "dice" => Element::Dice { id: text_of("id") },
        "rps" => Element::Rps { id: text_of("id") },
        "mface" => Element::Mface {
            emoji_id: text_of("emoji_id"),
            emoji_package_id: text_of("emoji_package_id"),
            key: text_of("key"),
            summary: opt("summary"),
        },
        "markdown" => Element::Markdown {
            content: text_of("content"),
        },
        "music" => Element::Music(Music {
            kind: {
                let kind = text_of("type");
                if kind.is_empty() {
                    "custom".to_string()
                } else {
                    kind
                }
            },
            id: opt("id"),
            url: opt("url"),
            audio: opt("audio"),
            title: opt("title"),
            content: opt("content"),
            image: opt("image"),
        }),
        "contact" => Element::Contact {
            kind: text_of("type"),
            id: text_of("id"),
        },
        "location" => Element::Location {
            lat: data.get("lat").and_then(Value::as_f64).unwrap_or_default(),
            lon: data.get("lon").and_then(Value::as_f64).unwrap_or_default(),
            title: text_of("title"),
            content: text_of("content"),
        },
        "share" => Element::Share {
            url: text_of("url"),
            title: text_of("title"),
            content: text_of("content"),
            image: opt("image"),
        },
        "forward" => Element::Forward {
            id: opt("id"),
            nodes: Vec::new(),
        },
        "node" => Element::Forward {
            id: None,
            nodes: vec![node(data)?],
        },
        "anonymous" => Element::Anonymous {
            ignore: matches!(text_of("ignore").as_str(), "1" | "true"),
        },
        _ => return None,
    })
}

/// 合并转发里的一条节点。`content` 既可以是消息段数组，也可以是 CQ 字符串。
fn node(data: &Value) -> Option<ForwardNode> {
    let id = data
        .get("id")
        .and_then(Value::as_str)
        .map(str::to_string)
        .filter(|v| !v.is_empty());
    let elements = match data.get("content") {
        Some(Value::String(text)) => parse_cq(text),
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|item| parse_segment(item).ok())
            .collect(),
        _ => Vec::new(),
    };
    // 昵称：OneBot 11 写 `nickname`，go-cqhttp 那套习惯写 `name`，两个都认
    let nickname = match text(data.get("name")) {
        name if !name.is_empty() => name,
        _ => text(data.get("nickname")),
    };
    Some(ForwardNode {
        id,
        uin: int(data.get("user_id"))
            .or_else(|| int(data.get("uin")))
            .unwrap_or(0),
        nickname,
        elements,
    })
}

/// 合并转发接口的 `messages` 字段 → 节点列表。
pub fn parse_forward(value: &Value) -> Result<Vec<ForwardNode>> {
    match value {
        Value::Array(items) => items
            .iter()
            .map(|item| {
                // 允许直接给节点本体，也允许裹一层 {type:"node", data:{…}}
                let data = match item.get("type").and_then(Value::as_str) {
                    Some("node") => item.get("data").cloned().unwrap_or(Value::Null),
                    _ => item.clone(),
                };
                node(&data).ok_or_else(|| Error::Protocol("合并转发节点格式不合法".into()))
            })
            .collect(),
        Value::Null => Ok(Vec::new()),
        _ => Err(Error::Protocol("messages 字段格式不合法".into())),
    }
}

/// 元素列表 → CQ 码字符串。`raw_message` 与字符串形态的上报都用它。
pub fn to_cq(elements: &[Element]) -> String {
    let mut out = String::new();
    for element in elements {
        match element {
            Element::Text { text } => out.push_str(&escape(text)),
            Element::Anonymous { .. } => {}
            // 系统提示当纯文本，CQ 里没有它的段类型
            Element::Tip { text, .. } => out.push_str(&escape(text)),
            other => {
                out.push_str("[CQ:");
                out.push_str(&cq_body(other));
                out.push(']');
            }
        }
    }
    out
}

fn cq_body(element: &Element) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut push = |key: &str, value: &str| {
        if !value.is_empty() {
            parts.push(format!("{key}={}", escape(value)));
        }
    };
    let opt = |value: &Option<String>| value.clone().unwrap_or_default();

    let kind = match element {
        Element::At { uin, .. } => {
            push("qq", &uin.to_string());
            "at"
        }
        Element::MentionAll => {
            push("qq", "all");
            "at"
        }
        Element::Face { id, big } => {
            push("id", id);
            if *big {
                push("big", "1");
            }
            "face"
        }
        Element::Image {
            url,
            file,
            summary,
            sub_type,
            ..
        } => {
            push("file", &opt(file));
            push("url", &opt(url));
            push("sub_type", &sub_type.to_string());
            push("summary", &opt(summary));
            "image"
        }
        Element::Voice {
            url,
            file,
            duration,
            magic,
        } => {
            push("file", &opt(file));
            push("url", &opt(url));
            push("duration", &duration.unwrap_or(0).to_string());
            if *magic {
                push("magic", "1");
            }
            "record"
        }
        Element::Video {
            url, file, summary, ..
        } => {
            push("file", &opt(file));
            push("url", &opt(url));
            push("summary", &opt(summary));
            "video"
        }
        Element::File {
            name, url, size, ..
        } => {
            push("file", name);
            push("url", &opt(url));
            push("file_size", &size.unwrap_or(0).to_string());
            "file"
        }
        Element::Reply { id } => {
            push("id", id);
            "reply"
        }
        Element::Json { data } => {
            push("data", data);
            "json"
        }
        Element::Xml { data } => {
            push("data", data);
            "xml"
        }
        Element::Poke { id } => {
            push("id", id);
            "poke"
        }
        Element::Dice { id } => {
            push("id", id);
            "dice"
        }
        Element::Rps { id } => {
            push("id", id);
            "rps"
        }
        Element::Mface {
            emoji_id,
            emoji_package_id,
            key,
            summary,
        } => {
            push("emoji_id", emoji_id);
            push("emoji_package_id", emoji_package_id);
            push("key", key);
            push("summary", &opt(summary));
            "mface"
        }
        Element::Markdown { content } => {
            push("content", content);
            "markdown"
        }
        Element::Music(music) => {
            push("type", &music.kind);
            push("id", &opt(&music.id));
            push("url", &opt(&music.url));
            push("audio", &opt(&music.audio));
            push("title", &opt(&music.title));
            push("content", &opt(&music.content));
            push("image", &opt(&music.image));
            "music"
        }
        Element::Contact { kind, id } => {
            push("type", kind);
            push("id", id);
            "contact"
        }
        Element::Location {
            lat,
            lon,
            title,
            content,
        } => {
            push("lat", &lat.to_string());
            push("lon", &lon.to_string());
            push("title", title);
            push("content", content);
            "location"
        }
        Element::Share {
            url,
            title,
            content,
            image,
        } => {
            push("url", url);
            push("title", title);
            push("content", content);
            push("image", &opt(image));
            "share"
        }
        Element::Forward { id, .. } => {
            push("id", &opt(id));
            "forward"
        }
        // 上面已经处理过，走到这里说明是新增类型忘了补分支
        Element::Text { .. } | Element::Anonymous { .. } | Element::Tip { .. } => "text",
    };

    format!(
        "{kind}{}",
        if parts.is_empty() {
            String::new()
        } else {
            format!(",{}", parts.join(","))
        }
    )
}

/// CQ 码字符串 → 元素列表。
pub fn parse_cq(input: &str) -> Vec<Element> {
    let mut out = Vec::new();
    let mut rest = input;

    while let Some(start) = rest.find("[CQ:") {
        let Some(offset) = rest[start..].find(']') else {
            // 没有闭合的方括号：剩下的整段当文本，别把后面的内容吞掉，
            // 也别把前半截和后半截拆成两个元素
            out.push(Element::Text {
                text: unescape(rest),
            });
            return out;
        };
        // 前面那截是纯文本
        if start > 0 {
            out.push(Element::Text {
                text: unescape(&rest[..start]),
            });
        }
        let end = start + offset;
        let body = &rest[start + 4..end];
        match cq_element(body) {
            Some(element) => out.push(element),
            // 认不出的 CQ 码原样留成文本，不静默丢弃
            None => out.push(Element::Text {
                text: unescape(&rest[start..=end]),
            }),
        }
        rest = &rest[end + 1..];
    }

    if !rest.is_empty() {
        out.push(Element::Text {
            text: unescape(rest),
        });
    }
    out
}

/// `at,qq=123,name=张三` → 元素。
fn cq_element(body: &str) -> Option<Element> {
    let mut pieces = body.split(',');
    let kind = pieces.next()?.trim();
    let mut data = serde_json::Map::new();
    for piece in pieces {
        let (key, value) = piece.split_once('=')?;
        data.insert(key.trim().to_string(), Value::String(unescape(value)));
    }
    build(kind, &Value::Object(data))
}

/// CQ 码参数值转义：分隔符与转义符本身都要换掉。
fn escape(input: &str) -> String {
    input
        .replace('&', "&amp;")
        .replace('[', "&#91;")
        .replace(']', "&#93;")
        .replace(',', "&#44;")
}

/// 反转义。`&amp;` 必须最后还原，否则 `&amp;#91;` 会被拆成半个转义序列。
fn unescape(input: &str) -> String {
    input
        .replace("&#91;", "[")
        .replace("&#93;", "]")
        .replace("&#44;", ",")
        .replace("&amp;", "&")
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cq_roundtrip() {
        let elements = vec![
            Element::Text {
                text: "你好".into(),
            },
            Element::At {
                uin: 12345,
                name: None,
            },
            Element::Face {
                id: "178".into(),
                big: false,
            },
            Element::Image {
                url: Some("https://a/b.png".into()),
                file: Some("b.png".into()),
                summary: None,
                sub_type: 0,
                width: None,
                height: None,
            },
        ];
        let cq = to_cq(&elements);
        assert_eq!(
            cq,
            "你好[CQ:at,qq=12345][CQ:face,id=178][CQ:image,file=b.png,url=https://a/b.png,sub_type=0]"
        );
        let back = parse_cq(&cq);
        assert_eq!(back.len(), 4);
        assert!(matches!(&back[1], Element::At { uin: 12345, .. }));
    }

    #[test]
    fn cq_escapes_separators() {
        let elements = vec![Element::Text {
            text: "a,b[c]&d".into(),
        }];
        let cq = to_cq(&elements);
        assert_eq!(cq, "a&#44;b&#91;c&#93;&amp;d");
        assert!(matches!(&parse_cq(&cq)[0], Element::Text { text } if text == "a,b[c]&d"));
    }

    #[test]
    fn at_all_is_not_a_number() {
        let elements = parse_cq("[CQ:at,qq=all]");
        assert!(matches!(&elements[0], Element::MentionAll));
    }

    #[test]
    fn unclosed_cq_stays_text() {
        let elements = parse_cq("前[CQ:face,id=1");
        assert_eq!(elements.len(), 1);
        assert!(matches!(&elements[0], Element::Text { text } if text == "前[CQ:face,id=1"));
    }

    #[test]
    fn parse_array_message() {
        let value = json!([
            { "type": "text", "data": { "text": "hi" } },
            { "type": "dice", "data": { "id": "1" } },
            { "type": "contact", "data": { "type": "qq", "id": "1" } }
        ]);
        let elements = parse_message(&value).unwrap();
        assert_eq!(elements.len(), 3);
        assert!(matches!(&elements[1], Element::Dice { .. }));
    }

    #[test]
    fn forward_nodes_parse() {
        let value = json!([
            { "type": "node", "data": { "user_id": 1, "nickname": "a", "content": "x" } },
            { "id": "9" }
        ]);
        let nodes = parse_forward(&value).unwrap();
        assert_eq!(nodes.len(), 2);
        assert_eq!(nodes[0].uin, 1);
        assert_eq!(nodes[1].id.as_deref(), Some("9"));
    }

    #[test]
    fn 全类型消息段数组解析() {
        // 一条消息塞进全部 22 种消息段（at 出现两次：普通 @ 与 @全体）
        let value = json!([
            { "type": "text", "data": { "text": "你好" } },
            { "type": "at", "data": { "qq": "12345", "name": "小明" } },
            { "type": "at", "data": { "qq": "all" } },
            { "type": "face", "data": { "id": "178", "big": "1" } },
            {
                "type": "image",
                "data": { "file": "a.jpg", "url": "http://x/a.jpg", "summary": "[图片]", "sub_type": 1 }
            },
            {
                "type": "record",
                "data": { "file": "a.amr", "url": "http://x/a.amr", "duration": 3, "magic": "1" }
            },
            { "type": "video", "data": { "file": "a.mp4", "url": "http://x/a.mp4", "summary": "[视频]" } },
            { "type": "file", "data": { "file": "a.txt", "url": "http://x/a.txt", "file_size": 100 } },
            { "type": "reply", "data": { "id": "5" } },
            { "type": "json", "data": { "data": "{\"app\":\"x\"}" } },
            { "type": "xml", "data": { "data": "<msg/>" } },
            { "type": "poke", "data": { "id": "1" } },
            { "type": "dice", "data": { "id": "1" } },
            { "type": "rps", "data": { "id": "2" } },
            {
                "type": "mface",
                "data": { "emoji_id": "e1", "emoji_package_id": "p1", "key": "k1", "summary": "[表情]" }
            },
            { "type": "markdown", "data": { "content": "# 标题" } },
            {
                "type": "music",
                "data": {
                    "id": "m1", "url": "http://x/m", "audio": "http://x/m.mp3",
                    "title": "歌", "content": "歌手", "image": "http://x/i.png"
                }
            },
            { "type": "contact", "data": { "type": "qq", "id": "10001" } },
            {
                "type": "location",
                "data": { "lat": 39.9, "lon": 116.4, "title": "北京", "content": "天安门" }
            },
            {
                "type": "share",
                "data": {
                    "url": "http://x/s", "title": "新闻", "content": "摘要", "image": "http://x/s.png"
                }
            },
            { "type": "forward", "data": { "id": "9" } },
            {
                "type": "node",
                "data": {
                    "user_id": 1, "nickname": "a",
                    "content": [ { "type": "text", "data": { "text": "转发内容" } } ]
                }
            },
            { "type": "anonymous", "data": { "ignore": "1" } }
        ]);

        let elements = parse_message(&value).unwrap();
        assert_eq!(elements.len(), 23);

        assert!(matches!(&elements[0], Element::Text { text } if text == "你好"));
        assert!(matches!(
            &elements[1],
            Element::At { uin: 12345, name: Some(name) } if name == "小明"
        ));
        assert!(matches!(&elements[2], Element::MentionAll));
        assert!(matches!(
            &elements[3],
            Element::Face { id, big: true } if id == "178"
        ));
        assert!(matches!(
            &elements[4],
            Element::Image { url: Some(url), file: Some(file), summary: Some(summary), sub_type: 1, .. }
                if url == "http://x/a.jpg" && file == "a.jpg" && summary == "[图片]"
        ));
        assert!(matches!(
            &elements[5],
            Element::Voice { url: Some(url), file: Some(file), duration: Some(3), magic: true }
                if url == "http://x/a.amr" && file == "a.amr"
        ));
        assert!(matches!(
            &elements[6],
            Element::Video { url: Some(url), file: Some(file), summary: Some(summary), .. }
                if url == "http://x/a.mp4" && file == "a.mp4" && summary == "[视频]"
        ));
        assert!(matches!(
            &elements[7],
            Element::File { name, url: Some(url), size: Some(100), .. }
                if name == "a.txt" && url == "http://x/a.txt"
        ));
        assert!(matches!(&elements[8], Element::Reply { id } if id == "5"));
        assert!(matches!(&elements[9], Element::Json { data } if data == "{\"app\":\"x\"}"));
        assert!(matches!(&elements[10], Element::Xml { data } if data == "<msg/>"));
        assert!(matches!(&elements[11], Element::Poke { id } if id == "1"));
        assert!(matches!(&elements[12], Element::Dice { id } if id == "1"));
        assert!(matches!(&elements[13], Element::Rps { id } if id == "2"));
        assert!(matches!(
            &elements[14],
            Element::Mface {
                emoji_id,
                emoji_package_id,
                key,
                summary: Some(summary)
            } if emoji_id == "e1" && emoji_package_id == "p1" && key == "k1" && summary == "[表情]"
        ));
        assert!(matches!(
            &elements[15],
            Element::Markdown { content } if content == "# 标题"
        ));
        assert!(matches!(
            &elements[16],
            Element::Music(music)
                if music.kind == "custom"
                    && music.id.as_deref() == Some("m1")
                    && music.url.as_deref() == Some("http://x/m")
                    && music.audio.as_deref() == Some("http://x/m.mp3")
                    && music.title.as_deref() == Some("歌")
                    && music.content.as_deref() == Some("歌手")
                    && music.image.as_deref() == Some("http://x/i.png")
        ));
        assert!(matches!(
            &elements[17],
            Element::Contact { kind, id } if kind == "qq" && id == "10001"
        ));
        assert!(matches!(
            &elements[18],
            Element::Location { lat, lon, title, content }
                if (*lat - 39.9).abs() < 1e-9
                    && (*lon - 116.4).abs() < 1e-9
                    && title == "北京"
                    && content == "天安门"
        ));
        assert!(matches!(
            &elements[19],
            Element::Share { url, title, content, image: Some(image) }
                if url == "http://x/s" && title == "新闻" && content == "摘要" && image == "http://x/s.png"
        ));
        // forward 段：引用已有合并转发
        assert!(matches!(
            &elements[20],
            Element::Forward { id: Some(id), nodes } if id == "9" && nodes.is_empty()
        ));
        // node 段：自定义合并转发
        match &elements[21] {
            Element::Forward { id, nodes } => {
                assert!(id.is_none());
                assert_eq!(nodes.len(), 1);
                assert_eq!(nodes[0].uin, 1);
                assert_eq!(nodes[0].nickname, "a");
                assert!(matches!(
                    &nodes[0].elements[0],
                    Element::Text { text } if text == "转发内容"
                ));
            }
            other => panic!("node 段应为合并转发: {other:?}"),
        }
        assert!(matches!(&elements[22], Element::Anonymous { ignore: true }));
    }

    #[test]
    fn cq码覆盖主要类型() {
        let elements = parse_cq(
            "[CQ:at,qq=all][CQ:face,id=1][CQ:image,file=a.jpg,url=http://x/a.jpg]\
             [CQ:reply,id=5][CQ:record,file=a.amr]前&#91;后",
        );
        assert_eq!(elements.len(), 6);
        assert!(matches!(&elements[0], Element::MentionAll));
        assert!(matches!(
            &elements[1],
            Element::Face { id, big: false } if id == "1"
        ));
        assert!(matches!(
            &elements[2],
            Element::Image { url: Some(url), file: Some(file), .. }
                if url == "http://x/a.jpg" && file == "a.jpg"
        ));
        assert!(matches!(&elements[3], Element::Reply { id } if id == "5"));
        assert!(matches!(
            &elements[4],
            Element::Voice { file: Some(file), duration: None, magic: false, .. } if file == "a.amr"
        ));
        // 纯文本里的转义要还原
        assert!(matches!(&elements[5], Element::Text { text } if text == "前[后"));
    }

    #[test]
    fn 未知消息段返回不支持() {
        let value = json!([{ "type": "unknown", "data": {} }]);
        let error = parse_message(&value).unwrap_err();
        assert!(matches!(error, Error::Unsupported(_)));
    }

    #[test]
    fn node段内容解析成元素() {
        // content 既可以是消息段数组，也可以是 CQ 字符串
        let value = json!([
            {
                "type": "node",
                "data": {
                    "user_id": 1, "nickname": "a",
                    "content": [
                        { "type": "text", "data": { "text": "甲" } },
                        { "type": "face", "data": { "id": "2" } }
                    ]
                }
            },
            {
                "type": "node",
                "data": { "user_id": 2, "nickname": "b", "content": "[CQ:at,qq=all]乙" }
            }
        ]);

        let elements = parse_message(&value).unwrap();
        assert_eq!(elements.len(), 1);
        match &elements[0] {
            Element::Forward { id, nodes } => {
                assert!(id.is_none());
                assert_eq!(nodes.len(), 2);
                assert_eq!(nodes[0].elements.len(), 2);
                assert!(matches!(
                    &nodes[0].elements[0],
                    Element::Text { text } if text == "甲"
                ));
                assert!(matches!(
                    &nodes[0].elements[1],
                    Element::Face { id, .. } if id == "2"
                ));
                assert_eq!(nodes[1].elements.len(), 2);
                assert!(matches!(&nodes[1].elements[0], Element::MentionAll));
                assert!(matches!(
                    &nodes[1].elements[1],
                    Element::Text { text } if text == "乙"
                ));
            }
            other => panic!("应为合并转发: {other:?}"),
        }
    }

    #[test]
    fn node_segments_merge_into_one_forward() {
        // 一条消息里排好几个 node 段，等于一条合并转发
        let value = json!([
            { "type": "text", "data": { "text": "看" } },
            { "type": "node", "data": { "user_id": 1, "nickname": "a", "content": "x" } },
            { "type": "node", "data": { "user_id": 2, "nickname": "b", "content": "y" } }
        ]);
        let elements = parse_message(&value).unwrap();
        assert_eq!(elements.len(), 2);
        match &elements[1] {
            Element::Forward { id, nodes } => {
                assert!(id.is_none());
                assert_eq!(nodes.len(), 2);
                assert_eq!(nodes[1].uin, 2);
            }
            other => panic!("应为合并转发: {other:?}"),
        }
    }

    #[test]
    fn 自己发起的戳一戳不上报() {
        let mine = Notice::Poke {
            contact: nekyra_core::ContactId::private(2794902431),
            user: 3774177076,
            target: 2794902431,
            text: None,
            time: 1_797_264_187,
        };
        // 本账号发起的戳一戳不上报：下游会当成「别人戳我」再响应，自己触发自己
        assert!(event(&Event::Notice(mine.clone()), 3774177076, false).is_none());
        // 配置要求上报自己时照常放行
        assert!(event(&Event::Notice(mine), 3774177076, true).is_some());
        // 别人戳我照常上报
        let theirs = Notice::Poke {
            contact: nekyra_core::ContactId::private(3774177076),
            user: 2794902431,
            target: 3774177076,
            text: None,
            time: 1_797_264_187,
        };
        let body = event(&Event::Notice(theirs), 3774177076, false).expect("别人戳我要上报");
        assert_eq!(body["sub_type"], "poke");
        assert_eq!(body["user_id"], 2794902431_i64);
        assert_eq!(body["target_id"], 3774177076_i64);
    }
}
