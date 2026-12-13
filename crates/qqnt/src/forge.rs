//! 合并转发的「发送者改写」。
//!
//! 客户端把各节点拼成一段 protobuf（`MultiMsgTransmit`）、压成 gzip、塞进长消息
//! 请求体之后才发出去。我们在这中间拦一道（见 `nekyra-proton` 的内联钩子），
//! 把外层信封里的 gzip 解开、按节点改写 `responseHead` 里的身份，再压回去。
//!
//! 实测（9.9.38-55398）：
//!   - 服务端把上传体里的节点发送者完全归属给上传者本人：responseHead 里
//!     写别人的号码、uid、昵称一律被顶掉；只声明号码+friendName（不写
//!     uid）也一样被回查资料覆盖。UI 转发能保留他人身份，靠的是
//!     contentHead 引用着那些人发的真实消息，服务端回查的是真实发送者；
//!   - 客户端自己组包时 responseHead 是 `2`=发送者 uid、`6`=toUid（同一个
//!     uid）、`7`={6: friendName}、`8`={4: 昵称, 5: 形态标记}——注意昵称
//!     在 `7` 里是个子消息，写成裸字符串服务端连整条上传都不认。
//!
//! 所以这里只做两件事：目标会话改写 + 按客户端方言把 uid 写回去（缺了它
//! 前端渲染整张卡片是空白），自定义昵称照写但预期被服务端顶掉。
//!
//! 信封（目标会话）在捕获时是「我的设备」，真正要发的是别的会话，所以目标字段
//! 也得一并改写：群是 `{1:3, 2:{2:"群号"}, 3:群号}`，私聊是 `{1:1, 2:{2:"uid"}}`。

use std::io::{Read, Write};

use flate2::Compression;
use flate2::read::GzDecoder;

/// 一个节点要写成的身份。
pub struct Who {
    /// 昵称。写两处：`responseHead.7.6`（客户端自己的 friendName 方言）、
    /// `responseHead.8.4`（UI 展示方言）。
    pub nickname: String,
    /// 发送者的内核 uid（`u_xxx`）。前端渲染卡片节点要用 uid 找头像，
    /// 缺了它整张卡片在前端就是一块空白（内核和服务器倒都认）。
    pub uid: String,
}

/// 从捕获的请求体里取出第一个节点的发送者 uid。
///
/// 暂存在「我的设备」里的消息都是自己发的，所以这个 uid 就是自己的；
/// 给「身份写自己」的节点复用，省得前端渲染时找不到人。
pub fn first_uid(body: &[u8]) -> Option<String> {
    let top = parse(body).ok()?;
    let envelope = field(&top, 2)?;
    let env = parse(&envelope.data).ok()?;
    let packed = field(&env, 4)?;
    let plain = gunzip(&packed.data).ok()?;
    let pb = parse(&plain).ok()?;
    let item = field(&pb, 2)?;
    let item = parse(&item.data).ok()?;
    let nodes = field(&item, 2)?;
    let inner = parse(&nodes.data).ok()?;
    let node = inner.iter().find(|part| part.num == 1 && part.wire == 2)?;
    let message = parse(&node.data).ok()?;
    let head = field(&message, 1)?;
    let head = parse(&head.data).ok()?;
    let uid = field(&head, 2)?;
    if uid.wire == 2 {
        Some(String::from_utf8_lossy(&uid.data).into_owned())
    } else {
        None
    }
}

/// 这条转发真正要发到哪儿。
pub enum Dest {
    Group(i64),
    /// 私聊：对端 uid（`u_xxx`）
    Private(String),
    /// 目标会话保持原样（还是捕获时那个「我的设备」）：
    /// 只借这一遍把改写后的正文上传到服务端换 resId。
    Keep,
}

