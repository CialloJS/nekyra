use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, OnceLock};

use nekyra_core::{
    ContactId, Element, Event, FileBrief, ForwardNode, Message, Notice, Request, Scene, Sender,
    flag, int, text, text_or_none,
};
use serde_json::Value;

use crate::{names, sysmsg};

/// 桥推上来的载荷形如 `{kind:"event", name:"onRecvMsg", data:[记录…]}`。
///
/// 按回调名分派：消息类收敛成统一消息或通知，请求类收敛成请求，认不出的
/// 回调只记一笔——内核字段随版本变化，不该拖垮整条通道。
pub fn events(payload: &Value) -> Vec<Event> {
    let kind = payload
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if kind != "event" {
        // 不是事件帧（回执、握手、解析结果）就跳过；debug 下记一笔免得
        // 排查时看不出「帧到了但形状不对」
        tracing::debug!(kind, raw = %payload, "不是事件帧");
        return Vec::new();
    }
    let name = payload
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let data = payload.get("data").cloned().unwrap_or(Value::Null);

    match name {
        "onRecvMsg" | "onRecvActiveMsg" => messages(&data),
        "onGroupNotifiesUpdated" | "onGroupSingleScreenNotifies" => group_requests(&data),
        "onBuddyReqChange" => friend_requests(&data),
        "onBuddyAdded" => buddy_added(&data),
        "onRecvOfflineFileMsg" => offline_files(&data),
        // 系统消息是 protobuf 字节：按 QQ 的 `PushMsgBody` 结构解成一行
        "onRecvSysMsg" => {
            let bytes = bytes_of(&data);
            // 戳一戳先认：`describe` 按消息 id 去重，同一条推第二遍时它返回
            // `None`，别把戳一戳一起连坐了
            let poke = sysmsg::poke(&bytes).and_then(|poke| poke_notice(&poke));
            if let Some(line) = sysmsg::describe(&bytes) {
                tracing::debug!("系统消息 {line}");
            }
            poke.map(|notice| vec![Event::Notice(notice)])
                .unwrap_or_default()
        }
        other => {
            tracing::debug!(name = other, raw = %data, "未接的回调");
            Vec::new()
        }
    }
}

/// 把「一条或一批」统一成列表：内核常常成批推上来。
fn items(data: &Value) -> Vec<&Value> {
    match data {
        Value::Array(list) => list.iter().collect(),
        Value::Null => Vec::new(),
        single => vec![single],
    }
}

/// 消息回调 → 消息与通知。
///
/// 带灰条的那条不是用户说的话，而是系统提示：能翻译成结构化通知的走通知，
/// 翻不出来的（入群欢迎、群公告之类）也当成一条 `Tip` 消息留着——客户端里
/// 它本来就占一行，丢掉时间线就比客户端短。
fn messages(data: &Value) -> Vec<Event> {
    let mut out = Vec::new();
    for item in items(data) {
        // 每条普通消息都带着发送者的 uid 与号码，先记进换算表：
        // 后面同一个人戳一戳、撤回时只给 uid，就换得出号码了
        learn(item);
        if let Some(notice) = gray_tip(item) {
            out.push(Event::Notice(notice));
            continue;
        }
        if has_gray_tip(item) {
            // 戳一戳灰条不落成提示：同一次戳一戳会同时走系统消息与灰条，
            // 先到的已经上报成通知，后到的这条在 `poke_from_tip` 里被去重
            // 拦下，再留一条 `Tip` 就成了重复的两行
            if poke_shaped(tip_of(item).expect("has_gray_tip 已确认灰条非空")) {
                continue;
            }
            // 翻不成通知的灰条：留成一条居中的系统提示
            if let Some(message) = message(item) {
                out.push(Event::Message(message));
            }
            continue;
        }
        match message(item) {
            // 元素全没认出来就别报了：一条没有任何内容的空消息只会误导下游
            Some(message) if message.elements.is_empty() => {
                tracing::debug!(raw = %item, "消息没有可报的元素");
            }
            Some(message) => out.push(Event::Message(message)),
            None => tracing::debug!(raw = %item, "无法识别的消息记录"),
        }
    }
    out
}

/// 一批内核消息记录 → 统一消息，按原顺序。
///
/// 历史与实时走同一套解析。灰条以前在这里被整条丢掉，结果网页的时间线比
/// 客户端少一截（撤回、入群这些客户端都有）；现在它们会解析成 `Element::Tip`，
/// 照样占一条。真正不要的只有元素全空、什么都渲染不出来的记录。
pub fn plain_messages(list: &[Value]) -> Vec<Message> {
    list.iter()
        .filter_map(|item| {
            // 历史里的普通消息也顺手攒换算表：同批的戳一戳灰条只带 uid，
            // 靠它才换得出号码、拼出「谁戳了谁」
            learn(item);
            message(item)
        })
        .filter(|message| !message.elements.is_empty())
        .collect()
}

/// 记录里的灰条元素。
///
/// 桥把客户端「没有这个属性」也序列化成 `null`，所以普通消息的每个元素都带
/// 一个 `grayTipElement: null`。只有非空对象才算灰条，否则普通消息会被误判。
fn tip_of(raw: &Value) -> Option<&Value> {
    raw.get("elements")
        .and_then(Value::as_array)?
        .iter()
        .find_map(|item| item.get("grayTipElement").filter(|tip| tip.is_object()))
}

/// 这条记录里是否有灰条元素。
fn has_gray_tip(raw: &Value) -> bool {
    tip_of(raw).is_some()
}

/// 内核消息记录 → 统一消息。
///
/// 内核把数字一律写成字符串（`msgId` / `msgTime` / `peerUin` …），
/// 有些版本又给回数字，所以取值统一走 `int()` / `text()` 兜一遍。
/// 记录形状与字段含义都在这里收口，桥那边只负责原样转发。
pub fn message(raw: &Value) -> Option<Message> {
    let id = text(raw.get("msgId"));
    if id.is_empty() {
        return None;
    }

    let scene = scene_of(raw);
    let peer = peer_uin(raw);

    // 群名片优先当昵称：群里显示的就是它
    let member = text_or_none(raw.get("sendMemberName"));
    let nick = member
        .clone()
        .or_else(|| text_or_none(raw.get("sendNickName")))
        .unwrap_or_default();

    Some(Message {
        id,
        // 会话内序号：OneBot 的 `message_seq` 直接用它，翻页游标也靠它换算成 msgId
        seq: int(raw.get("msgSeq")).unwrap_or(0),
        contact: ContactId { scene, peer },
        sender: Sender {
            uin: int(raw.get("senderUin")).unwrap_or(0),
            nickname: nick,
            card: member,
        },
        // 灰条不是谁说的话，整条记录就一句系统提示；这样历史里它也是一条，
        // 时间线的条数才和客户端对得上
        elements: match tip_of(raw) {
            Some(tip) => vec![Element::Tip {
                text: tip_text(raw, tip),
                brief: tip_brief(tip),
            }],
            None => elements(raw.get("elements")),
        },
        timestamp: epoch(raw).unwrap_or(0),
    })
}

