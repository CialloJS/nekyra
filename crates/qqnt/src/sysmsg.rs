//! 系统消息（`onRecvSysMsg`）的解码。
//!
//! 内核给的是 protobuf 字节。结构照 QQ 的 `PushMsgBody`：
//!   - 1 头 `ResponseHead`：1 发起号码、2 发起 uid、5 接收号码、6 接收 uid
//!   - 2 内容头 `ContentHead`：1 类型、2 子类型、3 c2c 指令、4 消息 id、
//!     5 序列号、6 秒级时间戳
//!   - 3 正文 `MessageBody`：1 富文本、2 `msgContent`（真正的载荷）
//! 类型与子类型的名字来自 SnowLuma 的实测枚举（`PkgType` / `Event0x210SubType`
//! / `Event0x2DCSubType`）；正文再往下各类型自说自话，认得的标字段名，
//! 认不得的按线格式摊开。

use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, OnceLock};

use crate::names;

/// 一层 protobuf 字段。
enum Field<'a> {
    Varint(u64),
    Bytes(&'a [u8]),
    Fixed32(&'a [u8]),
    Fixed64(&'a [u8]),
}

/// 系统消息里认出来的一次戳一戳。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Poke {
    /// 谁戳的
    pub from: u64,
    /// 被戳的
    pub to: u64,
    /// 群戳一戳的群号；私聊戳没有
    pub group: Option<u64>,
    /// 这条消息的接收者（就是自己）：私聊靠它判断对端是谁
    pub me: Option<u64>,
    /// 灰条文案（号码占位）：动作词与后缀都在模板里现成，拼出来就是
    /// 客户端灰条那句；模板缺失时为 `None`
    pub text: Option<String>,
    /// 秒级时间戳
    pub time: i64,
}

/// 从系统消息里取戳一戳。
///
/// 好友戳一戳是固定子类型（528 / 290），群里的戳一戳是 732 / 20。正文不是
/// 结构体而是一串键值模板：`uin_str1` 发起、`uin_str2` 接收。这里只认这两个
/// 协议键名，不去读模板里的文案——文案是给人看的，换个说法就认不出来了。
/// 群号在正文 `NotifyMessageBody` 的 4 号字段。
///
/// 去重由 `describe` 负责：调用方先用它过一遍，拿到 `Some` 之后再调这里。
pub fn poke(bytes: &[u8]) -> Option<Poke> {
    let top = fields(bytes)?;
    let head = part(&top, 1);
    let meta = part(&top, 2)?;
    let kind = number(&meta, 1);
    let sub = number(&meta, 2);
    let time = number(&meta, 6).map_or(0, |sec| sec as i64);
    let body = part(&top, 3)?;
    // 头的 5 号是接收号码：私聊时它就是自己
    let me = head.as_deref().and_then(|head| number(head, 5));

    let friend = kind == Some(528) && sub == Some(290);
    let in_group = kind == Some(732) && sub == Some(20);
    if !friend && !in_group {
        return None;
    }

    // 模板挂在哪一层随版本变（好友戳在 `msgContent` 里，群灰条在
    // `generalGrayTip` 里），所以整棵往下收，不去猜第几号字段
    let template = template_of(&body)?;
    let (Some(from), Some(to)) = (
        template.get("uin_str1").and_then(|uin| uin.parse().ok()),
        template.get("uin_str2").and_then(|uin| uin.parse().ok()),
    ) else {
        tracing::debug!(
            kind = ?kind,
            sub = ?sub,
            keys = ?template.keys().collect::<Vec<_>>(),
            "系统消息里没有戳一戳的双方号码"
        );
        return None;
    };
    // 群号不在头里，在正文 `NotifyMessageBody` 的 4 号字段
    let group = if in_group { number(&body, 4) } else { None };
    // 群戳一戳拿不到群号就先不报：报成私聊比不报更误导
    if in_group && group.is_none() {
        tracing::debug!("群戳一戳缺群号，先不报");
        return None;
    }
    // 灰条文案：动作词（「拍了拍」「戳了戳」）与后缀都是模板里现成的，
    // 拼成「发起 动作 接收 后缀」，号码占位，展示端再换成昵称
    let action = template.get("action_str").filter(|word| !word.is_empty());
    let suffix = template.get("suffix_str").filter(|word| !word.is_empty());
    let text = action.map(|action| match suffix {
        Some(suffix) => format!("{from} {action} {to} {suffix}"),
        None => format!("{from} {action} {to}"),
    });
    Some(Poke {
        from,
        to,
        group,
        me,
        text,
        time,
    })
}

/// 正文里的键值模板：`{1: key, 2: value}` 这种小结构重复出现一串。
///
/// 模板可能直接摊在正文上，也可能裹在 `msgContent` / `generalGrayTip` 这类
/// 子消息里，所以整棵往下收，不猜字段号。这里不走 `nested` 的「像不像文本」
/// 判断：号码与键名都是 ASCII，整段字节常常是合法 UTF-8，照样得按线格式解。
fn template_of(body: &[(u64, Field)]) -> Option<HashMap<String, String>> {
    let mut found = HashMap::new();
    collect_template(body, 0, &mut found);
    if found.contains_key("uin_str2") {
        return Some(found);
    }
    // 整段被 base64 裹着时先解开再收
    for (_, value) in body {
        let Field::Bytes(raw) = value else { continue };
        let Some(bytes) = base64(raw) else { continue };
        let Some(inner) = fields(&bytes) else {
            continue;
        };
        collect_template(&inner, 0, &mut found);
        if found.contains_key("uin_str2") {
            return Some(found);
        }
    }
    (!found.is_empty()).then_some(found)
}

/// 往下一层层找键值对，层数封顶免得在环里打转。
fn collect_template(list: &[(u64, Field)], depth: usize, out: &mut HashMap<String, String>) {
    if depth > 3 {
        return;
    }
    for (_, value) in list {
        let Field::Bytes(raw) = value else { continue };
        if let Some(inner) = fields(raw).filter(|inner| !inner.is_empty()) {
            collect_one(&inner, depth, out);
        } else if let Some(bytes) = base64(raw) {
            // 这一段是 base64 文本，解开再收
            if let Some(inner) = fields(&bytes).filter(|inner| !inner.is_empty()) {
                collect_one(&inner, depth, out);
            }
        }
    }
}

/// 一段 `{1: key, 2: value}` 就是一条键值对；不是就继续往下钻。
fn collect_one(inner: &[(u64, Field)], depth: usize, out: &mut HashMap<String, String>) {
    let key = inner.iter().find_map(|(tag, value)| match value {
        Field::Bytes(bytes) if *tag == 1 => std::str::from_utf8(bytes).ok(),
        _ => None,
    });
    let text = inner.iter().find_map(|(tag, value)| match value {
        Field::Bytes(bytes) if *tag == 2 => Some(String::from_utf8_lossy(bytes).into_owned()),
        _ => None,
    });
    match (key, text) {
        (Some(key), Some(text)) => {
            out.insert(key.to_string(), text);
        }
        _ => collect_template(inner, depth + 1, out),
    }
}

/// 解一条系统消息。`bytes` 是内核推上来的原始字节。
///
/// 同一条消息内核会连推两遍，所以重复的那遍返回 `None`。
pub fn describe(bytes: &[u8]) -> Option<String> {
    let Some(top) = fields(bytes).filter(|list| !list.is_empty()) else {
        return Some(format!("{} 个字节（不是 protobuf）", bytes.len()));
    };
    let head = part(&top, 1);
    let meta = part(&top, 2);
    let body = part(&top, 3);
    let kind = meta.as_deref().and_then(|meta| number(meta, 1));
    let sub = meta.as_deref().and_then(|meta| number(meta, 2));
    let id = meta.as_deref().and_then(|meta| number(meta, 4));

    // 一个消息 id 只报一次，别让下游看到两条一模一样的系统消息
    if let Some(id) = id {
        if !once(&format!("sys:{id}")) {
            return None;
        }
    }

    let mut parts = Vec::new();
    if let Some(sec) = meta.as_deref().and_then(|meta| number(meta, 6)) {
        parts.push(format!("时间={}", clock(sec)));
    }
    if let Some(kind) = kind {
        parts.push(match kind_name(kind) {
            Some(name) => format!("类型={kind}({name})"),
            None => format!("类型={kind}"),
        });
    }
    if let Some(sub) = sub {
        parts.push(match kind.and_then(|kind| sub_name(kind, sub)) {
            Some(name) => format!("子类型={sub}({name})"),
            None => format!("子类型={sub}"),
        });
    }
    if let Some(head) = head.as_deref() {
        if let Some(from) = who(head, 1, 2) {
            parts.push(format!("发起={from}"));
        }
        if let Some(to) = who(head, 5, 6) {
            parts.push(format!("接收={to}"));
        }
    }
    if let Some(id) = id {
        parts.push(format!("消息={id}"));
    }
    if let Some(body) = body.as_deref() {
        parts.push(format!("正文={}", payload(body, kind, sub)));
    }
    // 三段一个都没认出来，就整棵铺开：宁可啰嗦也别交白卷
    if parts.is_empty() {
        return Some(cap(&render(&top, 2)));
    }
    Some(cap(&parts.join(" ")))
}

/// 这个 key 是不是第一次见。表满了整体清空即可，只用来挡重复投递。
fn once(key: &str) -> bool {
    static SEEN: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    let seen = SEEN.get_or_init(|| Mutex::new(HashSet::new()));
    let mut seen = seen.lock().unwrap();
    if seen.len() > 4096 {
        seen.clear();
    }
    seen.insert(key.to_string())
}

/// 正文：`MessageBody` 里真正的内容是 `msgContent`。
///
/// 它常被裹成 base64 文本，也有直接给原始字节的；解出来再按已知结构标字段名。
fn payload(body: &[(u64, Field)], kind: Option<u64>, sub: Option<u64>) -> String {
    let content = body
        .iter()
        .find(|(field, _)| *field == 2)
        .map(|(_, value)| value);
    let Some(Field::Bytes(raw)) = content else {
        return match content {
            Some(value) => show(value, 3, None),
            // 没有 msgContent 就整段摊开，别把正文丢了
            None => render(body, 3),
        };
    };
    // 直接是 protobuf 的按已知结构摊开
    if let Some(inner) = nested(raw) {
        return named(&inner, 3, schema(kind, sub));
    }
    // 裹了 base64 的先解开
    if let Some(bytes) = base64(raw) {
        if let Some(inner) = nested(&bytes) {
            return named(&inner, 3, schema(kind, sub));
        }
    }
    // 两样都不是，就交给 `show` 兜底：二进制摊字段，文本原样给
    show(&Field::Bytes(raw), 3, schema(kind, sub))
}

/// 大类（`PkgType`）。
fn kind_name(kind: u64) -> Option<&'static str> {
    Some(match kind {
        33 => "群成员增加",
        34 => "群成员减少",
        44 => "管理员变动",
        85 => "自己入群",
        87 => "群邀请",
        528 => "0x210 事件",
        732 => "0x2dc 事件",
        _ => return None,
    })
}