/// 把客户端拼好的请求体改写成「指定发送者 + 指定目标」。
///
/// `who` 的条数必须与包里的节点数一致，否则宁可报错也不发出去：
/// 少写一条就是真身冒充，多写一条是错的。
pub fn rewrite(body: &[u8], who: &[Who], dest: &Dest) -> Result<Vec<u8>, String> {
    let mut top = parse(body)?;
    let envelope = field(&top, 2).ok_or("请求体里没有目标会话")?.clone();
    if envelope.wire != 2 {
        return Err("请求体里的目标会话不是子消息".into());
    }
    let mut env = parse(&envelope.data)?;

    // 一、目标会话：捕获时是「我的设备」，这里换成真正要发的会话
    let mut peer = match field(&env, 2) {
        Some(item) if item.wire == 2 => parse(&item.data)?,
        _ => Vec::new(),
    };
    match dest {
        Dest::Group(group) => {
            set_varint(&mut env, 1, 3);
            set_bytes(&mut peer, 2, group.to_string().as_bytes());
            set_bytes(&mut env, 2, &encode(&peer));
            set_varint(&mut env, 3, *group as u64);
        }
        Dest::Private(uid) => {
            set_varint(&mut env, 1, 1);
            set_bytes(&mut peer, 2, uid.as_bytes());
            set_bytes(&mut env, 2, &encode(&peer));
            // 私聊信封里没有对端号码这一栏，捕获那份也是空的，照做
            drop_field(&mut env, 3);
        }
        // 上传用：目标会话不动
        Dest::Keep => {}
    }

    // 二、正文：解开 gzip，逐条改写节点身份，再压回去
    let packed = field(&env, 4).ok_or("请求体里没有正文")?.clone();
    if packed.wire != 2 {
        return Err("请求体里的正文不是子消息".into());
    }
    let plain = gunzip(&packed.data)?;
    let pb = parse(&plain)?;
    let item = field(&pb, 2).ok_or("正文里没有 MultiMsg 容器")?.clone();
    let mut item = parse(&item.data)?;
    let inner_field = field(&item, 2).ok_or("正文里没有节点列表")?.clone();
    let inner = parse(&inner_field.data)?;

    let mut count = 0usize;
    let mut rebuilt = Vec::with_capacity(inner.len());
    for part in inner {
        if part.num == 1 && part.wire == 2 {
            let target = who.get(count).ok_or_else(|| {
                format!(
                    "节点数对不上：包里 {} 条，只给了 {} 条",
                    count + 1,
                    who.len()
                )
            })?;
            count += 1;
            let message = rewrite_node(parse(&part.data)?, target)?;
            rebuilt.push(Field {
                num: 1,
                wire: 2,
                data: encode(&message),
            });
        } else {
            rebuilt.push(part);
        }
    }
    if count != who.len() {
        return Err(format!(
            "节点数对不上：包里 {count} 条，给了 {} 条",
            who.len()
        ));
    }

    set_bytes(&mut item, 2, &encode(&rebuilt));
    let mut pb = pb;
    set_bytes(&mut pb, 2, &encode(&item));
    set_bytes(&mut env, 4, &gzip(&encode(&pb))?);
    set_bytes(&mut top, 2, &encode(&env));
    Ok(encode(&top))
}

/// 单条消息：按客户端自己的方言写 uid 与昵称，其余原样。
fn rewrite_node(mut message: Vec<Field>, who: &Who) -> Result<Vec<Field>, String> {
    let head_field = field(&message, 1).ok_or("节点里没有 responseHead")?.clone();
    if head_field.wire != 2 {
        return Err("节点的 responseHead 不是子消息".into());
    }
    let mut head = parse(&head_field.data)?;

    // 照客户端自己组包的方言写（从原始请求体解出来的）：responseHead 只有
    //   2 = 发送者 uid、6 = toUid（同一个 uid）、7 = {6: friendName}、
    //   8 = {4: 昵称, 5: 形态标记}。注意昵称在 7 里是个子消息，写成裸字符串
    //   服务端连整条上传都不认。
    // 身份只能是自己（服务端按上传者归属一切，详见模块注释）；自定义昵称
    // 各处都写了，但服务端回查资料后仍会顶掉——写上至少前端离线兜底时用得上。
    set_bytes(&mut head, 2, who.uid.as_bytes());
    set_bytes(&mut head, 6, who.uid.as_bytes());

    let mut friend = Vec::new();
    set_bytes(&mut friend, 6, who.nickname.as_bytes());
    set_bytes(&mut head, 7, &encode(&friend));

    let mut display = Vec::new();
    set_bytes(&mut display, 4, who.nickname.as_bytes());
    set_varint(&mut display, 5, 2);
    set_bytes(&mut head, 8, &encode(&display));

    // contentHead 引用（4 = msgUid、5 = seq）原样保留：客户端自己也带着。
    // 服务端按引用回查发送者，而引用的都是自己发的暂存消息——这也是节点
    // 身份只能是自己的根本原因。

    set_bytes(&mut message, 1, &encode(&head));

    // contentHead 引用（4 = msgUid、5 = seq）抹掉：引用着的是自己发的暂存
    // 消息，服务端回查到「这消息是三叶发的」就会连昵称一起顶掉；抹掉引用
    // 它无从核对，才可能认 responseHead 里声明的昵称。
    let mut content = match field(&message, 2) {
        Some(item) if item.wire == 2 => parse(&item.data)?,
        _ => Vec::new(),
    };
    drop_field(&mut content, 4);
    drop_field(&mut content, 5);
    set_bytes(&mut message, 2, &encode(&content));

    set_bytes(&mut message, 1, &encode(&head));
    Ok(message)
}