/// 灰条里那句给人看的话。
///
/// 客户端把文案放在好几个地方，按可靠程度依次试：撤回类带现成措辞、
/// 模板灰条写在 XML 的 `txt="…"` 属性里、新版模板塞在 `jsonStr` 的 JSON 里。
/// 戳一戳（拍一拍）这类灰条把双方写成 uid，历史里也按记录换成号码拼出
/// 「谁 动作 谁 后缀」——前端再把号码换成昵称，不然只剩一句「戳了戳」。
/// 全都取不到就给一句「系统提示」——这条记录总得留在时间线上，不能整条丢。
fn tip_text(raw: &Value, tip: &Value) -> String {
    if poke_shaped(tip) {
        if let Some(found) = poke_tip_text(raw, tip) {
            return found;
        }
    }
    match tip_wording(tip) {
        Some(found) => found,
        None => {
            // 取不到文案的灰条把原文记一笔，好照着补解析
            tracing::debug!(raw = %tip, "灰条取不到文案");
            "系统提示".to_string()
        }
    }
}

/// 灰条在会话列表预览里用的短句：只留措辞、不带号码占位。
///
/// `text` 里的号码要前端才换得出昵称，列表预览没有这层上下文，所以戳一戳
/// 这类灰条另给一份不带号码的，免得预览变成一串号码。
fn tip_brief(tip: &Value) -> Option<String> {
    if !poke_shaped(tip) {
        return None;
    }
    let brief = tip_wording(tip)?;
    // 号码占位的原文本来就不用 brief；措辞里带号码时也留不了
    (!brief.chars().any(|c| c.is_ascii_digit())).then_some(brief)
}

/// 戳一戳灰条在历史里的文案（号码占位）。
///
/// 历史不走通知，灰条直接落成一条 `Tip`，文案得和实时那条同形：
///   - 模板灰条：`poke_text` 按 `items` 顺序拼出「号码 动作 号码 后缀」；
///   - AIO 操作灰条：只有一句动作词（「拍了拍」），把发起者号码补在前头。
/// 换不出号码就返回 `None`，交给 `tip_wording` 兜。
///
/// 这里不碰 `poke_fresh`：回看历史不是一次新的戳，不能占掉去重的名额。
fn poke_tip_text(raw: &Value, tip: &Value) -> Option<String> {
    if let Some(found) = poke_text(raw, tip) {
        return Some(found);
    }
    // 模板灰条缺了号码只剩碎片（「戳了戳的肩膀…」），不如不用
    if poke_uids(tip).is_some() {
        return None;
    }
    // AIO 操作灰条：发起者是这条灰条的发送者，被戳的是 `peerUid`
    let sender = uin_of(raw.get("senderUin"))
        .or_else(|| who(raw, raw.get("senderUid")))
        .or_else(|| who(raw, raw.get("fromUid")))
        .filter(|uin| *uin != 0);
    let target = tip
        .get("aioOpGrayTipElement")
        .filter(|aio| aio.is_object())
        .and_then(|aio| who(raw, aio.get("peerUid")).or_else(|| uin_of(aio.get("peerUin"))))
        .filter(|uin| *uin != 0);
    match (sender, tip_wording(tip)) {
        // 现成措辞没带号码（「拍了拍」）：把发起者补在前头
        (Some(user), Some(word)) if !word.chars().any(|c| c.is_ascii_digit()) => {
            Some(format!("{user} {word}"))
        }
        (_, Some(word)) => Some(word),
        // 连动作词都没有：按「发起者 戳了戳 被戳者」拼一句，总比「系统提示」强
        (Some(user), None) => Some(match target {
            Some(target) if target == user => format!("{user} 戳了戳自己"),
            Some(target) => format!("{user} 戳了戳 {target}"),
            None => format!("{user} 戳了戳"),
        }),
        (None, None) => None,
    }
}

/// 灰条里现成的那句原文；取不到就是 `None`，不编。
///
/// 与 `tip_text` 的区别是这里不做「系统提示」兜底：戳一戳这类事件拿它当
/// 客户端原文用，兜一句假话出去还不如没有。
fn tip_wording(tip: &Value) -> Option<String> {
    for path in ["/revokeElement/wording", "/aioOpGrayTipElement/wording"] {
        if let Some(found) = tip.pointer(path).and_then(Value::as_str) {
            let found = found.trim();
            if !found.is_empty() {
                return Some(found.to_string());
            }
        }
    }
    // 模板灰条：`<gtip><nor txt="xxx撤回了一条消息"/></gtip>`
    let xml = tip
        .pointer("/xmlElement/content")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if let Some(found) = attr_of(xml, "txt") {
        return Some(found);
    }
    // 新版模板：`jsonGrayTipElement.jsonStr` 里是 JSON，文案在 text/items 里
    let json = tip
        .pointer("/jsonGrayTipElement/jsonStr")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if let Ok(parsed) = serde_json::from_str::<Value>(json) {
        for key in ["text", "content", "tips"] {
            if let Some(found) = parsed.get(key).and_then(Value::as_str) {
                let found = found.trim();
                if !found.is_empty() {
                    return Some(found.to_string());
                }
            }
        }
        if let Some(items) = parsed.get("items").and_then(Value::as_array) {
            let joined: String = items
                .iter()
                .filter_map(|item| {
                    item.get("txt")
                        .or_else(|| item.get("text"))
                        .and_then(Value::as_str)
                })
                .collect::<Vec<_>>()
                .concat();
            if !joined.trim().is_empty() {
                return Some(joined);
            }
        }
    }
    None
}

/// 从一段 XML 里取某个属性的值：灰条的文案都写成 `txt="…"`。
fn attr_of(xml: &str, name: &str) -> Option<String> {
    let needle = format!("{name}=\"");
    let start = xml.find(&needle)? + needle.len();
    let rest = &xml[start..];
    let end = rest.find('"')?;
    let value = rest[..end].trim();
    (!value.is_empty()).then(|| value.to_string())
}

/// 灰条（系统提示）→ 通知事件。
///
/// 一条消息里可能有多个灰条，只认第一个翻译得出来的；`subElementType`
/// 决定大类，群成员变动再看 `groupElement.type`。
fn gray_tip(raw: &Value) -> Option<Notice> {
    let tip = tip_of(raw)?;
    let kind = int(tip.get("subElementType")).unwrap_or(0);
    let time = seconds(raw);
    // 灰条记录的 `senderUin` 常是 "0"，真正的号码得按 uid 换；
    // `uin_of` 会把 0 当「没有」，所以这里不会停在 0 上
    let sender = uin_of(raw.get("senderUin"))
        .or_else(|| who(raw, raw.get("senderUid")))
        .or_else(|| who(raw, raw.get("fromUid")))
        .unwrap_or(0);

    match kind {
        // 撤回：群聊与私聊分开报，私聊没有群号可带
        1 => {
            let operator = uin_of(tip.pointer("/revokeElement/operatorUid")).unwrap_or(sender);
            // 下游拿这个 id 对撤回，跟消息事件里的 id 用同一个字段
            let message_id = match text_or_none(raw.get("msgId")) {
                Some(id) => id,
                None => text(raw.get("msgSeq")),
            };
            Some(match scene_of(raw) {
                Scene::Group => Notice::GroupRecall {
                    contact: contact_of(raw),
                    operator,
                    user: operator,
                    message_id,
                    time,
                },
                Scene::Private => Notice::FriendRecall {
                    user: operator,
                    message_id,
                    time,
                },
            })
        }
        // 群成员变动
        4 => {
            let group = tip.get("groupElement")?;
            group_tip(group, contact_of(raw), time)
        }
        // 戳一戳：AIO 操作灰条与 `subElementType` 17 的模板灰条都走这里
        _ => poke_from_tip(raw, tip, sender).or_else(|| {
            tracing::debug!(sub = kind, raw = %tip, "未翻译的灰条");
            None
        }),
    }
}

