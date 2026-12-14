use crate::model::{ContactId, Message, RecentContact, Uin};

/// 统一事件流。接管层负责产生，适配层负责消费。
///
/// 只收业务事件：登录结果、扫码这类状态变化走的是控制通路，不在这里。
#[derive(Debug, Clone)]
pub enum Event {
    /// 刚发生的一条消息：下游机器人该看见的就是它
    Message(Message),
    /// 一批历史消息，按时间升序（老的在前）。
    ///
    /// 与 `Message` 分开是有意的：历史不是「刚发生的事」，把它当新消息上报
    /// 会让机器人把陈年旧账再处理一遍。只有「补显示」的消费者（网页）关心它。
    History(Vec<Message>),
    /// 会话列表快照：置顶、未读、最后活跃时刻，网页的会话列表靠它排序。
    Recent(Vec<RecentContact>),
    Notice(Notice),
    Request(Request),
}

/// 系统提示（灰条）：撤回、成员变动、禁言、戳一戳、文件。
///
/// 这些在内核里都是某条「消息」上的 `grayTipElement`，形状千差万别，
/// 所以先按语义摊平成变体，适配层只管翻译。
#[derive(Debug, Clone)]
pub enum Notice {
    /// 群成员增加：`approve` 为真表示管理员直接放进来，否则是被邀请
    GroupIncrease {
        contact: ContactId,
        operator: Uin,
        user: Uin,
        approve: bool,
        time: i64,
    },
    /// 群成员减少
    GroupDecrease {
        contact: ContactId,
        operator: Uin,
        user: Uin,
        time: i64,
    },
    /// 管理员被设或被撤
    GroupAdmin {
        contact: ContactId,
        user: Uin,
        set: bool,
        time: i64,
    },
    /// 禁言与解禁：`duration` 为 0 就是解禁
    GroupBan {
        contact: ContactId,
        operator: Uin,
        user: Uin,
        duration: u32,
        time: i64,
    },
    /// 群撤回
    GroupRecall {
        contact: ContactId,
        operator: Uin,
        user: Uin,
        message_id: String,
        time: i64,
    },
    /// 私聊撤回
    FriendRecall {
        user: Uin,
        message_id: String,
        time: i64,
    },
    /// 戳一戳
    Poke {
        contact: ContactId,
        user: Uin,
        target: Uin,
        /// 灰条原文（号码占位）：「3774177076 戳了戳 2794902431」这样的
        /// 客户端文案，号码留给展示端换成昵称；系统消息里没有就为 `None`
        text: Option<String>,
        time: i64,
    },
    /// 通过好友验证
    FriendAdd { user: Uin, time: i64 },
    /// 离线文件
    OfflineFile {
        user: Uin,
        file: FileBrief,
        time: i64,
    },
}

/// 通知里带的文件摘要：只够看一眼，真要取文件另走动作。
#[derive(Debug, Clone)]
pub struct FileBrief {
    pub id: String,
    pub name: String,
    pub size: u64,
    pub url: Option<String>,
}

/// 加好友 / 入群请求。`flag` 是应答时要原样回传的凭据。
#[derive(Debug, Clone)]
pub enum Request {
    /// 入群请求：`invite` 为真表示邀请，否则是主动申请
    Group {
        contact: ContactId,
        user: Uin,
        invite: bool,
        comment: String,
        flag: String,
        time: i64,
    },
    /// 加好友请求
    Friend {
        user: Uin,
        comment: String,
        flag: String,
        time: i64,
    },
}
