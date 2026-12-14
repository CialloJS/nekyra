use crate::Result;
use crate::model::{
    Account, Contact, ContactId, Element, ForwardNode, Message, RecentContact, Sender, Uin,
};
use async_trait::async_trait;

/// 会话列表一次先要多少个。
///
/// 客户端的最近会话服务只有「最近 N 条」一个参数、没有翻页游标：想看得更早
/// 只能把数字加大重取整张表。所以先要一个不大不小的数（够填满一屏、启动也
/// 快），用户滚到底时再往上加。
pub const RECENT_PAGE: u32 = 100;

/// 会话列表一次最多要多少个。
///
/// 再往上加也换不来更多（客户端自己只留这么多），白白让内核把整张表重过一遍。
pub const RECENT_MAX: u32 = 2_000;

/// 登录页上的一个已存账号。
///
/// 这份列表只由客户端登录页维护：进了主界面它就是空的，所以「拿它判断是否
/// 已登录」是错的，只能拿来在登录页摆候选账号。
#[derive(Debug, Clone, serde::Serialize)]
pub struct LoginAccount {
    pub uin: Uin,
    pub nickname: String,
    /// 当前正登着的那个账号
    pub logged_in: bool,
    /// 客户端登录页勾了「自动登录」
    pub auto_login: bool,
}

/// 能力契约。任何接管方式（调试协议 / 独立协议 / 本地 IPC）只要实现它，
/// 上层的 OneBot、Milky、HTTP 管理接口就无需改动。
///
/// 方法名对齐 OneBot 的动作语义而不是客户端的方法名：客户端换方法名只改
/// 实现侧，协议层不用动。
#[async_trait]
pub trait QqntApi: Send + Sync {
    async fn login_info(&self) -> Result<Account>;

    /// 重新要一张登录二维码。
    ///
    /// 二维码内容不从这里回：客户端是异步把图推上来的，登录流程收到后
    /// 经控制通路交给网页，所以这里只表示「请求已发出」。
    async fn request_qr(&self) -> Result<()>;

    /// 登录列表：登录页记住的账号。
    ///
    /// 客户端进了主界面这份列表就是空的，别拿它判断在线状态。
    async fn accounts(&self) -> Result<Vec<LoginAccount>>;

    /// 用登录列表里的账号快速登录（免扫码）。
    async fn quick_login(&self, uin: Uin) -> Result<()>;

    /// 账号密码登录。
    ///
    /// 不是所有客户端版本都留着密码入口；内核没这个能力时返回明确的错误，
    /// 让登录页能告诉用户「改用扫码」而不是干等着。
    async fn password_login(&self, uin: Uin, password: &str) -> Result<()>;

    /// 勾选/取消某个账号的「自动登录」。
    async fn set_auto_login(&self, uin: Uin, enabled: bool) -> Result<()>;

    /// 退出登录，退回登录页。
    async fn logout(&self) -> Result<()>;

    async fn friend_list(&self) -> Result<Vec<Contact>>;

    async fn group_list(&self) -> Result<Vec<Contact>>;

    /// 收进「群助手」的群。
    ///
    /// 这类群客户端会从最近会话里摘走，会话快照里根本不会有，只能按群列表的
    /// 消息设置（`cmdUinMsgMask == 3`）反查。
    async fn assistant_groups(&self) -> Result<Vec<Contact>>;

    async fn group_members(&self, group: Uin) -> Result<Vec<Sender>>;

    async fn send(&self, contact: ContactId, elements: Vec<Element>) -> Result<String>;

    async fn recall(&self, message_id: &str) -> Result<()>;

    /// 按消息 id 取一条消息（`get_msg`）。取不到时给 `None`。
    ///
    /// 只认得「自己发过或收过」的消息：客户端按消息 id 取内容必须同时给会话，
    /// 而 OneBot 的 `get_msg` 只有 id，所以会话从最近消息表里反查。
    async fn message(&self, message_id: &str) -> Result<Option<Message>>;