/// 灰条里的戳一戳。
///
/// 两种灰条都认，都只看结构化字段：
///   - AIO 操作灰条（`aioOpGrayTipElement`）：`peerUid` 就是被戳的人，
///     发起者是这条灰条的发送者；
///   - 模板灰条（`subElementType` 17 / `busiId` 1061）：双方在
///     `jsonGrayTipElement.jsonStr` 的 `items` 里，`type: "qq"` 的项按顺序
///     给出 uid——第一个发起、第二个被戳。
/// 灰条里的文案（「戳了戳」「拍了拍」）与图片都不参与判断。
fn poke_from_tip(raw: &Value, tip: &Value, sender: i64) -> Option<Notice> {
    let contact = contact_of(raw);
    let aio = tip.get("aioOpGrayTipElement").filter(|aio| aio.is_object());
    let uids = poke_uids(tip);

    // 私聊的双方就是「记录的对端」和「自己」：模板里两个 uid 的顺序就是
    // 「发起、被戳」，都换得出号码就直接用；换不出再退回「对端 + 自己」
    if contact.scene == Scene::Private {
        if let Some(uids) = uids.as_ref() {
            let peer_uid = text(raw.get("peerUid"));
            let me = names::self_uin().unwrap_or(sender);
            let resolved: Vec<i64> = uids
                .iter()
                .map(|uid| uid_uin(raw, uid).unwrap_or(0))
                .collect();
            let (user, target) = if resolved.len() >= 2 && resolved[0] != 0 && resolved[1] != 0 {
                (resolved[0], resolved[1])
            } else {
                // 灰条记录里 `peerUin` 常是 "0"，对端得从 `peerUid` 换算
                let peer = if contact.peer > 0 {
                    contact.peer
                } else {
                    names::uin(&peer_uid).unwrap_or(0)
                };
                if uids.first().is_some_and(|uid| *uid == peer_uid) {
                    (peer, me)
                } else {
                    (me, peer)
                }
            };
            // 会话对端：记录里换不出来就取双方里不是自己的那个；自己戳自己
            // 时没有「另一个」，对端就是自己
            let peer = if contact.peer > 0 {
                contact.peer
            } else {
                [user, target]
                    .into_iter()
                    .find(|uin| *uin != 0 && *uin != me)
                    .or_else(|| names::uin(&peer_uid))
                    .unwrap_or(me)
            };
            if user != 0 && target != 0 && peer != 0 && poke_fresh(user, target) {
                return Some(Notice::Poke {
                    contact: ContactId::private(peer),
                    user,
                    target,
                    text: poke_text(raw, tip).or_else(|| tip_wording(tip)),
                    time: seconds(raw),
                });
            }
        }
    }

    // 发起者：模板里第一个 uid 换得出号码就用它，换不出就退回灰条的发送者
    let user = uids
        .as_ref()
        .and_then(|uids| uids.first())
        .and_then(|uid| uid_uin(raw, uid))
        .unwrap_or(sender);
    let target = aio
        .and_then(|aio| who(raw, aio.get("peerUid")).or_else(|| uin_of(aio.get("peerUin"))))
        .or_else(|| {
            uids.as_ref()
                .and_then(|uids| uids.get(1))
                .and_then(|uid| uid_uin(raw, uid))
        });
    let Some(target) = target.filter(|target| *target != 0) else {
        tracing::debug!(uids = ?uids, "戳一戳灰条里的 uid 换不出号码");
        return None;
    };
    // 群里 `peerUid` 有时就是群号本身，那不是被戳的人
    if contact.scene == Scene::Group && target == contact.peer {
        return None;
    }
    // 同一次戳一戳可能既走系统消息又走灰条，短时间内的重复只报一次
    if !poke_fresh(user, target) {
        return None;
    }
    Some(Notice::Poke {
        contact,
        user,
        target,
        text: poke_text(raw, tip).or_else(|| tip_wording(tip)),
        time: seconds(raw),
    })
}

/// 戳一戳灰条的原文文案（号码占位）。
///
/// 模板 `items` 里的 `qq` 项就是双方，换成号码，其余（动作词、后缀）按原文
/// 顺序拼成「号码 动作 号码 后缀」——和系统消息模板拼出来的那句同形，前端
/// 再拿号码换成昵称，拼出来和客户端灰条一致。换不出号码、或压根不是模板
/// 灰条（AIO 操作灰条）、或者连动作词都没有（只剩两个号码没法读）就返回
/// `None`，由调用方用 `tip_wording` 兜。
fn poke_text(raw: &Value, tip: &Value) -> Option<String> {
    let gray = tip
        .get("jsonGrayTipElement")
        .filter(|gray| gray.is_object())?;
    let json: Value = serde_json::from_str(&text(gray.get("jsonStr"))).ok()?;
    let items = json.get("items")?.as_array()?;
    let mut parts: Vec<String> = Vec::new();
    let mut filled = 0;
    let mut words = 0;
    for item in items {
        match text(item.get("type")).as_str() {
            // 双方：uid 换不出号码就整段放弃，别拼半截号码进去
            "qq" => {
                let uin = uid_uin(raw, &text(item.get("uid"))).unwrap_or(0);
                if uin == 0 {
                    return None;
                }
                parts.push(uin.to_string());
                filled += 1;
            }
            "nor" | "text" | "" => {
                let word = text(item.get("txt").or_else(|| item.get("text")));
                if !word.trim().is_empty() {
                    parts.push(word);
                    words += 1;
                }
            }
            // img 这类点缀元素没有文案，跳过
            _ => {}
        }
    }
    (filled >= 2 && words > 0).then(|| parts.join(" "))
}

/// 戳一戳灰条里的双方 uid（发起, 被戳）。
///
/// 只认结构：`subElementType` 17 是戳一戳灰条，`jsonGrayTipElement.busiId`
/// 1061 是戳一戳模板；`jsonStr` 是一段 JSON，`items` 里 `type: "qq"` 的项
/// 带 `uid`。不是戳一戳的灰条一律返回 `None`，不去读里面的文案。
fn poke_uids(tip: &Value) -> Option<Vec<String>> {
    let gray = tip
        .get("jsonGrayTipElement")
        .filter(|gray| gray.is_object())?;
    if int(tip.get("subElementType")) != Some(17) && text(gray.get("busiId")) != "1061" {
        return None;
    }
    let json: Value = serde_json::from_str(&text(gray.get("jsonStr"))).ok()?;
    let uids: Vec<String> = json
        .get("items")?
        .as_array()?
        .iter()
        .filter(|item| text(item.get("type")) == "qq")
        .filter_map(|item| text_or_none(item.get("uid")))
        .collect();
    // 少于两个 qq 元素就不是一次戳一戳
    (uids.len() >= 2).then_some(uids)
}

/// 这条灰条是不是戳一戳的形状。
///
/// 模板灰条（`subElementType` 17 / `busiId` 1061）与 AIO 操作灰条都在
/// `poke_from_tip` 的认领范围内。去重拦下时它返回 `None`，但灰条本身仍是
/// 戳一戳——得靠这个形状判断拦住，免得它再落成一条重复的 `Tip` 消息。
fn poke_shaped(tip: &Value) -> bool {
    poke_uids(tip).is_some() || tip.get("aioOpGrayTipElement").is_some_and(Value::is_object)
}