/// 子类型：528 走 `Event0x210SubType`，732 走 `Event0x2DCSubType`。
fn sub_name(kind: u64, sub: u64) -> Option<&'static str> {
    Some(match (kind, sub) {
        (528, 35) => "加好友申请",
        (528, 39) => "名片赞",
        (528, 61) => "语音转文字",
        (528, 138) => "好友撤回",
        (528, 139) => "自己撤回",
        (528, 179) | (528, 226) => "新好友",
        (528, 277) => "对方正在输入",
        (528, 290) => "好友戳一戳",
        (528, 349) => "在线设备",
        (528, 364) => "好友备注变更",
        // SnowLuma 把 380 记作 `UnmappedClientState380`：客户端界面状态推送，
        // 没有对应的 OneBot 事件；382 是同一族，正文只有毫秒时间戳与状态位
        (528, 380) | (528, 382) => "客户端状态(未映射)",
        (732, 12) => "群禁言",
        (732, 16) => "群表情赞",
        (732, 17) => "群撤回",
        (732, 20) => "群灰条",
        (732, 21) => "群精华",
        _ => return None,
    })
}

/// 一层字段表；`child` 指出哪个字段的下一层另有一张表（比如设备列表）。
struct Schema {
    fields: &'static [(u64, &'static str)],
    child: Option<(u64, &'static Schema)>,
}