    /// 合并转发的内容（`get_forward_msg`）：`id` 是转发段的资源 id。
    async fn forward_nodes(&self, id: &str) -> Result<Vec<ForwardNode>>;

    /// 会话列表：客户端记着的「最近联系过」。
    ///
    /// 网页的置顶、未读、会话排序都只在这里有。取不到就返回空列表的调用方
    /// 应当降级成「按本地攒下的消息排」。
    ///
    /// `count` 是「最近多少个会话」：内核这个接口只有数量一个参数、没有游标，
    /// 想看到更早的会话只能把数字加大重取一遍（返回的是从头开始的整张表）。
    async fn recent_contacts(&self, count: u32) -> Result<Vec<RecentContact>>;

    /// 置顶 / 取消置顶一个会话。
    async fn set_top(&self, contact: ContactId, top: bool) -> Result<()>;

    /// 按会话拉历史消息，返回按时间升序（老的在前）。
    ///
    /// `before` 给某条消息 id 时取它之前的那一批（往上翻更早的）；给 `None`
    /// 取最新的那一批。`count` 是这一批的条数。
    async fn history(
        &self,
        contact: ContactId,
        before: Option<&str>,
        count: u32,
    ) -> Result<Vec<Message>>;

    /// 按会话内序号（OneBot 的 `message_seq`）往前翻一批历史。
    ///
    /// 语义同 `history` 的 `before`：以这条序号的消息为界，取它更早的那一批。
    /// 序号换不出消息 id 时报错，而不是退回「取最新」——退回去会让调用方
    /// 以为已经翻到最老。
    async fn history_by_seq(
        &self,
        contact: ContactId,
        seq: i64,
        count: u32,
    ) -> Result<Vec<Message>>;

    /// 发送合并转发（`send_group_forward_msg` / `send_private_forward_msg`）。
    async fn send_forward(&self, contact: ContactId, nodes: Vec<ForwardNode>) -> Result<String>;

    /// 陌生人资料（`get_stranger_info`）。字段随客户端版本变，原样给出去由协议层挑。
    async fn stranger(&self, user: Uin) -> Result<serde_json::Value>;

    /// 群详情（`get_group_info`）。字段随客户端版本变，原样给出去由协议层挑。
    async fn group_detail(&self, group: Uin) -> Result<serde_json::Value>;

    /// 单个群成员（`get_group_member_info`）。
    async fn member_info(&self, group: Uin, user: Uin) -> Result<Sender>;

    /// 单人禁言（`set_group_ban`）：`duration` 秒，0 表示解除。
    async fn set_group_ban(&self, group: Uin, user: Uin, duration: u32) -> Result<()>;

    /// 全员禁言（`set_group_whole_ban`）。
    async fn set_group_whole_ban(&self, group: Uin, enable: bool) -> Result<()>;

    /// 踢人（`set_group_kick`）：`reject` 是「拒绝此人再次加群」。
    async fn set_group_kick(&self, group: Uin, user: Uin, reject: bool) -> Result<()>;

    /// 群名片（`set_group_card`）。
    async fn set_group_card(&self, group: Uin, user: Uin, card: &str) -> Result<()>;

    /// 群名（`set_group_name`）。
    async fn set_group_name(&self, group: Uin, name: &str) -> Result<()>;

    /// 退群（`set_group_leave`）：`dismiss` 解散，仅群主可用。
    async fn leave_group(&self, group: Uin, dismiss: bool) -> Result<()>;

    /// 设/取消管理员（`set_group_admin`）。
    async fn set_group_admin(&self, group: Uin, user: Uin, enable: bool) -> Result<()>;

    /// 群头像（`set_group_portrait`）：`file` 是本地路径。
    async fn set_group_portrait(&self, group: Uin, file: &str) -> Result<()>;