/// 系统消息里的戳一戳 → 通知。
///
/// 私聊戳要定出「对端是谁」：自己戳别人时对端是 `to`，别人戳自己时是
/// `from`。自己是谁优先用系统消息头里的接收号码（协议字段，最可靠），
/// 其次才问当前登录账号。
fn poke_notice(poke: &sysmsg::Poke) -> Option<Notice> {
    let contact = match poke.group {
        Some(group) => ContactId::group(group as i64),
        None => {
            let me = poke.me.map(|uin| uin as i64).or_else(names::self_uin);
            let peer = match me {
                Some(me) if poke.from as i64 == me => poke.to,
                Some(_) => poke.from,
                None => poke.to,
            };
            ContactId::private(peer as i64)
        }
    };
    let (user, target) = (poke.from as i64, poke.to as i64);
    // 同一次戳一戳可能既走系统消息又走灰条，短时间内的重复只报一次
    if !poke_fresh(user, target) {
        return None;
    }
    Some(Notice::Poke {
        contact,
        user,
        target,
        text: poke.text.clone(),
        time: poke.time,
    })
}

/// 这一对（发起, 被戳）是不是刚报过。
///
/// 一次戳一戳可能同时出现在系统消息和灰条里，两条路都认就会重复上报。
/// 两秒内的同一对只放一次：客户端连点也常常只算一次戳。
fn poke_fresh(user: i64, target: i64) -> bool {
    static SEEN: OnceLock<Mutex<HashMap<(i64, i64), i64>>> = OnceLock::new();
    let seen = SEEN.get_or_init(|| Mutex::new(HashMap::new()));
    let mut seen = seen.lock().unwrap();
    if seen.len() > 1024 {
        seen.clear();
    }
    let now = now();
    match seen.get(&(user, target)) {
        Some(last) if now - *last < 2 => false,
        _ => {
            seen.insert((user, target), now);
            true
        }
    }
}

/// 群成员变动：进群、退群、管理员变动、禁言。
fn group_tip(element: &Value, contact: ContactId, time: i64) -> Option<Notice> {
    let kind = int(element.get("type"))?;
    let member = uin_of(element.get("memberUid")).unwrap_or(0);
    let admin = uin_of(element.get("adminUid")).unwrap_or(0);

    Some(match kind {
        1 => Notice::GroupIncrease {
            contact,
            operator: admin,
            user: member,
            approve: admin == member,
            time,
        },
        3 => Notice::GroupDecrease {
            contact,
            operator: admin,
            user: member,
            time,
        },
        // 设管理员与撤管理员是同一族的两个方向
        6 | 7 => Notice::GroupAdmin {
            contact,
            user: if member == 0 { admin } else { member },
            set: kind == 6,
            time,
        },
        8 => {
            let shut_up = element.get("shutUp").cloned().unwrap_or(Value::Null);
            let operator = uin_of(shut_up.pointer("/admin/uid")).unwrap_or(admin);
            let user = uin_of(shut_up.pointer("/member/uid")).unwrap_or(member);
            let duration = int(shut_up.get("duration")).unwrap_or(0).max(0) as u32;
            Notice::GroupBan {
                contact,
                operator,
                user,
                duration,
                time,
            }
        }
        other => {
            tracing::debug!(kind = other, raw = %element, "未翻译的群灰条");
            return None;
        }
    })
}

/// 群系统通知 → 入群请求。
///
/// 桥把多参回调包成数组，参数个数随版本变：`(doubt, notifies)` 或
/// `(doubt, seq, notifies)`。第一段是「这批通知不可信」的标记，为真就整批丢掉。
fn group_requests(data: &Value) -> Vec<Event> {
    let (doubt, list) = match data {
        Value::Array(args) if args.first().is_some_and(Value::is_boolean) => {
            let list = args
                .iter()
                .rev()
                .find(|arg| arg.is_array())
                .cloned()
                .unwrap_or(Value::Null);
            (flag(args.first()), list)
        }
        single => (false, single.clone()),
    };
    if doubt {
        return Vec::new();
    }

    let mut out = Vec::new();
    for notify in items(&list) {
        match group_request(notify) {
            Some(request) => out.push(Event::Request(request)),
            // 其余是「已同意 / 已拒绝」这类回执，留一行摘要，别整段原文
            None => tracing::debug!(
                kind = int(notify.get("type")).unwrap_or(0),
                status = int(notify.get("status")).unwrap_or(0),
                group = int(notify.pointer("/group/groupCode")).unwrap_or(0),
                user = %text(notify.pointer("/user1/nickName")),
                "群通知未成请求"
            ),
        }
    }
    out
}

/// 这个 flag 是不是第一次见。
///
/// 待处理的申请客户端会重复推好几遍（一次登录推四遍），不挡一下下游会
/// 收到同一个单子好几次。只用来挡重复投递，表满了整体清空即可。
fn first_time(flag: &str) -> bool {
    static SEEN: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    let seen = SEEN.get_or_init(|| Mutex::new(HashSet::new()));
    let mut seen = seen.lock().unwrap();
    if seen.len() > 4096 {
        seen.clear();
    }
    seen.insert(flag.to_string())
}

/// 单条群通知 → 入群请求。
///
/// 只认「待处理」的邀请与申请：已同意、已拒绝这些回执不是请求，发了下游
/// 只会去应答一个早就处理完的单子。
fn group_request(notify: &Value) -> Option<Request> {
    // status: 1 = 未处理
    if int(notify.get("status")) != Some(1) {
        return None;
    }
    let invite = match int(notify.get("type")) {
        Some(1) | Some(5) => true,
        Some(7) => false,
        _ => return None,
    };
    let group = int(notify.pointer("/group/groupCode")).unwrap_or(0);
    if group == 0 {
        return None;
    }
    let flag = text(notify.get("seq"));
    if !flag.is_empty() && !first_time(&format!("group:{flag}")) {
        return None;
    }
    Some(Request::Group {
        contact: ContactId::group(group),
        user: uin_of(notify.pointer("/user1/uid")).unwrap_or(0),
        invite,
        comment: text_or_none(notify.get("postscript")).unwrap_or_default(),
        flag,
        time: now(),
    })
}

/// 好友申请回调 → 请求。形状两说：裸数组，或 `{buddyReqs: [...]}`。
fn friend_requests(data: &Value) -> Vec<Event> {
    let list = data
        .get("buddyReqs")
        .cloned()
        .unwrap_or_else(|| data.clone());
    let mut out = Vec::new();
    for req in items(&list) {
        // 已经处理过的记录是变更回执，不是待应答的申请
        if flag(req.get("isDecide")) || flag(req.get("isAgreed")) {
            continue;
        }
        // `reqTime` 当 flag，`friendUid` 是对方的 uid：两样都在才当申请，
        // 别的变更（备注、拉黑、删好友）也从这条回调过
        let (Some(mark), Some(uid)) = (
            text_or_none(req.get("reqTime")),
            text_or_none(req.get("friendUid")),
        ) else {
            tracing::debug!(raw = %req, "未翻译的好友申请");
            continue;
        };
        // 重复投递先挡掉：一次登录同一条申请会推好几遍
        if !first_time(&format!("friend:{mark}")) {
            continue;
        }
        // 陌生人的 uid 换不出号码（客户端也查不到这个人），按未知报 0：
        // 下游应答靠的是 flag，号码只是附带信息
        let user = uin_of(Some(&Value::String(uid.clone()))).unwrap_or_else(|| {
            tracing::debug!(uid = %uid, "好友申请取不到号码");
            0
        });
        out.push(Event::Request(Request::Friend {
            user,
            comment: text_or_none(req.get("words"))
                .or_else(|| text_or_none(req.get("extWords")))
                .unwrap_or_default(),
            flag: mark,
            time: now(),
        }));
    }
    out
}