/// 732 的正文是 `NotifyMessageBody`。
static NOTIFY: Schema = Schema {
    fields: NOTIFY_FIELDS,
    child: None,
};

/// 528 子类型 349（在线设备）的正文是 `OnlineDeviceNotify`，字段 5 是设备列表。
static ONLINE_DEVICES: Schema = Schema {
    fields: ONLINE_DEVICE_FIELDS,
    child: Some((5, &ONLINE_DEVICE_ITEM)),
};

/// 设备列表的一项 `OnlineDeviceNotifyItem`。
static ONLINE_DEVICE_ITEM: Schema = Schema {
    fields: ONLINE_DEVICE_ITEM_FIELDS,
    child: None,
};

const NOTIFY_FIELDS: &[(u64, &str)] = &[
    (1, "type"),
    (4, "groupUin"),
    (5, "eventParam"),
    (11, "recall"),
    (13, "field13"),
    (21, "operatorUid"),
    (26, "generalGrayTip"),
    (33, "essenceMessage"),
    (37, "msgSequence"),
    (39, "field39"),
];

const ONLINE_DEVICE_FIELDS: &[(u64, &str)] = &[
    (1, "appId"),
    (2, "instanceId"),
    (3, "clientType"),
    (4, "platform"),
    (5, "devices"),
];