/// 一段 protobuf：字段号 + 线型 + 值（原样字节，不再解释）。
#[derive(Clone)]
struct Field {
    num: u32,
    wire: u8,
    data: Vec<u8>,
}

fn parse(mut bytes: &[u8]) -> Result<Vec<Field>, String> {
    let mut out = Vec::new();
    while !bytes.is_empty() {
        let (key, rest) = varint(bytes)?;
        let num = (key >> 3) as u32;
        let wire = (key & 7) as u8;
        let (data, rest) = match wire {
            0 => {
                let (value, rest) = varint(rest)?;
                (varint_bytes(value), rest)
            }
            1 => {
                if rest.len() < 8 {
                    return Err("字段长度不够".into());
                }
                (rest[..8].to_vec(), &rest[8..])
            }
            2 => {
                let (len, rest) = varint(rest)?;
                let len = len as usize;
                if rest.len() < len {
                    return Err("字段长度不够".into());
                }
                (rest[..len].to_vec(), &rest[len..])
            }
            5 => {
                if rest.len() < 4 {
                    return Err("字段长度不够".into());
                }
                (rest[..4].to_vec(), &rest[4..])
            }
            other => return Err(format!("不认识的线型 {other}")),
        };
        if num == 0 {
            return Err("字段号是 0".into());
        }
        out.push(Field { num, wire, data });
        bytes = rest;
    }
    Ok(out)
}

fn encode(fields: &[Field]) -> Vec<u8> {
    let mut out = Vec::new();
    for item in fields {
        out.extend_from_slice(&varint_bytes(
            u64::from(item.num) << 3 | u64::from(item.wire),
        ));
        // 线型 2 的长度前缀由 `data` 的长度现算：`data` 里存的一律是裸内容，
        // 换过值的字段长度会变，前缀必须跟着变
        if item.wire == 2 {
            out.extend_from_slice(&varint_bytes(item.data.len() as u64));
        }
        out.extend_from_slice(&item.data);
    }
    out
}

fn field(fields: &[Field], num: u32) -> Option<&Field> {
    fields.iter().find(|item| item.num == num)
}

/// 写一个 varint 字段：有就顶掉原来的值，没有就追加在末尾。
fn set_varint(fields: &mut Vec<Field>, num: u32, value: u64) {
    let data = varint_bytes(value);
    match fields.iter_mut().find(|item| item.num == num) {
        Some(item) => {
            item.wire = 0;
            item.data = data;
        }
        None => fields.push(Field { num, wire: 0, data }),
    }
}

/// 写一个长度前缀字段（子消息、字符串、字节流都用它）。
fn set_bytes(fields: &mut Vec<Field>, num: u32, value: &[u8]) {
    match fields.iter_mut().find(|item| item.num == num) {
        Some(item) => {
            item.wire = 2;
            item.data = value.to_vec();
        }
        None => fields.push(Field {
            num,
            wire: 2,
            data: value.to_vec(),
        }),
    }
}

fn drop_field(fields: &mut Vec<Field>, num: u32) {
    fields.retain(|item| item.num != num);
}

fn varint(bytes: &[u8]) -> Result<(u64, &[u8]), String> {
    let mut value = 0u64;
    let mut shift = 0u32;
    for (index, byte) in bytes.iter().enumerate() {
        value |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Ok((value, &bytes[index + 1..]));
        }
        shift += 7;
        if shift >= 64 {
            return Err("varint 太长".into());
        }
    }
    Err("varint 被截断".into())
}

fn varint_bytes(mut value: u64) -> Vec<u8> {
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

fn gzip(bytes: &[u8]) -> Result<Vec<u8>, String> {
    // mtime 固定 0：同一份输入压出来的字节一样，便于对照与排错
    let mut out = Vec::new();
    let mut encoder = flate2::GzBuilder::new()
        .mtime(0)
        .write(&mut out, Compression::default());
    encoder.write_all(bytes).map_err(|err| err.to_string())?;
    encoder.finish().map_err(|err| err.to_string())?;
    Ok(out)
}

fn gunzip(bytes: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    GzDecoder::new(bytes)
        .read_to_end(&mut out)
        .map_err(|err| format!("正文解压失败: {err}"))?;
    Ok(out)
}