/// 新好友 → 通知。
///
/// 有的版本直接从这条回调推一条新好友记录，字段位置不一，号码可能在顶层
/// 也可能藏在 `coreInfo` 里；取不出来就只留一笔原文。
fn buddy_added(data: &Value) -> Vec<Event> {
    let mut out = Vec::new();
    for item in items(data) {
        let user = uin_of(item.get("uin"))
            .or_else(|| uin_of(item.pointer("/coreInfo/uin")))
            .or_else(|| uin_of(item.get("uid")));
        match user {
            Some(user) => out.push(Event::Notice(Notice::FriendAdd { user, time: now() })),
            None => tracing::debug!(raw = %item, "未翻译的好友新增"),
        }
    }
    out
}

/// 离线文件 → 通知。形状两说：消息型（`elements` 里有 `fileElement`）
/// 或专用实体（顶层 / `fileInfo` 里带文件名）。
fn offline_files(data: &Value) -> Vec<Event> {
    let mut out = Vec::new();
    for item in items(data) {
        match offline_file(item) {
            Some(notice) => out.push(Event::Notice(notice)),
            None => tracing::debug!(raw = %item, "未识别的离线文件"),
        }
    }
    out
}

fn offline_file(item: &Value) -> Option<Notice> {
    let file = item
        .get("elements")
        .and_then(Value::as_array)
        .and_then(|list| list.iter().find_map(|element| element.get("fileElement")))
        .or_else(|| item.get("fileInfo"))
        .unwrap_or(item);
    let name = text_or_none(file.get("fileName"))?;

    Some(Notice::OfflineFile {
        user: int(item.get("senderUin")).unwrap_or(0),
        file: FileBrief {
            id: text_or_none(file.get("fileUuid")).unwrap_or_else(|| name.clone()),
            name,
            size: int(file.get("fileSize")).unwrap_or(0).max(0) as u64,
            url: text_or_none(file.get("fileUrl")).or_else(|| text_or_none(file.get("url"))),
        },
        time: now(),
    })
}

/// 内核元素数组 → 统一元素。认不出的形态直接跳过，不塞占位元素。
pub fn elements_of(raw: &Value) -> Vec<Element> {
    elements(raw.get("elements"))
}

fn elements(raw: Option<&Value>) -> Vec<Element> {
    let Some(list) = raw.and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(list.len());
    for item in list {
        if let Some(element) = element(item) {
            out.push(element);
        }
    }
    out
}

/// 单个内核元素 → 统一元素。
///
/// 只搬运字段：`elementType` 与子元素名一一对应。接收侧没有「发不出去」的
/// 问题，所以内核认识的类型都尽量翻出来；翻不出来的（转账、礼物、按钮菜单）
/// 没有正文可报，跳过即可。
fn element(item: &Value) -> Option<Element> {
    match int(item.get("elementType")).unwrap_or_else(|| infer(item)) {
        1 => {
            let text = item.get("textElement")?;
            let content = text.get("content").and_then(Value::as_str).unwrap_or("");
            // 群里 @ 人是文本元素带 atType/atUid，不是单独的 @ 元素
            match int(text.get("atType")).unwrap_or(0) {
                // atType=1：@全体成员
                1 => Some(Element::MentionAll),
                // atType=2：@某人。客户端把号码放 atUid、uid 放 atNtUid ——
                // 号码直接就是 OneBot 要的 user_id，缺了才拿 uid 查换算表
                2 => {
                    let uin = int(text.get("atUid"))
                        .filter(|uin| *uin > 0)
                        .or_else(|| {
                            names::uin(&text_or_none(text.get("atNtUid")).unwrap_or_default())
                        })
                        .unwrap_or(0);
                    let name = content.trim_start_matches('@').trim();
                    Some(Element::At {
                        uin,
                        name: if name.is_empty() {
                            None
                        } else {
                            Some(name.to_string())
                        },
                    })
                }
                _ => {
                    if content.is_empty() {
                        None
                    } else {
                        Some(Element::Text {
                            text: content.to_string(),
                        })
                    }
                }
            }
        }
        2 => {
            let pic = item.get("picElement")?;
            Some(Element::Image {
                url: text_or_none(pic.get("picUrl")).or_else(|| text_or_none(pic.get("originUrl"))),
                file: text_or_none(pic.get("fileUuid"))
                    .or_else(|| text_or_none(pic.get("fileName"))),
                summary: text_or_none(pic.get("summary"))
                    .or_else(|| text_or_none(pic.get("fileName"))),
                // picSubType 1 是表情包，其余按普通图片
                sub_type: int(pic.get("picSubType"))
                    .unwrap_or(0)
                    .clamp(0, u8::MAX as i64) as u8,
                width: int(pic.get("picWidth"))
                    .map(|value| value.max(0) as u32)
                    .filter(|value| *value > 0),
                height: int(pic.get("picHeight"))
                    .map(|value| value.max(0) as u32)
                    .filter(|value| *value > 0),
            })
        }
        3 => {
            let file = item.get("fileElement")?;
            Some(Element::File {
                name: text(file.get("fileName")),
                url: text_or_none(file.get("filePath")),
                size: int(file.get("fileSize")).map(|size| size.max(0) as u64),
                // 收下来的文件只知道它自己，不在哪个文件夹里
                folder: None,
            })
        }
        4 => {
            let ptt = item.get("pttElement")?;
            Some(Element::Voice {
                url: None,
                file: text_or_none(ptt.get("fileUuid")),
                duration: int(ptt.get("duration")).map(|value| value.max(0) as u32),
                // voiceChangeType 非 0 就是变声
                magic: int(ptt.get("voiceChangeType")).unwrap_or(0) != 0,
            })
        }
        5 => {
            let video = item.get("videoElement")?;
            Some(Element::Video {
                url: text_or_none(video.get("videoUrl")),
                file: text_or_none(video.get("filePath")),
                summary: text_or_none(video.get("fileName")),
                // 客户端把视频尺寸记在缩略图宽高里，认不到再退到通用字段名
                width: int(video.get("thumbWidth"))
                    .or_else(|| int(video.get("width")))
                    .map(|value| value.max(0) as u32)
                    .filter(|value| *value > 0),
                height: int(video.get("thumbHeight"))
                    .or_else(|| int(video.get("height")))
                    .map(|value| value.max(0) as u32)
                    .filter(|value| *value > 0),
            })
        }
        6 => {
            let face = item.get("faceElement")?;
            Some(Element::Face {
                id: text(face.get("faceIndex")),
                // faceType=2 是大表情
                big: int(face.get("faceType")) == Some(2),
            })
        }
        7 => {
            let reply = item.get("replyElement")?;
            // 客户端把 replyMsgId 拼成了 replayMsgId，两个都认
            let id = text_or_none(reply.get("replayMsgId"))
                .or_else(|| text_or_none(reply.get("replyMsgId")))
                .unwrap_or_default();
            Some(Element::Reply { id })
        }
        // 8 是灰条，由上层 gray_tip 单独翻译成通知，这里不当正文
        8 => None,
        10 => {
            // bytesData 里既有 JSON 卡片也有 XML 卡片，看开头分
            let data = item
                .pointer("/arkElement/bytesData")
                .and_then(Value::as_str)?;
            if data.trim_start().starts_with('<') {
                Some(Element::Xml {
                    data: data.to_string(),
                })
            } else if let Some(nodes) = multimsg_nodes(data) {
                // 合并转发的 ark 卡片：resid 是服务端上传后回填的资源 id，
                // 有它客户端才拉得开全文；没有就只剩摘要预览
                let id = serde_json::from_str::<Value>(data)
                    .ok()
                    .and_then(|card| text_or_none(card.pointer("/meta/detail/resid")))
                    .filter(|id| !id.is_empty());
                Some(Element::Forward { id, nodes })
            } else {
                Some(Element::Json {
                    data: data.to_string(),
                })
            }
        }
        11 => {
            let face = item.get("marketFaceElement")?;
            Some(Element::Mface {
                emoji_id: text(face.get("emojiId")),
                emoji_package_id: text(face.get("emojiPackageId")),
                key: text(face.get("key")),
                summary: text_or_none(face.get("faceName"))
                    .or_else(|| text_or_none(face.get("summary"))),
            })
        }
        13 => {
            // 超长消息/长转发：正文要拿 resId 再拉一趟，先留个资源 id
            let long = item
                .get("longMsgElement")
                .or_else(|| item.get("structLongMsgElement"))?;
            let id =
                text_or_none(long.get("resId")).or_else(|| text_or_none(long.get("fileUuid")))?;
            Some(Element::Forward {
                id: Some(id),
                nodes: Vec::new(),
            })
        }
        // 14 是 markdown 消息：正文在 content 里，里面裹着 mqqapi 链接
        14 => {
            let content = item
                .pointer("/markdownElement/content")
                .and_then(Value::as_str)
                .map(markdown)
                .filter(|text| !text.is_empty())?;
            Some(Element::Markdown { content })
        }
        15 => {
            // 动图表情：没有独立的消息段类型，按表情包图片报出去
            let gif = item.get("giphyElement")?;
            Some(Element::Image {
                url: text_or_none(gif.get("url")),
                file: text_or_none(gif.get("id")),
                summary: None,
                sub_type: 1,
                width: int(gif.get("width"))
                    .map(|value| value.max(0) as u32)
                    .filter(|value| *value > 0),
                height: int(gif.get("height"))
                    .map(|value| value.max(0) as u32)
                    .filter(|value| *value > 0),
            })
        }
        16 => {
            let forward = item.get("multiForwardMsgElement")?;
            Some(Element::Forward {
                id: text_or_none(forward.get("resId")),
                nodes: Vec::new(),
            })
        }
        // 9 转账 / 12 直播礼物 / 17 按钮菜单 / 18 礼物 / 19 日历：没有正文可报
        _ => None,
    }
}