const ONLINE_DEVICE_ITEM_FIELDS: &[(u64, &str)] = &[
    (1, "appId"),
    (2, "instanceId"),
    (3, "clientType"),
    (4, "platform"),
    (5, "deviceName"),
];

/// 正文该用哪张字段表；没有归纳出来的就用字段号。
fn schema(kind: Option<u64>, sub: Option<u64>) -> Option<&'static Schema> {
    match (kind, sub) {
        (Some(732), _) => Some(&NOTIFY),
        (Some(528), Some(349)) => Some(&ONLINE_DEVICES),
        _ => None,
    }
}

/// 取某个字段的嵌套内容。
fn part<'a>(list: &[(u64, Field<'a>)], field: u64) -> Option<Vec<(u64, Field<'a>)>> {
    let value = list
        .iter()
        .find(|(tag, _)| *tag == field)
        .map(|(_, value)| value)?;
    match value {
        Field::Bytes(raw) => fields(raw).filter(|inner| !inner.is_empty()),
        _ => None,
    }
}

/// 某个字段的变长整数值。
fn number(list: &[(u64, Field)], field: u64) -> Option<u64> {
    list.iter().find_map(|(tag, value)| match value {
        Field::Varint(number) if *tag == field => Some(*number),
        _ => None,
    })
}

/// 一方是谁：有号码就用号码，只有 uid 就补上表里的号码。
fn who(list: &[(u64, Field)], uin_field: u64, uid_field: u64) -> Option<String> {
    if let Some(uin) = number(list, uin_field) {
        return Some(uin.to_string());
    }
    list.iter().find_map(|(tag, value)| match value {
        Field::Bytes(raw) if *tag == uid_field => std::str::from_utf8(raw).ok().map(tagged),
        _ => None,
    })
}

/// 字段表 → `1:2794902431,2:"u_xxx"` 这样的串，`depth` 层以内继续往下拆。
fn render(list: &[(u64, Field)], depth: usize) -> String {
    named(list, depth, None)
}

/// 同上，但认得的字段用名字代替字段号。
fn named(list: &[(u64, Field)], depth: usize, schema: Option<&Schema>) -> String {
    list.iter()
        .map(|(field, value)| {
            let name = schema
                .and_then(|schema| schema.fields.iter().find(|(tag, _)| tag == field))
                .map(|(_, name)| *name);
            // 这个字段的下一层另有字段表（比如设备列表里的每一项）
            let child = schema
                .and_then(|schema| schema.child)
                .filter(|(tag, _)| tag == field)
                .map(|(_, schema)| schema);
            match name {
                Some(name) => format!("{name}:{}", show(value, depth, child)),
                None => format!("{field}:{}", show(value, depth, child)),
            }
        })
        .collect::<Vec<_>>()
        .join(",")
}