    /// 群精华消息（`get_essence_msg_list`）：返回 `(消息, msgRandom)`。
    ///
    /// `msgRandom` 是内核定位精华要用的随机数，NapCat 的响应里有 `msg_random`，
    /// 协议层直接带出去。
    async fn essence_list(&self, group: Uin) -> Result<Vec<(Message, i64)>>;

    /// 设为精华（`set_essence_msg`）。
    async fn set_essence(&self, message_id: &str) -> Result<()>;

    /// 移除精华（`delete_essence_msg`）。
    async fn delete_essence(&self, message_id: &str) -> Result<()>;

    /// 群根目录文件（`get_group_root_files`）：原样回执，字段由协议层挑。
    async fn group_root_files(&self, group: Uin, count: u32) -> Result<serde_json::Value>;

    /// 群某文件夹下的文件（`get_group_files_by_folder`）。
    async fn group_files(&self, group: Uin, folder: &str, count: u32) -> Result<serde_json::Value>;

    /// 群文件系统信息（`get_group_file_system_info`）。
    async fn group_file_system(&self, group: Uin) -> Result<serde_json::Value>;

    /// 删群文件（`delete_group_file`）。
    async fn delete_group_file(&self, group: Uin, file_id: &str) -> Result<serde_json::Value>;

    /// 建群文件夹（`create_group_file_folder`）。
    async fn create_group_folder(&self, group: Uin, name: &str) -> Result<serde_json::Value>;

    /// 资料点赞（`send_like`）。
    async fn send_like(&self, user: Uin, count: u32) -> Result<()>;

    /// 戳一戳（`send_poke` / `group_poke` / `friend_poke`）。
    ///
    /// 客户端没有对应的消息元素，戳一戳是单独一条接口；群聊时 `contact.peer`
    /// 是群号，私聊时就是对方号码。
    async fn poke(&self, contact: ContactId, user: Uin) -> Result<()>;

    /// 好友备注（`set_friend_remark`）。
    async fn set_friend_remark(&self, user: Uin, remark: &str) -> Result<()>;

    /// 应答好友申请（`set_friend_add_request`）：`flag` 是申请事件里的凭据。
    async fn answer_friend_request(&self, flag: &str, accept: bool, remark: &str) -> Result<()>;

    /// 应答入群请求（`set_group_add_request`）。
    async fn answer_group_request(&self, flag: &str, approve: bool, reason: &str) -> Result<()>;

    /// 消息表情表态（`set_msg_emoji_like`）：`set` 为假表示取消。
    async fn set_emoji_like(&self, message_id: &str, emoji_id: &str, set: bool) -> Result<()>;

    /// 修改自身资料（`set_qq_profile`）：空串表示该项不改。
    async fn set_profile(&self, nickname: &str, personal_note: &str, sex: &str) -> Result<()>;

    /// 修改头像（`set_qq_avatar`）：`file` 是本地路径。
    async fn set_avatar(&self, file: &str) -> Result<()>;

    /// 在线客户端（`get_online_clients`）。
    async fn online_clients(&self) -> Result<serde_json::Value>;

    /// 删除好友（`delete_friend`）。
    async fn delete_friend(&self, user: Uin) -> Result<()>;

    /// 把文件下载到本地（`download_file`）：`url` 是直链，返回落盘路径。
    async fn download_file(&self, url: &str, name: &str) -> Result<String>;

    /// 网页 Cookie（`get_cookies`）。
    async fn cookies(&self, domain: &str) -> Result<serde_json::Value>;

    /// bkn（`get_csrf_token`）。
    async fn csrf_token(&self, domain: &str) -> Result<i64>;

    /// 内核通道当前是否连着。
    ///
    /// 「客户端还在不在跑」不能只看进程：桥上有客户端接上才算连着。控制台
    /// 总览要显示这条实时状态，而只有实现侧知道桥的情况。
    async fn connected(&self) -> bool;

    /// 原始动作透传：适配层尚未建模的能力先走这里，便于渐进补齐。
    async fn raw(&self, action: &str, params: serde_json::Value) -> Result<serde_json::Value>;
}