/// `com.tencent.multimsg` 的合并转发卡片 → 预览节点。
///
/// 卡片里只有每条被转发消息的一行摘要（`发送者: 摘要`），没有号码，所以号码
/// 一律给 0：能让人看出「这是一条转发」就够了，真要全文得拿 resId 再拉一趟。
/// 不是合并转发的卡片返回 `None`，交回 JSON 卡片处理。
pub(crate) fn multimsg_nodes(data: &str) -> Option<Vec<ForwardNode>> {
    let json: Value = serde_json::from_str(data).ok()?;
    if text(json.get("app")) != "com.tencent.multimsg" {
        return None;
    }
    let news = json.pointer("/meta/detail/news")?.as_array()?;
    Some(
        news.iter()
            .map(|news| ForwardNode {
                id: None,
                uin: 0,
                nickname: String::new(),
                elements: vec![Element::Text {
                    text: text(news.get("text")),
                }],
            })
            .collect(),
    )
}

/// 老载荷偶尔不带 `elementType`：按「哪个子元素在」反推一次。
fn infer(item: &Value) -> i64 {
    for (key, kind) in [
        ("textElement", 1),
        ("picElement", 2),
        ("fileElement", 3),
        ("pttElement", 4),
        ("videoElement", 5),
        ("faceElement", 6),
        ("replyElement", 7),
        ("grayTipElement", 8),
        ("arkElement", 10),
        ("marketFaceElement", 11),
        ("markdownElement", 14),
        ("giphyElement", 15),
        ("multiForwardMsgElement", 16),
    ] {
        if item.get(key).is_some() {
            return kind;
        }
    }
    0
}

/// 会话场景：`chatType` 为 2 就是群。
fn scene_of(raw: &Value) -> Scene {
    if int(raw.get("chatType")) == Some(2) {
        Scene::Group
    } else {
        Scene::Private
    }
}

fn contact_of(raw: &Value) -> ContactId {
    ContactId {
        scene: scene_of(raw),
        peer: peer_uin(raw),
    }
}

/// 记录的会话对端。
///
/// 群聊是群号、私聊是好友号码，通常就写在 `peerUin` 里；灰条记录常把它
/// 写成 `"0"`，只剩 `peerUid`（`u_xxx`），这时按换算表换成号码。群聊的
/// `peerUid` 有时本身就是群号，数字形态直接能用。
fn peer_uin(raw: &Value) -> i64 {
    int(raw.get("peerUin"))
        .filter(|uin| *uin > 0)
        .or_else(|| int(raw.get("peerUid")).filter(|uin| *uin > 0))
        .or_else(|| names::uin(&text(raw.get("peerUid"))))
        .unwrap_or(0)
}

/// uid → 号码。
///
/// 内核在这几个字段里给的是 `u_xxx` 这类 uid，号码只能从数字形态里取，
/// 取不到再查换算表（换算结果由 `names` 缓存）；都没有就按 0（未知）处理，
/// 不拿 uid 硬当号码——那样下游会去查一个不存在的人。
fn uin_of(value: Option<&Value>) -> Option<i64> {
    let value = value?;
    if let Some(uin) = int(Some(value)).filter(|uin| *uin > 0) {
        return Some(uin);
    }
    names::uin(value.as_str()?)
}

/// 一方是谁：先看记录里自带的号码，再查换算表。
///
/// 私聊里 `peerUid` 就是 `peerUin` 那个人，不用问客户端也换得出号码；
/// 其余 uid 靠换算表——普通消息会把发送者的 uid 与号码顺手记进去。
fn who(raw: &Value, uid: Option<&Value>) -> Option<i64> {
    uid_uin(raw, uid?.as_str().filter(|uid| !uid.is_empty())?)
}

/// uid → 号码；私聊里 `peerUid` 就是 `peerUin` 那个人，不用问客户端。
fn uid_uin(raw: &Value, uid: &str) -> Option<i64> {
    if text(raw.get("peerUid")) == uid {
        if let Some(uin) = int(raw.get("peerUin")).filter(|uin| *uin > 0) {
            return Some(uin);
        }
    }
    names::uin(uid)
}

/// 记录里同时给了发送者的 uid 与号码，就记进换算表。
///
/// 灰条只带 `u_xxx`，而每条普通消息都带着 `senderUid` 与 `senderUin`；
/// 攒下来，同一个人戳一戳、撤回时就不用再打一趟桥。
fn learn(raw: &Value) {
    let Some(uid) = text_or_none(raw.get("senderUid")) else {
        return;
    };
    let Some(uin) = int(raw.get("senderUin")).filter(|uin| *uin > 0) else {
        return;
    };
    if uid.starts_with("u_") {
        names::remember(vec![(uid, uin)]);
    }
}