fn show(value: &Field, depth: usize, schema: Option<&Schema>) -> String {
    match value {
        Field::Varint(number) => number.to_string(),
        Field::Fixed32(raw) | Field::Fixed64(raw) => format!("0x{}", hex(raw)),
        Field::Bytes(raw) => {
            // 二进制就按嵌套字段摊开：`08 06` 这种恰好也是合法 UTF-8，
            // 硬当文本印只会印出 `"\u{8}\u{6}"` 这样的乱码
            if binary(raw) {
                if depth > 0 {
                    if let Some(inner) = fields(raw).filter(|inner| !inner.is_empty()) {
                        return format!("{{{}}}", named(&inner, depth - 1, schema));
                    }
                }
                return format!("[{} 字节: {}]", raw.len(), preview(raw));
            }
            match std::str::from_utf8(raw) {
                Ok("") => "\"\"".to_string(),
                Ok(text) if text.starts_with("u_") => tagged(text),
                // 正文常把下一层消息裹成 base64，解得开就接着摊
                Ok(text) => unwrap64(raw, depth).unwrap_or_else(|| format!("{text:?}")),
                // 解不开的字节至少把开头几个亮出来，好对着样本继续推
                Err(_) => format!("[{} 字节: {}]", raw.len(), preview(raw)),
            }
        }
    }
}

/// 看着像二进制：读不成 UTF-8，或者读得成但夹着控制字符。
fn binary(raw: &[u8]) -> bool {
    match std::str::from_utf8(raw) {
        Ok(text) => text.chars().any(|c| c.is_control() && !c.is_whitespace()),
        Err(_) => true,
    }
}

/// base64 里裹着的那层 protobuf。
///
/// 解出来的字节是临时值，引用活不过函数，所以在这里就把字串渲染好返回。
fn unwrap64(raw: &[u8], depth: usize) -> Option<String> {
    let bytes = base64(raw)?;
    let inner = nested(&bytes)?;
    Some(format!("{{{}}}", render(&inner, depth.saturating_sub(1))))
}

/// 标准字母表的 base64；不像 base64 就返回空，别把普通字符串解成乱码。
fn base64(raw: &[u8]) -> Option<Vec<u8>> {
    if raw.len() < 8 || raw.len() % 4 != 0 {
        return None;
    }
    let mut out = Vec::with_capacity(raw.len() / 4 * 3);
    let mut acc = 0u32;
    let mut bits = 0;
    for (at, &byte) in raw.iter().enumerate() {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            // 补位只该出现在末尾
            b'=' if at + 2 >= raw.len() => continue,
            _ => return None,
        };
        acc = (acc << 6) | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}

/// 一段字节的开头，够看清是什么格式就行。
fn preview(bytes: &[u8]) -> String {
    const SHOWN: usize = 12;
    let head = hex(&bytes[..bytes.len().min(SHOWN)]);
    if bytes.len() > SHOWN {
        format!("{head} …")
    } else {
        head
    }
}

/// 一段字节能不能当嵌套消息看：解得开、且不是可读文本。
fn nested(bytes: &[u8]) -> Option<Vec<(u64, Field<'_>)>> {
    let list = fields(bytes)?;
    if list.is_empty() || std::str::from_utf8(bytes).is_ok() {
        return None;
    }
    Some(list)
}

/// 解一层字段；格式不对就返回空，宁可少说也不瞎猜。
fn fields(bytes: &[u8]) -> Option<Vec<(u64, Field<'_>)>> {
    let mut at = 0;
    let mut out = Vec::new();
    while at < bytes.len() {
        let key = varint(bytes, &mut at)?;
        let field = key >> 3;
        if field == 0 {
            return None;
        }
        let value = match key & 7 {
            0 => Field::Varint(varint(bytes, &mut at)?),
            1 => {
                let slice = bytes.get(at..at.checked_add(8)?)?;
                at += 8;
                Field::Fixed64(slice)
            }
            2 => {
                let len = varint(bytes, &mut at)? as usize;
                let slice = bytes.get(at..at.checked_add(len)?)?;
                at += len;
                Field::Bytes(slice)
            }
            5 => {
                let slice = bytes.get(at..at.checked_add(4)?)?;
                at += 4;
                Field::Fixed32(slice)
            }
            _ => return None,
        };
        out.push((field, value));
    }
    Some(out)
}