/// markdown 正文去壳：`[文字](链接)` 只留文字，`[](...)` 整段去掉。
///
/// 客户端把 @ 人、指令按钮都写成 mqqapi 链接，原样留着日志里全是转义串。
fn markdown(content: &str) -> String {
    let mut out = String::new();
    let mut rest = content;
    while let Some(start) = rest.find('[') {
        out.push_str(&rest[..start]);
        let tail = &rest[start + 1..];
        let Some(close) = tail.find(']') else {
            out.push_str(&rest[start..]);
            return out;
        };
        let label = &tail[..close];
        let after = &tail[close + 1..];
        match after.strip_prefix('(').and_then(|link| link.find(')')) {
            // 是链接：文字留着，地址丢掉
            Some(end) => {
                out.push_str(label);
                rest = &after[end + 2..];
            }
            // 不是链接：这个方括号是正文，原样放回去接着找
            None => {
                out.push('[');
                rest = tail;
            }
        }
    }
    out.push_str(rest);
    out.trim().to_string()
}

/// 系统消息载荷 → 原始字节。
///
/// 桥按「参数」摊开回调：纯数字数组是字节本身，末尾还可能多带一个 uid
/// 字符串，个别版本再包一层 `{buf: [...]}`。这里只认数字，别的元素跳过。
fn bytes_of(data: &Value) -> Vec<u8> {
    let mut out = Vec::new();
    take_bytes(data, &mut out);
    out
}

fn take_bytes(value: &Value, out: &mut Vec<u8>) {
    match value {
        Value::Array(list) => list.iter().for_each(|item| take_bytes(item, out)),
        Value::Object(map) => {
            for key in ["buf", "bytes", "data"] {
                if let Some(inner) = map.get(key) {
                    take_bytes(inner, out);
                    return;
                }
            }
        }
        Value::Number(_) => {
            if let Some(byte) = value.as_i64() {
                out.push(byte as u8);
            }
        }
        _ => {}
    }
}

/// 消息时刻 → 秒。
///
/// 内核不同版本给的单位不一样：多数是秒（`1797264187`），个别版本给毫秒
/// （`1797264187000`）。按数量级归一：13 位以上当毫秒除 1000，免得秒又被
/// 当成毫秒除成 1797263，时间线和排序全乱。
fn epoch(raw: &Value) -> Option<i64> {
    let value = int(raw.get("msgTime")).filter(|value| *value > 0)?;
    Some(if value >= 1_000_000_000_000 {
        value / 1000
    } else {
        value
    })
}

fn seconds(raw: &Value) -> i64 {
    epoch(raw).unwrap_or_else(now)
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
    use serde_json::json;

    /// 一条带灰条的消息记录：`chatType` 1 私聊 / 2 群聊；灰条记录的
    /// `senderUin` 是 "0"，只有 uid。
    fn tip_record(
        chat: i64,
        peer_uin: &str,
        peer_uid: &str,
        sender_uid: &str,
        tip: Value,
    ) -> Value {
        json!({
            "chatType": chat.to_string(),
            "peerUin": peer_uin,
            "peerUid": peer_uid,
            "senderUin": "0",
            "senderUid": sender_uid,
            "msgId": "7000001",
            "msgTime": "1797061880000",
            "elements": [{ "grayTipElement": tip }],
        })
    }

    fn poke(raw: &Value) -> Notice {
        match messages(raw).into_iter().next() {
            Some(Event::Notice(notice)) => notice,
            other => panic!("没解析出通知: {other:?}"),
        }
    }

    #[test]
    fn 群戳一戳两边都换出号码() {
        names::remember(vec![
            ("u_poker".to_string(), 111),
            ("u_target".to_string(), 222),
        ]);
        let raw = tip_record(
            2,
            "1102415311",
            "1102415311",
            "u_poker",
            json!({ "subElementType": "9", "aioOpGrayTipElement": { "peerUid": "u_target" } }),
        );
        let Notice::Poke {
            contact,
            user,
            target,
            ..
        } = poke(&raw)
        else {
            panic!("不是戳一戳");
        };
        assert_eq!(contact.scene, Scene::Group);
        assert_eq!(contact.peer, 1_102_415_311);
        assert_eq!(user, 111);
        assert_eq!(target, 222);
    }

    #[test]
    fn 重复的戳一戳灰条不再落成提示消息() {
        names::remember(vec![
            ("u_poker3".to_string(), 555),
            ("u_target3".to_string(), 666),
        ]);
        let raw = tip_record(
            2,
            "1102415311",
            "1102415311",
            "u_poker3",
            json!({
                "subElementType": "17",
                "jsonGrayTipElement": {
                    "busiId": "1061",
                    "jsonStr": "{\"items\":[{\"type\":\"qq\",\"uid\":\"u_poker3\"},{\"type\":\"img\"},{\"type\":\"nor\",\"txt\":\"戳了戳\"},{\"type\":\"qq\",\"uid\":\"u_target3\"},{\"type\":\"nor\",\"txt\":\"的肩膀\"}]}"
                },
            }),
        );
        // 第一次：正常上报成通知
        assert!(matches!(poke(&raw), Notice::Poke { .. }));
        // 同一次戳一戳又推一遍灰条（系统消息之外的重复推送）：去重拦下后
        // 不能再落成 `Tip` 消息，否则界面上同一次戳一戳会展示成两行
        assert!(messages(&raw).is_empty());
    }

    #[test]
    fn 私聊戳一戳靠记录里的号码() {
        // 私聊里 `peerUid` 就是 `peerUin` 那个人，换算表里没有也换得出
        let raw = tip_record(
            1,
            "10001",
            "u_someone",
            "u_someone",
            json!({ "aioOpGrayTipElement": { "peerUid": "u_someone" } }),
        );
        let Notice::Poke {
            contact,
            user,
            target,
            ..
        } = poke(&raw)
        else {
            panic!("不是戳一戳");
        };
        assert_eq!(contact.scene, Scene::Private);
        assert_eq!(user, 10_001);
        assert_eq!(target, 10_001);
    }

    #[test]
    fn 私聊灰条靠对端号码定双方() {
        // 灰条里第一个 uid 就是对端 → 对方戳我。号码用记录里现成的，
        // 不依赖 uid 换算表（否则自己那个 uid 换不出就整条丢掉）
        names::set_self(1_234_567);
        let raw = tip_record(
            1,
            "10001",
            "u_friend",
            "u_friend",
            json!({
                "subElementType": "17",
                "jsonGrayTipElement": {
                    "busiId": "1061",
                    "jsonStr": "{\"items\":[{\"type\":\"qq\",\"uid\":\"u_friend\"},{\"type\":\"qq\",\"uid\":\"u_me_unknown\"}]}"
                },
            }),
        );
        let Notice::Poke {
            contact,
            user,
            target,
            ..
        } = poke(&raw)
        else {
            panic!("不是戳一戳");
        };
        assert_eq!(contact.scene, Scene::Private);
        assert_eq!(contact.peer, 10_001);
        assert_eq!(user, 10_001);
        assert_eq!(target, 1_234_567);
        names::set_self(0);
    }

    #[test]
    fn 群戳一戳灰条按字段取双方() {
        // 真实报文：`subElementType` 17，`busiId` 1061，items 里两个 qq uid
        names::remember(vec![
            ("u_CoeBjVcxuX5xVujXGeBNYA".to_string(), 3_774_177_076),
            ("u_PiAAEVdW5HGenY_OBjoitg".to_string(), 2_794_902_431),
        ]);
        let raw = tip_record(
            2,
            "1102415311",
            "1102415311",
            "u_unknown",
            json!({
                "subElementType": "17",
                "aioOpGrayTipElement": null,
                "jsonGrayTipElement": {
                    "busiId": "1061",
                    "isServer": true,
                    "jsonStr": "{\"align\":\"center\",\"items\":[{\"type\":\"qq\",\"uid\":\"u_CoeBjVcxuX5xVujXGeBNYA\"},{\"type\":\"img\",\"src\":\"http://tianquan.gtimg.cn/nudgeaction/item/0/expression.jpg\"},{\"type\":\"nor\",\"txt\":\"戳了戳\"},{\"type\":\"qq\",\"uid\":\"u_PiAAEVdW5HGenY_OBjoitg\"},{\"type\":\"nor\",\"txt\":\"\"}]}"
                },
            }),
        );
        let Notice::Poke {
            contact,
            user,
            target,
            text,
            ..
        } = poke(&raw)
        else {
            panic!("不是戳一戳");
        };
        assert_eq!(contact.scene, Scene::Group);
        assert_eq!(contact.peer, 1_102_415_311);
        assert_eq!(user, 3_774_177_076);
        assert_eq!(target, 2_794_902_431);
        // 文案按灰条原文拼，号码占位，前端再换成昵称
        assert_eq!(text.as_deref(), Some("3774177076 戳了戳 2794902431"));
    }

    #[test]
    fn 戳一戳没有模板时用灰条现成文案() {
        // AIO 操作灰条没有 `jsonGrayTipElement`，文案在 `wording` 里
        names::remember(vec![
            ("u_poker2".to_string(), 333),
            ("u_target2".to_string(), 444),
        ]);
        let raw = tip_record(
            2,
            "1102415311",
            "1102415311",
            "u_poker2",
            json!({
                "subElementType": "9",
                "aioOpGrayTipElement": { "peerUid": "u_target2", "wording": "拍了拍" }
            }),
        );
        let Notice::Poke { text, .. } = poke(&raw) else {
            panic!("不是戳一戳");
        };
        assert_eq!(text.as_deref(), Some("拍了拍"));
    }

    #[test]
    fn 别的模板灰条不是戳一戳() {
        // 同样是 jsonGrayTipElement，但既不是 17 也不是 1061 模板
        let raw = tip_record(
            2,
            "1102415311",
            "1102415311",
            "u_talker",
            json!({
                "subElementType": "9",
                "jsonGrayTipElement": {
                    "busiId": "1000",
                    "jsonStr": "{\"items\":[{\"type\":\"qq\",\"uid\":\"u_a\"},{\"type\":\"qq\",\"uid\":\"u_b\"}]}"
                },
            }),
        );
        assert!(gray_tip(&raw).is_none());
    }

    #[test]
    fn 空灰条不算戳一戳() {
        // 桥把「没有这个属性」也写成 null，之前每条灰条都报一次全零戳一戳
        let raw = tip_record(
            2,
            "1102415311",
            "1102415311",
            "u_talker",
            json!({ "aioOpGrayTipElement": null }),
        );
        assert!(gray_tip(&raw).is_none());
    }

    #[test]
    fn 群灰条把群号当目标就不报() {
        // 群里 `peerUid` 有时就是群号本身，那不是被戳的人
        let raw = tip_record(
            2,
            "1102415311",
            "1102415311",
            "u_poker",
            json!({ "aioOpGrayTipElement": { "peerUid": "1102415311" } }),
        );
        assert!(gray_tip(&raw).is_none());
    }

    #[test]
    fn 普通消息顺手攒出换算表() {
        // 先来一条他自己发的消息：uid 与号码都在
        let said = json!({
            "chatType": "2", "peerUin": "1102415311", "peerUid": "1102415311",
            "senderUin": "333", "senderUid": "u_talker",
            "msgId": "7000002", "msgTime": "1797061880000",
            "elements": [{ "textElement": { "content": "在" } }],
        });
        messages(&said);
        // 再戳一下：灰条只给 uid，靠刚才攒下来的那条
        let raw = tip_record(
            2,
            "1102415311",
            "1102415311",
            "u_talker",
            json!({ "subElementType": "9", "aioOpGrayTipElement": { "peerUid": "u_talker" } }),
        );
        let Notice::Poke { user, target, .. } = poke(&raw) else {
            panic!("不是戳一戳");
        };
        assert_eq!(user, 333);
        assert_eq!(target, 333);
    }

    #[test]
    fn 历史里的戳一戳灰条拼出双方() {
        names::remember(vec![
            ("u_hist_poker".to_string(), 7_774_177_076),
            ("u_hist_target".to_string(), 6_794_902_431),
        ]);
        let raw = tip_record(
            2,
            "1102415311",
            "1102415311",
            "u_unknown",
            json!({
                "subElementType": "17",
                "jsonGrayTipElement": {
                    "busiId": "1061",
                    "jsonStr": "{\"items\":[{\"type\":\"qq\",\"uid\":\"u_hist_poker\"},{\"type\":\"img\"},{\"type\":\"nor\",\"txt\":\"拍了拍\"},{\"type\":\"qq\",\"uid\":\"u_hist_target\"},{\"type\":\"nor\",\"txt\":\"的瞧你我啊\"}]}"
                },
            }),
        );
        let list = plain_messages(&[raw.clone()]);
        let Element::Tip { text, brief } = &list[0].elements[0] else {
            panic!("历史里的灰条应该落成一条系统提示");
        };
        // 和实时通知同形：号码占位，前端再换成昵称
        assert_eq!(text, "7774177076 拍了拍 6794902431 的瞧你我啊");
        // 列表预览用不带号码的短句
        assert_eq!(brief.as_deref(), Some("拍了拍的瞧你我啊"));
        // 回看历史不是新的戳：不能占掉去重名额，实时那条还得报
        assert!(matches!(poke(&raw), Notice::Poke { .. }));
    }

    #[test]
    fn 历史里的aio戳一戳补上发起者号码() {
        names::remember(vec![
            ("u_hist_aio_poker".to_string(), 5_000_000_001),
            ("u_hist_aio_target".to_string(), 5_000_000_002),
        ]);
        let raw = tip_record(
            2,
            "1102415311",
            "1102415311",
            "u_hist_aio_poker",
            json!({
                "subElementType": "9",
                "aioOpGrayTipElement": { "peerUid": "u_hist_aio_target", "wording": "拍了拍" }
            }),
        );
        let list = plain_messages(&[raw]);
        let Element::Tip { text, brief } = &list[0].elements[0] else {
            panic!("历史里的灰条应该落成一条系统提示");
        };
        assert_eq!(text, "5000000001 拍了拍");
        assert_eq!(brief.as_deref(), Some("拍了拍"));
    }

    #[test]
    fn 历史里的其他灰条照旧显示措辞() {
        let raw = tip_record(
            2,
            "1102415311",
            "1102415311",
            "u_talker",
            json!({ "subElementType": "1", "revokeElement": { "wording": "张三撤回了一条消息" } }),
        );
        let list = plain_messages(&[raw]);
        let Element::Tip { text, brief } = &list[0].elements[0] else {
            panic!("历史里的灰条应该落成一条系统提示");
        };
        assert_eq!(text, "张三撤回了一条消息");
        assert_eq!(*brief, None);
    }
}