fn varint(bytes: &[u8], at: &mut usize) -> Option<u64> {
    let mut value = 0u64;
    let mut shift = 0;
    loop {
        let byte = *bytes.get(*at)?;
        *at += 1;
        value |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Some(value);
        }
        shift += 7;
        if shift > 63 {
            return None;
        }
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// 秒级时间戳 → `月-日 时:分:秒`（东八区；年份日志里已经有了）。
fn clock(sec: u64) -> String {
    let local = sec as i64 + 8 * 3600;
    let days = local.div_euclid(86_400);
    let rest = local.rem_euclid(86_400);
    let (month, day) = month_day(days);
    format!(
        "{month:02}-{day:02} {:02}:{:02}:{:02}",
        rest / 3600,
        rest % 3600 / 60,
        rest % 60
    )
}

fn month_day(days: i64) -> (i64, i64) {
    let mut year = 1970;
    let mut left = days;
    while left >= if leap(year) { 366 } else { 365 } {
        left -= if leap(year) { 366 } else { 365 };
        year += 1;
    }
    let mut month = 1;
    let lengths = [
        31,
        28 + i64::from(leap(year)),
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ];
    for len in lengths {
        if left < len {
            break;
        }
        left -= len;
        month += 1;
    }
    (month, left + 1)
}

fn leap(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

/// 一行日志放不下太多：超了截断，剩下的自己去翻原始字节。
fn cap(text: &str) -> String {
    const MAX: usize = 400;
    if text.chars().count() <= MAX {
        return text.to_string();
    }
    let mut out: String = text.chars().take(MAX).collect();
    out.push('…');
    out
}

/// uid 后面补上号码，省得看日志时再查一遍表。
fn tagged(uid: &str) -> String {
    match names::uin(uid) {
        Some(uin) => format!("{uid}({uin})"),
        None => uid.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::describe;

    /// 按线格式拼一段字段，用来还原一条抓到的系统消息。
    fn varint(mut value: u64) -> Vec<u8> {
        let mut out = Vec::new();
        loop {
            let byte = (value & 0x7f) as u8;
            value >>= 7;
            if value == 0 {
                out.push(byte);
                return out;
            }
            out.push(byte | 0x80);
        }
    }

    /// 变长整数字段。
    fn number(field: u64, value: u64) -> Vec<u8> {
        let mut out = varint(field << 3);
        out.extend(varint(value));
        out
    }

    /// 长度前缀字段。
    fn bytes(field: u64, body: &[u8]) -> Vec<u8> {
        let mut out = varint(field << 3 | 2);
        out.extend(varint(body.len() as u64));
        out.extend_from_slice(body);
        out
    }

    /// 一条系统消息（本机号码发给自己）：头 + 内容头 + 正文。
    fn sample(id: u64) -> Vec<u8> {
        let uid = "u_AOH7BcG_gljE2V4oHaQ7tA";
        let uin = 2_794_902_431u64;
        // 头：发起方与接收方的号码与 uid
        let mut head = number(1, uin);
        head.extend(bytes(2, uid.as_bytes()));
        head.extend(number(5, uin));
        head.extend(bytes(6, uid.as_bytes()));
        // 内容头：类型 732 / 子类型 12（群禁言）、消息 id、序列号、
        // 秒级时间戳（2026-12-12 15:20:42 东八区）
        let mut meta = number(1, 732);
        meta.extend(number(2, 12));
        meta.extend(number(4, id));
        meta.extend(number(5, 79_299_999_999));
        meta.extend(number(6, 1_797_060_042));
        // 正文：NotifyMessageBody，群号 + 操作者 uid
        let mut content = number(4, 1_104_913_943);
        content.extend(bytes(21, b"u_operator"));
        let body = bytes(2, &content);
        let mut out = bytes(1, &head);
        out.extend(bytes(2, &meta));
        out.extend(bytes(3, &body));
        out
    }

    #[test]
    fn 解出时间类型与双方() {
        let text = describe(&sample(79_299_999_998)).unwrap();
        assert!(text.starts_with("时间=12-12 15:20:42"), "{text}");
        assert!(text.contains("类型=732(0x2dc 事件)"), "{text}");
        assert!(text.contains("子类型=12(群禁言)"), "{text}");
        assert!(text.contains("发起=2794902431"), "{text}");
        assert!(text.contains("接收=2794902431"), "{text}");
        assert!(text.contains("消息=79299999998"), "{text}");
        assert!(text.contains("groupUin:1104913943"), "{text}");
    }

    #[test]
    fn 同一条消息只报一次() {
        let one = describe(&sample(79_299_999_997)).unwrap();
        assert!(one.contains("类型=732"), "{one}");
        // 内核会把同一条系统消息再推一遍
        assert!(describe(&sample(79_299_999_997)).is_none());
    }

    #[test]
    fn 正文的_base64_也解开() {
        // 528 的正文常把下一层消息裹成 base64
        let mut meta = number(1, 528);
        meta.extend(number(2, 382));
        let body = bytes(2, b"EP4CGAAgZSgA");
        let mut out = bytes(2, &meta);
        out.extend(bytes(3, &body));
        let text = describe(&out).unwrap();
        assert!(text.contains("类型=528(0x210 事件)"), "{text}");
        assert!(text.contains("2:382,3:0,4:101,5:0"), "{text}");
    }

    /// 一条好友戳一戳（528 / 290）。正文不是结构体，是一串 `{1: 键, 2: 值}`。
    fn poke_sample(id: u64) -> Vec<u8> {
        let mut head = number(1, 3_774_177_076);
        head.extend(bytes(2, b"u_poker"));
        head.extend(number(5, 2_794_902_431));
        head.extend(bytes(6, b"u_me"));
        let mut meta = number(1, 528);
        meta.extend(number(2, 290));
        meta.extend(number(4, id));
        meta.extend(number(6, 1_797_061_138));
        // 正文：1/2/3/6 几个整数字段 + 一串模板键值
        let mut content = number(1, 12);
        content.extend(number(2, 1061));
        content.extend(number(3, 7));
        content.extend(number(6, 1132));
        for (key, value) in [
            ("nick_str1", ""),
            ("nick_str2", ""),
            ("uin_str1", "3774177076"),
            ("uin_str2", "2794902431"),
            ("type_str2", "0"),
            ("suffix_str", "的瞧你我啊"),
            ("action_str", "拍了拍"),
        ] {
            let mut pair = bytes(1, key.as_bytes());
            pair.extend(bytes(2, value.as_bytes()));
            content.extend(bytes(7, &pair));
        }
        let mut out = bytes(1, &head);
        out.extend(bytes(2, &meta));
        out.extend(bytes(3, &bytes(2, &content)));
        out
    }

    #[test]
    fn 好友戳一戳从模板里取双方() {
        let raw = poke_sample(1_359_104_361);
        // 先过 describe 才会去重，poke 本身不管去重
        assert!(describe(&raw).unwrap().contains("子类型=290(好友戳一戳)"));
        let poke = super::poke(&raw).expect("应认出戳一戳");
        assert_eq!(poke.from, 3_774_177_076);
        assert_eq!(poke.to, 2_794_902_431);
        assert_eq!(poke.group, None);
        // 接收号码就是自己：私聊靠它判断对端，不用问当前登录账号
        assert_eq!(poke.me, Some(2_794_902_431));
        assert_eq!(poke.time, 1_797_061_138);
    }

    #[test]
    fn 别的系统消息不是戳一戳() {
        // 同一条 732/12 的群禁言不该被当成戳一戳
        assert!(super::poke(&sample(79_299_999_996)).is_none());
        // 528 里不是 290 的也不是
        let mut meta = number(1, 528);
        meta.extend(number(2, 349));
        let mut out = bytes(2, &meta);
        out.extend(bytes(3, &bytes(2, &number(1, 1001))));
        assert!(super::poke(&out).is_none());
    }

    #[test]
    fn 群戳一戳从通用灰条里取群号与双方() {
        // 732/20：正文按 NotifyMessageBody 排，4 号是群号，模板裹在 26 号
        let mut meta = number(1, 732);
        meta.extend(number(2, 20));
        meta.extend(number(4, 1_359_104_362));
        meta.extend(number(6, 1_797_061_200));
        let mut gray = number(1, 1);
        for (key, value) in [
            ("uin_str1", "3774177076"),
            ("uin_str2", "2794902431"),
            ("action_str", "拍了拍"),
        ] {
            let mut pair = bytes(1, key.as_bytes());
            pair.extend(bytes(2, value.as_bytes()));
            gray.extend(bytes(7, &pair));
        }
        let mut body = number(4, 1_104_913_943);
        body.extend(bytes(26, &gray));
        let mut out = bytes(2, &meta);
        out.extend(bytes(3, &body));
        let poke = super::poke(&out).expect("应认出群戳一戳");
        assert_eq!(poke.from, 3_774_177_076);
        assert_eq!(poke.to, 2_794_902_431);
        assert_eq!(poke.group, Some(1_104_913_943));
        assert_eq!(poke.time, 1_797_061_200);
    }

    #[test]
    fn 灰条缺号码就不报() {
        // 同一个 732/20，模板里只有 `uin_str1`：缺接收方就没法报，也不去别处猜
        let mut meta = number(1, 732);
        meta.extend(number(2, 20));
        let mut gray = number(1, 1);
        for (key, value) in [("uin_str1", "3774177076"), ("action_str", "拍了拍")] {
            let mut pair = bytes(1, key.as_bytes());
            pair.extend(bytes(2, value.as_bytes()));
            gray.extend(bytes(7, &pair));
        }
        let mut body = number(4, 1_104_913_943);
        body.extend(bytes(26, &gray));
        let mut out = bytes(2, &meta);
        out.extend(bytes(3, &body));
        assert!(super::poke(&out).is_none());
    }

    #[test]
    fn 灰条文案换了也照报() {
        // 只认 `uin_str1` / `uin_str2` 这两个协议键名，文案是给人看的，不参与判断
        let mut meta = number(1, 732);
        meta.extend(number(2, 20));
        let mut gray = number(1, 1);
        for (key, value) in [
            ("uin_str1", "3774177076"),
            ("uin_str2", "2794902431"),
            ("action_str", "戳了戳"),
        ] {
            let mut pair = bytes(1, key.as_bytes());
            pair.extend(bytes(2, value.as_bytes()));
            gray.extend(bytes(7, &pair));
        }
        let mut body = number(4, 1_104_913_943);
        body.extend(bytes(26, &gray));
        let mut out = bytes(2, &meta);
        out.extend(bytes(3, &body));
        let poke = super::poke(&out).expect("应认出戳一戳");
        assert_eq!(poke.from, 3_774_177_076);
        assert_eq!(poke.to, 2_794_902_431);
        assert_eq!(poke.group, Some(1_104_913_943));
    }

    #[test]
    fn 在线设备认得设备名() {
        // 528/349：正文是 OnlineDeviceNotify，字段 5 是设备列表
        let mut item = number(1, 1001);
        item.extend(number(2, 537_404_842));
        item.extend(number(3, 83_714));
        item.extend(number(4, 1));
        item.extend(bytes(5, b"DESKTOP-N6Q5DON"));
        let mut content = number(1, 1001);
        content.extend(number(2, 537_402_557));
        content.extend(number(3, 65_799));
        content.extend(number(4, 2));
        content.extend(bytes(5, &item));
        let mut meta = number(1, 528);
        meta.extend(number(2, 349));
        meta.extend(number(4, 2_735_550_587));
        let mut out = bytes(2, &meta);
        out.extend(bytes(3, &bytes(2, &content)));
        let text = describe(&out).unwrap();
        assert!(text.contains("子类型=349(在线设备)"), "{text}");
        assert!(text.contains("appId:1001"), "{text}");
        assert!(text.contains("devices:{appId:1001"), "{text}");
        assert!(text.contains("deviceName:\"DESKTOP-N6Q5DON\""), "{text}");
    }

    #[test]
    fn 二进制不硬当文本印() {
        // 528/382 的正文里 `08 06` 是合法 UTF-8，但其实是嵌套字段
        let mut meta = number(1, 528);
        meta.extend(number(2, 382));
        meta.extend(number(4, 3_688_307_573));
        let mut content = bytes(1, &[0x28, 0x02]);
        content.extend(bytes(14, &[0x08, 0x06]));
        let mut out = bytes(2, &meta);
        out.extend(bytes(3, &bytes(2, &content)));
        let text = describe(&out).unwrap();
        assert!(text.contains("子类型=382(客户端状态(未映射))"), "{text}");
        assert!(text.contains("1:{5:2}"), "{text}");
        assert!(text.contains("14:{1:6}"), "{text}");
    }

    #[test]
    fn 只有_uid_时用_uid() {
        // 头里只给 uid（陌生人的系统消息常见）
        let head = bytes(2, b"u_unknown_peer");
        let text = describe(&bytes(1, &head)).unwrap();
        assert_eq!(text, "发起=u_unknown_peer");
    }

    #[test]
    fn 不是_protobuf_时不瞎猜() {
        assert_eq!(describe(b"\x08").unwrap(), "1 个字节（不是 protobuf）");
        assert_eq!(describe(b"").unwrap(), "0 个字节（不是 protobuf）");
    }
}
