use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use serde_json::{Value, json};
use tokio::sync::broadcast;

use crate::bridge::Channel;
use crate::forge;
use crate::media;
use crate::names;
use nekyra_core::{
    Account, Contact, ContactId, Element, Error, ForwardNode, LoginAccount, Message, QqntApi,
    RECENT_MAX, RecentContact, Result, Scene, Sender, Uin, flag, int, text, text_or_none,
};

/// 记住多少条最近的消息。撤回必须带上会话，而 OneBot 的 `delete_msg` 只给
/// `message_id`，所以发出与收到的消息都要留一份去向。
const RECENT_LIMIT: usize = 512;

/// 记多少个「会话内序号 → 消息 id」。翻页一般只回退几屏，留够最近几千条
/// 就能覆盖；再多也没意义，更早的翻页会退到直接按序号问内核。
const SEQ_LIMIT: usize = 4096;

/// 问「我是谁」最多等多久。登录页上没有会话，客户端不会推这份资料，
/// 不给上限就会一直挂到桥的 30 秒超时上。
const SELF_UIN_TIMEOUT: Duration = Duration::from_secs(3);

/// 抽视频封面时给客户端的尺寸上限。
///
/// 给得足够大：客户端只会缩、不会放，出来的一帧就是视频原始分辨率，
/// 量它的宽高就等于视频宽高。
const THUMB_LIMIT: u32 = 99999;

/// 抽视频封面要带的服务名：`createThumbnailImage` 的第一个参数。
///
/// 会话 id 平时是 `nt_1`（见 `deploy::roots`）；实测内核不校验这个值，
/// 给个常规的就行。
const THUMB_SERVICE: &str = "nt_1";

/// 号码问出来之后多久之内不再问：轮询很密，而号码不会变。
const SELF_UIN_TTL: Duration = Duration::from_secs(30);

/// 客户端自己的分配函数在 `wrapper.node` 里的偏移（9.9.38-55398）。
///
/// 换请求体要换一整块长度不同的内存，得用客户端的分配器分配：跨 CRT 的堆
/// 互相 free 会当场崩，所以装钩子时必须把地址一起交过去。
const ALLOC_RVA: &str = "0x24c0";

/// 把统一能力契约翻译成客户端的原生调用。
///
/// 桥只给「按路径调用」与「挂监听」两个原语，动作语义全在这里收口：
/// 客户端换方法名，只需要改这个文件，脚本不用动。
pub struct Driver {
    channel: Arc<Channel>,
    /// 最近的消息 id → 会话，撤回时反查用
    recent: Mutex<VecDeque<(String, ContactId)>>,
    /// 合并转发的资源 id → (会话, 消息 id)：`get_forward_msg` 只给 resId，
    /// 而客户端拉转发内容要 resId 配着那条消息一起才认，收到时就记一笔。
    forwards: Mutex<VecDeque<(String, ContactId, String)>>,
    /// 我们改写过的合并转发：(消息 id 或资源 id) → 当初写进去的节点。
    ///
    /// 服务端只认号码、uid 留给它自己补，存下来的是「占位身份」——问内核要回来的
    /// 号码和昵称都不是我们写的。下游要的却是自己写的那份，所以得自己记着。
    custom: Mutex<VecDeque<(String, Vec<ForwardNode>)>>,
    /// 好友 uin → 内核 uid。私聊的 peerUid 要的是 uid，不是号码。
    peers: Mutex<HashMap<Uin, String>>,
    /// (会话, 会话内序号) → 消息 id。
    ///
    /// OneBot 的 `message_seq` 是整数序号，而内核翻页要的是 msgId；见到的每条
    /// 消息都记一笔，翻页时就能把序号换回 id。序号只在会话内唯一，所以键要带
    /// 上会话。
    seqs: Mutex<VecDeque<(ContactId, i64, String)>>,
    /// 最近一次消息活动的毫秒时刻：挂上监听或收到消息时刷新
    activity: AtomicI64,
    /// 我们拉起的那个客户端：(可执行文件, 数据目录)。
    /// 退出登录要把它的进程请退，否则它只会断网停在「连接中」，永远不回登录页。
    client: Mutex<Option<(PathBuf, PathBuf)>>,
    /// 刚点过退出登录：会话巡检直接按「没人在线」处理，不必等桥断够久。
    logged_out: AtomicBool,
    /// 退出登录后的第一次等待登录不自动登：用户点了退出就是想自己扫码。
    skip_auto: AtomicBool,
    /// 退出登录时被我们关掉自动登录的账号：重新登录成功后要恢复回去。
    auto_restore: Mutex<Vec<Uin>>,
    /// 取会话列表失败的诊断已经跑过：它很啰嗦，只打一次。
    probed: AtomicBool,
    /// 上次问出的自己的号码，以及问到它的时刻。
    ///
    /// `current()` 会被轮询得很密，而号码不会变：一小段时间内直接用记下的
    /// 那份，免得每轮都让客户端把资料推一遍。
    self_uin: Mutex<Option<(Uin, Instant)>>,
}

/// 登录列表里的一条账号记录。
#[derive(Debug, Clone)]
pub struct AccountEntry {
    pub uin: Uin,
    pub nickname: String,
    pub uid: String,
    /// 这条就是当前登录着的账号
    pub logged_in: bool,
    pub auto_login: bool,
}

impl Driver {
    pub fn new(channel: Arc<Channel>) -> Self {
        Self {
            channel,
            recent: Mutex::new(VecDeque::new()),
            forwards: Mutex::new(VecDeque::new()),
            custom: Mutex::new(VecDeque::new()),
            peers: Mutex::new(HashMap::new()),
            seqs: Mutex::new(VecDeque::new()),
            activity: AtomicI64::new(0),
            client: Mutex::new(None),
            logged_out: AtomicBool::new(false),
            skip_auto: AtomicBool::new(false),
            auto_restore: Mutex::new(Vec::new()),
            probed: AtomicBool::new(false),
            self_uin: Mutex::new(None),
        }
    }

    /// 取走「这一轮不要自动登录」的标记：只生效一次。
    pub fn take_skip_auto(&self) -> bool {
        self.skip_auto.swap(false, Ordering::SeqCst)
    }

    /// 记下我们拉起的那个客户端：退出登录时要靠它把进程请退。
    pub fn set_client(&self, exe: PathBuf, instance: PathBuf) {
        *self.client.lock().unwrap() = Some((exe, instance));
    }

    /// 重新登进来了：撤掉「刚退出登录」的标记，会话巡检恢复正常。
    pub fn clear_logout(&self) {
        self.logged_out.store(false, Ordering::SeqCst);
    }

    /// 内核认的 peerUid：群聊是群号，私聊是好友 uid（`u_xxx`）。
    ///
    /// uid 只从好友名单里来，而 OneBot 可能直接发私聊、没拉过名单，
    /// 所以缺映射时先补拉一次，别拿号码硬当 uid——那样内核会一直不回话。
    async fn peer_of(&self, contact: ContactId) -> Result<String> {
        if contact.scene == Scene::Group {
            return Ok(contact.peer.to_string());
        }
        if let Some(uid) = self.peers.lock().unwrap().get(&contact.peer).cloned() {
            return Ok(uid);
        }
        self.refresh_friends().await?;
        self.peers
            .lock()
            .unwrap()
            .get(&contact.peer)
            .cloned()
            .ok_or_else(|| Error::Protocol(format!("{} 不在好友列表里，取不到 uid", contact.peer)))
    }

    /// 拉一次好友名单，顺带刷新 uin → uid。
    async fn refresh_friends(&self) -> Result<Vec<Contact>> {
        let data = self
            .fetch(json!({
                "root": "session",
                "path": ["getBuddyService"],
                "attach": "addKernelBuddyListener",
                "event": "onBuddyListChange",
                "trigger": "getBuddyList",
                "args": [true],
            }))
            .await?;
        let (list, peers) = friends(&data);
        self.peers.lock().unwrap().extend(peers);
        Ok(list)
    }

    /// 记一条消息的去向，供撤回时反查会话。
    pub fn remember(&self, message_id: &str, contact: ContactId) {
        self.record(message_id, contact);
        self.activity.store(now_ms(), Ordering::Relaxed);
    }

    /// 只记去向、不算「有新消息」。
    ///
    /// 拉历史时用这个：那些消息早就是旧的，不能拿来证明监听还活着。
    pub fn remember_quiet(&self, message_id: &str, contact: ContactId) {
        self.record(message_id, contact);
    }

    fn record(&self, message_id: &str, contact: ContactId) {
        let mut list = self.recent.lock().unwrap();
        if list.len() >= RECENT_LIMIT {
            list.pop_front();
        }
        list.push_back((message_id.to_string(), contact));
    }

    /// 记一次消息活动：挂上监听时也调一下，免得刚挂就判成「久无消息」。
    pub fn touch(&self) {
        self.activity.store(now_ms(), Ordering::Relaxed);
    }

    /// 距上次消息活动多少毫秒；还没记过任何活动时给一个很大的数。
    pub fn idle_ms(&self) -> u64 {
        match self.activity.load(Ordering::Relaxed) {
            0 => u64::MAX,
            last => now_ms().saturating_sub(last) as u64,
        }
    }

    /// 这条消息是否已经收过：重挂监听后同一份回调会到好几遍，只该发一份。
    pub fn seen(&self, message_id: &str) -> bool {
        self.locate(message_id).is_some()
    }

    /// 反查消息属于哪个会话。
    fn locate(&self, message_id: &str) -> Option<ContactId> {
        let list = self.recent.lock().unwrap();
        list.iter()
            .rev()
            .find(|(id, _)| id == message_id)
            .map(|(_, contact)| *contact)
    }

    /// 记一笔「会话内序号 → 消息 id」。
    ///
    /// 实时消息与从库里拉出来的历史都记：OneBot 那边翻页时只回传 `message_seq`，
    /// 而内核要的是 msgId，中间这一跳全靠这张表。序号为 0 的（有些记录不带）
    /// 不记，免得把「没有序号」糊成同一个键。
    pub fn remember_seq(&self, contact: ContactId, seq: i64, message_id: &str) {
        if seq == 0 || message_id.is_empty() {
            return;
        }
        let mut list = self.seqs.lock().unwrap();
        if list.len() >= SEQ_LIMIT {
            list.pop_front();
        }
        list.push_back((contact, seq, message_id.to_string()));
    }

    /// 会话内序号 → 消息 id。
    fn msg_id_of(&self, contact: ContactId, seq: i64) -> Option<String> {
        let list = self.seqs.lock().unwrap();
        list.iter()
            .rev()
            .find(|(seen, number, _)| *seen == contact && *number == seq)
            .map(|(_, _, id)| id.clone())
    }

    /// 记一条合并转发的去向：资源 id 只有配着所在消息才拉得动内容。
    pub fn remember_forward(&self, res_id: &str, contact: ContactId, message_id: &str) {
        let mut list = self.forwards.lock().unwrap();
        if list.len() >= RECENT_LIMIT {
            list.pop_front();
        }
        list.push_back((res_id.to_string(), contact, message_id.to_string()));
    }

    /// 反查合并转发资源属于哪条消息。
    fn forward_of(&self, res_id: &str) -> Option<(ContactId, String)> {
        let list = self.forwards.lock().unwrap();
        list.iter()
            .rev()
            .find(|(id, _, _)| id == res_id)
            .map(|(_, contact, message_id)| (*contact, message_id.clone()))
    }

    /// 桥是否活着。
    pub async fn ping(&self) -> Result<Value> {
        self.channel.request("ping", json!({})).await
    }

    /// 在客户端里按路径调用：`call("session", &["getMsgService","sendMsg"], args)`。
    pub async fn call(&self, root: &str, path: &[&str], args: Value) -> Result<Value> {
        self.channel
            .request("call", json!({ "root": root, "path": path, "args": args }))
            .await
    }

    /// 量一张本地图片的宽高：交给客户端自己的解码器，不手写文件头解析。
    ///
    /// 客户端本来就要按这张图排版、做缩略图，它认出来的尺寸才是「客户端眼里的尺寸」；
    /// 自己读文件头既要在各种容器变体上兜底，又和客户端可能不一致。量不出来（客户端
    /// 解不开、桥不通）就给 0×0：宽高只是排版提示，不该拖垮整条消息的发送。
    pub async fn image_size(&self, path: &Path) -> (u32, u32) {
        let raw = match self
            .channel
            .request("image", json!({ "path": path.to_string_lossy() }))
            .await
        {
            Ok(raw) => raw,
            Err(error) => {
                tracing::debug!(error = %error, "客户端量不出图片尺寸");
                return (0, 0);
            }
        };
        let width = raw.get("width").and_then(Value::as_u64).unwrap_or(0);
        let height = raw.get("height").and_then(Value::as_u64).unwrap_or(0);
        (width as u32, height as u32)
    }

    /// 在客户端里挂监听：回调里出现的每个 `on*` 都以事件推回宿主。
    pub async fn listen(
        &self,
        root: &str,
        path: &[&str],
        attach: &str,
        events: &[&str],
    ) -> Result<Value> {
        self.channel
            .request(
                "listen",
                json!({ "root": root, "path": path, "attach": attach, "events": events }),
            )
            .await
    }

    /// 挂监听再触发取数：回调里第一次推上来的数据就是结果。
    ///
    /// `params` 原样透传：`{root,path,attach,event,trigger,args}`。
    pub async fn fetch(&self, params: Value) -> Result<Value> {
        self.channel.request("fetch", params).await
    }

    /// 一批 uid → 号码。内核回的是 Map，桥把它摊成 `[[uid, 号码], …]`。
    ///
    /// 换算在群服务上（`getUinByUids` 不在好友服务里）。
    pub async fn uins_of(&self, uids: &[String]) -> Result<Vec<(String, i64)>> {
        let raw = self
            .call(
                "session",
                &["getGroupService", "getUinByUids"],
                json!([uids]),
            )
            .await?;
        let code = raw.get("errCode").and_then(Value::as_i64).unwrap_or(0);
        // 4 = 查无此人：陌生人发来的申请换不出号码，不是故障
        if code == 4 {
            return Ok(Vec::new());
        }
        if code != 0 {
            let err = text(raw.get("errMsg"));
            return Err(Error::Qqnt(format!("uid 换号码失败: errCode={code} {err}")));
        }
        Ok(uin_pairs(raw.get("uins").unwrap_or(&raw)))
    }

    /// 消息监听。会话要等登录后才建，建好之前会失败，由调用侧重试。
    ///
    /// 系统消息与离线文件也挂在同一个监听上：桥按「服务」去重，同一个服务
    /// 挂两次会把前一个顶掉，所以这几类只能一次挂齐。
    pub async fn listen_messages(&self) -> Result<Value> {
        self.listen(
            "session",
            &["getMsgService"],
            "addKernelMsgListener",
            &[
                "onRecvMsg",
                "onRecvActiveMsg",
                "onRecvSysMsg",
                "onRecvOfflineFileMsg",
            ],
        )
        .await
    }

    /// 群通知监听：入群邀请与申请。
    pub async fn listen_group(&self) -> Result<Value> {
        self.listen(
            "session",
            &["getGroupService"],
            "addKernelGroupListener",
            &["onGroupNotifiesUpdated", "onGroupSingleScreenNotifies"],
        )
        .await
    }

    /// 好友申请监听。
    pub async fn listen_buddy(&self) -> Result<Value> {
        self.listen(
            "session",
            &["getBuddyService"],
            "addKernelBuddyListener",
            &["onBuddyReqChange", "onBuddyAdded"],
        )
        .await
    }

    /// 登录监听：扫码、登录结果这类状态变化推回宿主。
    pub async fn listen_login(&self) -> Result<Value> {
        self.listen(
            "login",
            &[],
            "addKernelLoginListener",
            &[
                "onQRCodeGetPicture",
                "onLoginSucceed",
                "onLoginFailed",
                "onKickoff",
            ],
        )
        .await
    }

    /// 请求一张登录二维码：图片与二维码内容都会经 `onQRCodeGetPicture` 推回来。
    pub async fn request_qr(&self) -> Result<Value> {
        self.call("login", &["getQRCodePicture"], json!([])).await
    }

    /// 用登录列表里的账号快速登录。
    ///
    /// 内核要 uin 与 uid 两个字符串，少给或给错都只回一个通用失败，
    /// 所以这里原样带上登录列表里的两份标识。
    pub async fn quick_login(&self, entry: &AccountEntry) -> Result<Value> {
        // 内核这个方法只收一个参数（uin），多带 uid 会被断言直接拒掉：
        // `quickLoginWithUin needs 1 arguments`。uid 只在别处换 peerUid 时用。
        self.call(
            "login",
            &["quickLoginWithUin"],
            json!([entry.uin.to_string()]),
        )
        .await
    }

    /// 问客户端「我是谁」。
    ///
    /// `getSelfStatus` 本身只回 `{result:0}`，资料是 `onSelfStatusChanged`
    /// 推回来的：uin、uid、在线端都在里面。所以只能挂上监听再触发。
    async fn self_status(&self) -> Result<Value> {
        self.fetch(json!({
            "root": "session",
            "path": ["getProfileService"],
            "attach": "addKernelProfileListener",
            "event": "onSelfStatusChanged",
            "trigger": "getSelfStatus",
            "args": [],
        }))
        .await
    }

    /// 记下的自己的号码还没过期就用它。
    fn cached_uin(&self) -> Option<Uin> {
        match *self.self_uin.lock().unwrap() {
            Some((uin, at)) if at.elapsed() < SELF_UIN_TTL => Some(uin),
            _ => None,
        }
    }

    /// 当前在线的账号。
    ///
    /// 三个入口，依次兜底：会话自报（`getProfileService.getSelfStatus` 触发、
    /// `onSelfStatusChanged` 推回来的资料里带着 uin）；账号目录名
    /// `…/Tencent Files/<uin>/nt_qq/nt_db`——这只在 Windows 上成立，Linux 的
    /// 目录名是一串哈希，号码不在里面；最后是登录列表，它留着当前账号的
    /// 号码、昵称和 `isUserLogin`。登录页上前两条都报不出号码，所以
    /// 「报出非零 uin」就是已登录的判据。
    ///
    /// 每一条都只当作「问一次」：某条问不通（方法名对不上、参数个数不对、
    /// 对象还是空壳）就记一笔接着问下一条，绝不因此整体失败。踩过的坑：
    /// 客户端明明登在主界面，`getAccountPath` 一报错就把整个判断带崩，上层
    /// 于是当成「没人在线」，白白把已经登录的客户端推回扫码页。
    pub async fn current(&self) -> Result<Option<Account>> {
        // 刚点过退出登录：客户端已经被请退，不必再去问桥 —— 问了只会等到超时，
        // 让上层以为「桥出故障」，白白多转几十秒才回登录页。
        if self.logged_out.load(Ordering::SeqCst) {
            return Ok(None);
        }
        // 一路问不通时留最后一条错误：桥是死是活要靠它区分
        let mut trouble: Option<Error> = None;

        // 一、会话自报号码。`getProfileService.getSelfStatus` 是触发型的：调用
        // 本身只回 `{result:0}`，真正的资料由 `onSelfStatusChanged` 推回来，
        // 所以这里「挂监听 + 触发 + 取回调」一气问完（`fetch` 干的就是这件事）。
        // 登录页上没有会话，这一问会直接报错，那不算桥坏了，交给后面两条路去判。
        let mut uin = self.cached_uin().unwrap_or(0);
        if uin == 0 {
            match tokio::time::timeout(SELF_UIN_TIMEOUT, self.self_status()).await {
                Ok(Ok(raw)) => {
                    uin = int(raw.get("uin")).unwrap_or(0);
                    if uin > 0 {
                        tracing::debug!(uin, "会话报的自己的号码");
                        *self.self_uin.lock().unwrap() = Some((uin, Instant::now()));
                    } else {
                        tracing::debug!(raw = %raw, "自己的资料里没有 uin");
                    }
                }
                Ok(Err(err)) => tracing::debug!(%err, "问不到自己的资料"),
                // 客户端在登录页上不会推这份资料：等不到就当没人在线，接着问下一条
                Err(_) => tracing::debug!("自己的资料没回话"),
            }
        }

        // 二、账号目录名里的号码（参数个数各版本不一，两种都试）
        if uin == 0 {
            for args in [json!([1]), json!([])] {
                match self.call("session", &["getAccountPath"], args).await {
                    Ok(raw) => {
                        let path = text(Some(&raw));
                        tracing::debug!(path, "账号目录");
                        uin = path_uin(&path).unwrap_or(0);
                        if uin > 0 {
                            break;
                        }
                    }
                    Err(err) => {
                        tracing::debug!(%err, "问不到账号目录");
                        trouble = Some(err);
                    }
                }
            }
        }

        // 三、登录列表里的 `isUserLogin`
        if uin == 0 {
            match self.accounts().await {
                Ok(list) => {
                    if let Some(entry) = list.iter().find(|entry| entry.logged_in) {
                        tracing::debug!(uin = entry.uin, "登录列表说这个账号正登着");
                        uin = entry.uin;
                    }
                }
                Err(err) => {
                    tracing::debug!(%err, "登录列表也问不到");
                    trouble = Some(err);
                }
            }
        }

        if uin > 0 {
            // 戳一戳这类成对载荷要靠「自己是谁」定会话，登录时记一笔
            names::set_self(uin);
            return Ok(Some(Account {
                uin,
                nickname: String::new(),
            }));
        }

        // 一条都没报出号码：问的过程中出过错就当作「问不通」（桥可能断了），
        // 不能报「没人在线」——那会让上层把正在用的客户端推回扫码页
        match trouble {
            Some(err) => Err(err),
            None => {
                tracing::debug!("三条路都没报出 uin，按未登录处理");
                Ok(None)
            }
        }
    }

    /// 退出登录：客户端退回登录页。
    ///
    /// 光结束进程不算退出 —— 账号态还在，下次起来仍是同一个人，所以先让客户端
    /// 自己清账号态。这里优先用 `session.logout`（客户端自己的「退出登录」，
    /// 会把本地那份自动登录标记一起清掉）；它不可用时退回 `logoutForAppExit`，
    /// 但那个只断网不清标记，重启后开了自动登录的账号会自己登回去。
    /// 无论走哪条，最后都把进程请退一次：只断网的话界面会停在「连接中」。
    pub async fn logout(&self) -> Result<()> {
        // 当前账号必须在置标记之前取：`current()` 见标记就短路，之后就拿不到了。
        // 也不能用 `accounts()` —— 登录页那份列表在主界面时是空的，而退出登录
        // 恰恰发生在主界面，靠它一个账号都读不到（踩过这个坑）。
        let me = self.current().await.ok().flatten();

        // 会话巡检立刻按「没人在线」处理，不必等桥断够久
        self.logged_out.store(true, Ordering::SeqCst);
        // 记下的号码也作废：换个账号登回来时不能还报着上一个人
        *self.self_uin.lock().unwrap() = None;
        // 用户点了退出就是想自己扫码，这一轮别再自动登
        self.skip_auto.store(true, Ordering::SeqCst);

        // 先把客户端那份自动登录关掉：客户端重启后会按这个开关把账号自己登回去，
        // 我们要的是停在扫码页。关掉的项记下来，等重新登录成功后恢复。
        match me {
            Some(account) => match self.set_auto_login(account.uin, false).await {
                Ok(()) => {
                    tracing::info!(uin = account.uin, "已关闭自动登录，登录成功后恢复");
                    *self.auto_restore.lock().unwrap() = vec![account.uin];
                }
                Err(err) => tracing::warn!(uin = account.uin, %err, "关不掉自动登录"),
            },
            None => tracing::warn!("拿不到当前账号，自动登录关不掉"),
        }

        // 实测这版客户端的 `session`/`login` 上都没有 `logout`（报「logout 是空的」），
        // 只有 `logoutForAppExit`：它只断网、不清本地标记，界面会停在「连接中」，
        // 所以后面必须把进程请退、让上层重新拉起一个干净的实例。
        // 自动登录已经在上面关掉了，重启后不会自己登回去。
        let cleared = self
            .call("session", &["logoutForAppExit"], json!([]))
            .await
            .map(|_| ());

        let client = self.client.lock().unwrap().clone();
        if let Some((exe, instance)) = client {
            let pids = crate::deploy::instances(&exe, &instance);
            if pids.is_empty() {
                tracing::warn!("退出登录后没扫到客户端进程，可能已经自己退了");
            }
            for pid in pids {
                if crate::deploy::stop(pid) {
                    tracing::info!(pid, "客户端已结束，重新拉起后回到登录页");
                } else {
                    tracing::warn!(pid, "客户端关不掉，可能还停在「连接中」");
                }
            }
        }

        cleared
    }

    /// 登录列表。
    ///
    /// `getLoginList` 是异步接口，桥会等 Promise 兑现后再取 `LocalLoginInfoList`。
    /// 注意这份列表只记「登录页记住的账号」：客户端进了主界面它就是空的。
    pub async fn accounts(&self) -> Result<Vec<AccountEntry>> {
        let raw = self
            .call("login", &["getLoginList", "LocalLoginInfoList"], json!([]))
            .await?;
        let count = raw.as_array().map(Vec::len).unwrap_or(0);
        let mut list = Vec::with_capacity(count);
        for index in 0..count {
            let uin = int(self.list_field(index, "uin").await.as_ref()).unwrap_or(0);
            if uin == 0 {
                continue;
            }
            list.push(AccountEntry {
                uin,
                nickname: text(self.list_field(index, "nickName").await.as_ref()),
                uid: text(self.list_field(index, "uid").await.as_ref()),
                logged_in: flag(self.list_field(index, "isUserLogin").await.as_ref()),
                auto_login: flag(self.list_field(index, "isAutoLogin").await.as_ref()),
            });
        }
        Ok(list)
    }

    /// 开/关某个账号的自动登录。
    ///
    /// 内核没公开文档，方法名与参数形状各版本都不同（`wrapper.node` 里
    /// `setAutoLogin`、`setAutoLoginSwitch` 都存在，但号码收数字还是字符串、
    /// 挂在哪个服务对象上，只能试）。按可能性从高到低依次试，全失败就把
    /// 每次的错误原样带出来，别让人对着「失败了」三个字猜。
    pub async fn set_auto_login(&self, uin: Uin, on: bool) -> Result<()> {
        // 开关在 `setting` 服务上（`NodeIKernelSettingService::setAutoLoginSwitch`，
        // 断言写明只要 1 个参数），就是客户端 UI 里那个「自动登录」勾选。
        // 但这个服务没有静态入口，得从会话上取：
        // `NodeIQQNTWrapperSession::getSettingService`（0 个参数）。
        // 登录服务上的 `setAutoLogin` 是另一回事：调了返回成功，但启动行为不变。
        self.call(
            "session",
            &["getSettingService", "setAutoLoginSwitch"],
            json!([on]),
        )
        .await
        .map(|_| ())
        .map_err(|err| Error::Protocol(format!("设置自动登录开关失败 uin={uin} on={on}: {err}")))
    }

    /// 登录成功了：把退出登录时关掉的自动登录恢复回去。
    pub async fn restore_auto_login(&self) {
        let saved = std::mem::take(&mut *self.auto_restore.lock().unwrap());
        for uin in saved {
            match self.set_auto_login(uin, true).await {
                Ok(()) => tracing::info!(uin, "自动登录已恢复"),
                Err(err) => tracing::warn!(uin, %err, "恢复自动登录失败"),
            }
        }
    }

    /// 读异步接口里的一个字段：`call` 走到 Promise 会挂起，兑现后接着取这个字段。
    async fn field(&self, root: &str, path: &[&str], key: &str) -> Result<Value> {
        let mut full = path.to_vec();
        full.push(key);
        self.call(root, &full, json!([])).await
    }

    /// 读登录列表里第 `index` 条的一个字段。
    async fn list_field(&self, index: usize, key: &str) -> Option<Value> {
        let index = index.to_string();
        self.field(
            "login",
            &["getLoginList", "LocalLoginInfoList", &index],
            key,
        )
        .await
        .ok()
    }
}

impl Driver {
    /// 自定义发送者的发送：先让客户端组一次包、把请求体抓下来，按节点改写身份
    /// 并把信封改成真正的目标会话，再放回去让客户端直接往目标会话发第二遍。
    ///
    /// 实验结论（9.9.38-55398）：
    ///   * 目标信封是设备/私聊（chatType=1）时，服务端把每个节点都落成上传者
    ///     本人，responseHead 里写的号码、uid、昵称全部被顶掉——所以改写那一遍
    ///     必须带着群信封（chatType=3）上传，节点身份才被采纳；
    ///   * 卡片要 PC 端渲染必须 subMsgType=7，只有内核自己走转发流程发出的卡
    ///     才是；自己拼卡片发 sendMsg 会被拒（result=5）或落成 sub=0（手机能看、
    ///     PC 显示「暂不支持」）。第二遍直发目标会话正好两者都满足。
    ///
    /// 代价：捕获那一遍在「我的设备」里留一张暂存卡，和暂存节点共用一块地方。
    async fn send_forged(
        &self,
        contact: ContactId,
        peer: &str,
        infos: &[Value],
        nodes: &[ForwardNode],
        source: ContactId,
        source_peer: &str,
    ) -> Result<()> {
        let before = self
            .hook_status()
            .await?
            .get("hits")
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let staged = self
            .call(
                "session",
                &["getMsgService", "multiForwardMsgWithComment"],
                json!([
                    infos,
                    target(source, source_peer),
                    target(source, source_peer),
                    [],
                    {}
                ]),
            )
            .await?;
        result_ok("组装合并转发", &staged)?;
        let captured = self.hook_capture(before).await?;

        // 捕获那一遍是自己在「我的设备」里发的，所以包里第一个节点的 uid 就是自己的。
        // 实验结论：上传信封里的节点身份服务端一律按上传者归属——写别人的号码
        // +真 uid、假号码+编造 uid、抹掉 contentHead 引用全都落成自己。唯一被
        // 服务端接受过的改写是「号码=自己 + 昵称自定义」：节点统一落成自己的
        // 号码与 uid，昵称照写。
        // 捕获那一遍是自己在「我的设备」里发的，所以包里第一个节点的 uid 就是自己的。
        // 实验结论：服务端把上传体里的节点身份完全归属给上传者本人——自定义
        // 号码、昵称怎么声明都会被回查资料顶掉；这里照客户端方言把 uid 写回，
        // 自定义昵称照写但预期只在服务端不覆盖的角落（离线兜底）生效。
        let self_uid = forge::first_uid(&captured).unwrap_or_default();
        let who: Vec<forge::Who> = nodes
            .iter()
            .map(|node| forge::Who {
                nickname: node.nickname.clone(),
                uid: self_uid.clone(),
            })
            .collect();
        // 信封换成真正的目标会话：设备/私聊信封的上传，服务端不认节点身份
        let dest = match contact.scene {
            Scene::Group => forge::Dest::Group(contact.peer),
            Scene::Private => forge::Dest::Private(peer.to_string()),
        };
        let body = forge::rewrite(&captured, &who, &dest).map_err(Error::Protocol)?;
        tracing::debug!(
            nodes = who.len(),
            captured = captured.len(),
            forged = body.len(),
            "合并转发的请求体已改写"
        );

        // 放进去之后要立刻发：钩子换的是「下一次」看到的请求体，中间插进别的
        // 长消息就会换错。第二遍的 API 参数也指到目标会话：内核上传完拿到 resId
        // 会自己组卡片发过去，subMsgType=7。
        self.hook_set(&body).await?;
        let sent = self
            .call(
                "session",
                &["getMsgService", "multiForwardMsgWithComment"],
                json!([
                    infos,
                    target(source, source_peer),
                    target(contact, peer),
                    [],
                    {},
                ]),
            )
            .await;
        // 客户端是异步发的：`multiForwardMsgWithComment` 返回时字节往往还没被取走，
        // 所以盯「待替换」这一位，等它变成空才算真换上了。
        let mut taken = false;
        for _ in 0..20 {
            match self.hook_status().await {
                Ok(state) => {
                    let pending = state
                        .get("pending")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    if !pending {
                        taken = true;
                        break;
                    }
                }
                Err(_) => break,
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        // 无论成败都撤掉：留着的话下一次任意长消息都会被换成这条转发
        if self.hook_clear().await.unwrap_or(false) {
            taken = false;
        }
        let sent = sent?;
        if !taken {
            return Err(Error::Protocol(
                "改写后的请求体没被客户端取走，这条转发按原样发出去了".into(),
            ));
        }
        result_ok("上传改写后的合并转发", &sent)?;
        Ok(())
    }

    /// 进程内钩子的状态。
    async fn hook_status(&self) -> Result<Value> {
        self.channel
            .request("hook", json!({ "do": "status" }))
            .await
    }

    /// 钩子就绪了没有：没装就装一次（幂等），装不上就当没有。
    ///
    /// 装不上不是错误：非 Windows、客户端版本对不上都会这样，这时转发照发，
    /// 只是发送者会露成本账号真身。
    async fn hook_ready(&self) -> bool {
        match self.hook_status().await {
            Ok(state) => {
                if state.get("installed").and_then(Value::as_bool) == Some(true) {
                    return true;
                }
                // 诊断：把钩子看到的每次发送都落到这个目录（send.log 记 replaced 与
                // 长度，body_NNN.bin 是真实发出的请求体），排查改写是否真的生效
                let install = json!({
                    "do": "install",
                    "alloc": ALLOC_RVA,
                    "dump": "D:\\there\\Nekyra\\.tmp\\hookdump",
                });
                match self.channel.request("hook", install).await {
                    Ok(_) => true,
                    Err(err) => {
                        tracing::warn!(error = %err, "进程内钩子装不上，自定义发送者不生效");
                        false
                    }
                }
            }
            Err(err) => {
                tracing::debug!(error = %err, "钩子状态取不到，自定义发送者不生效");
                false
            }
        }
    }

    /// 取钩子刚看到的那份请求体：客户端组包是异步的，等一小会儿。
    async fn hook_capture(&self, since: u64) -> Result<Vec<u8>> {
        for _ in 0..20 {
            let state = self
                .channel
                .request("hook", json!({ "do": "last" }))
                .await?;
            let hits = state.get("hits").and_then(Value::as_u64).unwrap_or(0);
            let body: Vec<u8> = state
                .get("bytes")
                .and_then(Value::as_array)
                .map(|list| {
                    list.iter()
                        .filter_map(Value::as_u64)
                        .map(|byte| byte as u8)
                        .collect()
                })
                .unwrap_or_default();
            if hits > since && !body.is_empty() {
                return Ok(body);
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        Err(Error::Protocol("钩子没抓到这次组装的请求体".into()))
    }

    /// 把要替换的请求体交给钩子：客户端下一次发长消息时用的就是它。
    async fn hook_set(&self, body: &[u8]) -> Result<()> {
        self.channel
            .request("hook", json!({ "do": "payload", "bytes": body }))
            .await
            .map(|_| ())
    }

    /// 撤掉待替换的字节；返回「撤之前还有没有没被取走的」。
    async fn hook_clear(&self) -> Result<bool> {
        let state = self
            .channel
            .request("hook", json!({ "do": "clear" }))
            .await?;
        Ok(state
            .get("cleared")
            .and_then(Value::as_bool)
            .unwrap_or(false))
    }

    /// 记下这条转发里我们写进去的身份。
    ///
    /// 消息 id 和资源 id 都记：下游可能拿任何一个来问。
    fn remember_custom(&self, message_id: &str, res_id: &str, nodes: &[ForwardNode]) {
        let mut list = self.custom.lock().unwrap();
        for key in [message_id, res_id] {
            if list.len() >= RECENT_LIMIT {
                list.pop_front();
            }
            list.push_back((key.to_string(), nodes.to_vec()));
        }
    }

    /// 这条转发是不是我们自己写过身份的；是就把当初那份节点还回去。
    fn custom_of(&self, id: &str) -> Option<Vec<ForwardNode>> {
        let list = self.custom.lock().unwrap();
        list.iter()
            .rev()
            .find(|(key, _)| key == id)
            .map(|(_, nodes)| nodes.clone())
    }
}

#[async_trait]
impl QqntApi for Driver {
    async fn connected(&self) -> bool {
        // 桥连得上才是硬证据：断了它会自己重连
        self.channel.connected().await
    }

    async fn request_qr(&self) -> Result<()> {
        // 复用自带的取码动作；网页那侧只关心「请求发出去了」
        Driver::request_qr(self).await.map(|_| ())
    }

    async fn accounts(&self) -> Result<Vec<LoginAccount>> {
        Ok(Driver::accounts(self)
            .await?
            .into_iter()
            .map(|entry| LoginAccount {
                uin: entry.uin,
                nickname: entry.nickname,
                logged_in: entry.logged_in,
                auto_login: entry.auto_login,
            })
            .collect())
    }

    async fn quick_login(&self, uin: Uin) -> Result<()> {
        let entry = Driver::accounts(self)
            .await?
            .into_iter()
            .find(|entry| entry.uin == uin)
            .ok_or_else(|| Error::Protocol(format!("登录列表里没有 {uin}，请改用扫码")))?;
        Driver::quick_login(self, &entry).await.map(|_| ())
    }

    async fn password_login(&self, uin: Uin, password: &str) -> Result<()> {
        // 内核把登录入口收在 login 服务里，不同版本的方法名不一样。
        // 按可能性依次试；全都不认时把每条错误摊开说，方便定位版本差异。
        const CANDIDATES: &[&str] = &["signIn", "loginByPassword", "passwordLogin"];
        let mut tried = Vec::new();
        for method in CANDIDATES {
            match self
                .call("login", &[method], json!([uin.to_string(), password]))
                .await
            {
                Ok(_) => return Ok(()),
                Err(err) => tried.push(format!("{method}: {err}")),
            }
        }
        Err(Error::Protocol(format!(
            "这个客户端版本没有可用的密码登录接口（{}）",
            tried.join("；")
        )))
    }

    async fn set_auto_login(&self, uin: Uin, enabled: bool) -> Result<()> {
        // 内核这里是全局开关，只收一个布尔（`setAutoLogin needs 1 arguments`）：
        // 它作用于登录列表里当前选中的账号，所以 uin 不参与调用，只留着报错定位。
        self.call("login", &["setAutoLogin"], json!([enabled]))
            .await
            .map(|_| ())
            .map_err(|err| Error::Protocol(format!("内核不接受自动登录设置（账号 {uin}）: {err}")))
    }

    async fn logout(&self) -> Result<()> {
        Driver::logout(self).await
    }

    async fn login_info(&self) -> Result<Account> {
        // 在线就直接用会话报的身份，这份判断不依赖登录列表。
        // 问不通也别急着失败：登录列表里往往还留着号码
        if let Ok(Some(account)) = self.current().await {
            return Ok(account);
        }

        // 没在线再看登录列表里「正在用」的那条，都没有就退第一条
        let list = self.accounts().await?;
        let current = list
            .iter()
            .find(|entry| entry.logged_in)
            .or_else(|| list.first())
            .ok_or_else(|| Error::Protocol("登录列表为空".into()))?;
        Ok(Account {
            uin: current.uin,
            nickname: current.nickname.clone(),
        })
    }

    async fn friend_list(&self) -> Result<Vec<Contact>> {
        self.refresh_friends().await
    }

    async fn group_list(&self) -> Result<Vec<Contact>> {
        let data = self
            .fetch(json!({
                "root": "session",
                "path": ["getGroupService"],
                "attach": "addKernelGroupListener",
                "event": "onGroupListUpdate",
                "trigger": "getGroupList",
                "args": [true],
            }))
            .await?;
        // 回调是 (changeType, groupList)，名单在第二段
        let list = data
            .get(1)
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or_default();
        Ok(list.iter().filter_map(group).collect())
    }

    /// 收进「群助手」的群。
    ///
    /// 客户端会把这类群从最近会话里摘走，快照里根本不会有（实测把会话列表
    /// 拉到顶也找不到），所以只能从群列表的消息设置反查：`cmdUinMsgMask == 3`
    /// 就是「收进群助手且不提醒」。
    async fn assistant_groups(&self) -> Result<Vec<Contact>> {
        let data = self
            .fetch(json!({
                "root": "session",
                "path": ["getGroupService"],
                "attach": "addKernelGroupListener",
                "event": "onGroupListUpdate",
                "trigger": "getGroupList",
                "args": [true],
            }))
            .await?;
        let list = data
            .get(1)
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or_default();
        // 临时诊断：把群列表原样落盘，确认消息设置字段的真实名字与取值
        let _ = std::fs::write(
            std::env::temp_dir().join("nekyra-group-raw.json"),
            serde_json::to_string_pretty(&list).unwrap_or_default(),
        );
        Ok(list
            .iter()
            .filter(|node| group_msg_mask(node) == Some(ASSISTANT_MSG_MASK))
            .filter_map(group)
            .collect())
    }

    async fn group_members(&self, group: Uin) -> Result<Vec<Sender>> {
        let data = self
            .call(
                "session",
                &["getGroupService", "getAllMemberList"],
                json!([group.to_string(), true]),
            )
            .await?;
        let result = data
            .get("result")
            .ok_or_else(|| Error::Qqnt("取群成员没有回结果".into()))?;
        Ok(members(result))
    }

    async fn send(&self, contact: ContactId, elements: Vec<Element>) -> Result<String> {
        // OneBot 把合并转发也写成消息段：整条只有一段 forward 时，直接转成
        // 合并转发发出去，免得下游为了发一条转发还得换接口。
        // 段里给 `id` 是转发已有消息，给 `messages` 是自定义节点，两种都认。
        if let [Element::Forward { id, nodes }] = elements.as_slice() {
            let nodes = match (id, nodes.is_empty()) {
                (Some(id), true) if !id.is_empty() => vec![ForwardNode {
                    id: Some(id.clone()),
                    uin: 0,
                    nickname: String::new(),
                    elements: Vec::new(),
                }],
                (_, false) => nodes.clone(),
                _ => Vec::new(),
            };
            if !nodes.is_empty() {
                return self.send_forward(contact, nodes).await;
            }
        }

        // 戳一戳同样不是消息元素，内核只给单独一条接口。整条只有一段 poke 时
        // 直接戳过去：被戳的人在 `id` 里，私聊缺省就是会话对方。
        if let [Element::Poke { id }] = elements.as_slice() {
            let user = int(Some(&Value::String(id.clone())))
                .filter(|uin| *uin > 0)
                .or(match contact.scene {
                    Scene::Private => Some(contact.peer),
                    _ => None,
                })
                .ok_or_else(|| {
                    Error::Protocol(format!("群聊戳一戳要在 id 里给被戳的人: {id:?}"))
                })?;
            self.poke(contact, user).await?;
            // 戳一戳不产生消息，没有 id 可给
            return Ok(String::new());
        }

        let peer = self.peer_of(contact).await?;

        // 一、向内核要号：发号器认 (会话类型, 毫秒时间戳)，回来的就是消息 id，
        //     元素 id 从它的前一号起递增
        let raw = self
            .call(
                "session",
                &["getMsgService", "generateMsgUniqueId"],
                json!([chat_type(contact.scene), stamp()]),
            )
            .await?;
        let msg_id = text(Some(&raw));
        let base: u128 = msg_id
            .parse()
            .map_err(|_| Error::Protocol(format!("内核未返回合法 msgId: {msg_id:?}")))?;

        // 二、统一元素 → 内核元素。形状与 id 编排都在宿主侧。
        let kernel = self
            .kernel_elements(&elements, base.saturating_sub(1), contact, &peer)
            .await?;

        // 三、发送。第一参就是 msgId，第四参必须是 Map；内核回 result 0 才算成功。
        //
        // 光等 sendMsg 的 Promise 不够：文件类消息另有一条落库路径，消息直接以
        // 「发送成功」落地，Promise 却再也不兑现（同一份参数时好时坏，实测四次
        // 里有一次）。内核同时会推 `onMsgInfoListUpdate` 报这条消息的发送状态，
        // 那就两头一起等，谁先给出终态就按谁收尾。
        let chat = json!({ "chatType": chat_type(contact.scene), "peerUid": &peer, "guildId": "" });
        let args = json!([&msg_id, chat, kernel, { "$map": {} }]);
        // 订阅要赶在发送前面：确认事件紧跟着 sendMsg 就推上来了
        let mut events = self.channel.events();
        let sending = self.call("session", &["getMsgService", "sendMsg"], args);
        tokio::pin!(sending);
        let confirmed = async {
            loop {
                match events.recv().await {
                    Ok(payload) => {
                        if let Some(status) = send_status(&payload, &msg_id) {
                            return status;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    // 事件流断了就只剩 Promise 那条路，别在这儿提前收尾
                    Err(broadcast::error::RecvError::Closed) => std::future::pending::<()>().await,
                }
            }
        };
        tokio::select! {
            reply = &mut sending => {
                let reply = reply?;
                let code = reply.get("result").and_then(Value::as_i64).unwrap_or(-1);
                if code != 0 {
                    let err = reply
                        .get("errMsg")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    return Err(Error::Protocol(format!(
                        "内核拒绝发送: result={code} {err}"
                    )));
                }
            }
            status = confirmed => match status {
                SendStatus::Ok => {}
                SendStatus::Failed => {
                    // 事件只说「失败」，具体原因往往在内核的 Promise 里：给它两秒取回来
                    let mut reason = String::new();
                    if let Ok(Ok(reply)) =
                        tokio::time::timeout(Duration::from_secs(2), &mut sending).await
                    {
                        let code = reply.get("result").and_then(Value::as_i64).unwrap_or(-1);
                        if code != 0 {
                            reason = text(reply.get("errMsg"));
                        }
                    }
                    return Err(Error::Protocol(if reason.is_empty() {
                        "内核报告这条消息发送失败".to_string()
                    } else {
                        format!("内核报告这条消息发送失败: {reason}")
                    }));
                }
            },
        }
        self.remember(&msg_id, contact);
        Ok(msg_id)
    }

    async fn recall(&self, message_id: &str) -> Result<()> {
        let contact = self
            .locate(message_id)
            .ok_or_else(|| Error::Protocol(format!("不认识这条消息: {message_id}")))?;
        // 撤回是 (会话, 消息 id 数组)：一次可以撤多条，所以第二段是数组
        let reply = self
            .call(
                "session",
                &["getMsgService", "recallMsg"],
                json!([target(contact, &self.peer_of(contact).await?), [message_id]]),
            )
            .await?;
        let code = reply.get("result").and_then(Value::as_i64).unwrap_or(-1);
        if code != 0 {
            let err = reply
                .get("errMsg")
                .and_then(Value::as_str)
                .unwrap_or_default();
            return Err(Error::Protocol(format!(
                "内核拒绝撤回: result={code} {err}"
            )));
        }
        Ok(())
    }

    async fn raw(&self, action: &str, params: Value) -> Result<Value> {
        // 尚未建模的动作按「客户端路径调用」透传：
        // params 里给 {"root":"session|login","path":["getMsgService","getMsgs"],"args":[...]}
        // 带 attach 的则是挂监听：{"root","path","attach","events"}
        let root = params
            .get("root")
            .and_then(Value::as_str)
            .unwrap_or("session");
        let path: Vec<&str> = params
            .get("path")
            .and_then(Value::as_array)
            .map(|list| list.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        // 诊断逃生口：给了 `op` 就原样转给桥（keys/props/members/exports/sessions），
        // 用来查客户端对象上到底有哪些方法，不必为了看一眼名字去改代码
        if let Some(op) = params.get("op").and_then(Value::as_str) {
            return self.channel.request(op, params.clone()).await;
        }
        if params.get("trigger").is_some() {
            return self.fetch(params).await;
        }
        if let Some(attach) = params.get("attach").and_then(Value::as_str) {
            let events: Vec<&str> = params
                .get("events")
                .and_then(Value::as_array)
                .map(|list| list.iter().filter_map(Value::as_str).collect())
                .unwrap_or_default();
            return self.listen(root, &path, attach, &events).await;
        }
        if path.is_empty() {
            return Err(Error::Unsupported(format!(
                "动作 {action}（可用 raw 传 root/path/args 直调客户端）"
            )));
        }
        let args = params.get("args").cloned().unwrap_or_else(|| json!([]));
        self.call(root, &path, args).await
    }

    async fn message(&self, message_id: &str) -> Result<Option<Message>> {
        let contact = self.locate(message_id).ok_or_else(|| {
            Error::Protocol(format!(
                "不认识这条消息: {message_id}（只认收到或发出过的）"
            ))
        })?;
        let peer = self.peer_of(contact).await?;
        let list = self
            .msgs_by_id(contact, &peer, &[message_id.to_string()])
            .await?;
        Ok(list.first().and_then(crate::parse::message))
    }

    async fn forward_nodes(&self, id: &str) -> Result<Vec<ForwardNode>> {
        // 我们改写过的转发：服务端存的是占位身份，问内核要回来的号码昵称都不对，
        // 自己记着的那份才是真的
        if let Some(nodes) = self.custom_of(id) {
            return Ok(nodes);
        }
        // 下游既可能传资源 id，也可能把消息 id 当转发 id 传：两种都认
        let found = self.forward_of(id);
        let (contact, message_id) = match &found {
            Some((contact, message_id)) => (*contact, message_id.clone()),
            None => (
                self.locate(id).ok_or_else(|| {
                    Error::Protocol(format!("不认识的合并转发: {id}（只认收到或发出过的）"))
                })?,
                id.to_string(),
            ),
        };
        if let Some(nodes) = self.custom_of(&message_id) {
            return Ok(nodes);
        }
        let peer = self.peer_of(contact).await?;
        // 拉正文要的是消息 id：内核接口形如 getMultiMsg(peer, 根消息id, 所在消息id)，
        // 顶层转发的两个 id 是同一个；给资源 id 它只会回 result=5
        let raw = self
            .call(
                "session",
                &["getMsgService", "getMultiMsg"],
                json!([target(contact, &peer), message_id, message_id]),
            )
            .await?;
        // 内核不给内容时（自建的转发是 ark 卡片，服务端只留了摘要）退回预览
        match result_ok("取合并转发", &raw) {
            Ok(()) => {
                let nodes: Vec<ForwardNode> = msg_list(&raw).iter().filter_map(node_of).collect();
                if nodes.is_empty() {
                    self.forward_preview(contact, &peer, &message_id).await
                } else {
                    Ok(nodes)
                }
            }
            Err(err) => match self.forward_preview(contact, &peer, &message_id).await {
                Ok(nodes) => Ok(nodes),
                Err(_) => Err(err),
            },
        }
    }

    async fn recent_contacts(&self, count: u32) -> Result<Vec<RecentContact>> {
        Driver::recent_contacts(self, count).await
    }

    async fn set_top(&self, contact: ContactId, top: bool) -> Result<()> {
        Driver::set_top(self, contact, top).await
    }

    async fn history(
        &self,
        contact: ContactId,
        before: Option<&str>,
        count: u32,
    ) -> Result<Vec<Message>> {
        Driver::history(self, contact, before, count).await
    }

    async fn history_by_seq(
        &self,
        contact: ContactId,
        seq: i64,
        count: u32,
    ) -> Result<Vec<Message>> {
        Driver::history_by_seq(self, contact, seq, count).await
    }

    async fn send_forward(&self, contact: ContactId, nodes: Vec<ForwardNode>) -> Result<String> {
        if nodes.is_empty() {
            return Err(Error::Protocol("合并转发没有节点".into()));
        }
        let peer = self.peer_of(contact).await?;

        // 节点两种：给 id 的是转发已有消息；没 id 的是自定义内容。
        // 内核组装接口只认「已有消息 id」，所以自定义内容先发到自己的
        // 「我的设备」换出 id，再整条组装——那些临时消息不在目标会话里，
        // 对方看不到。
        let mut ids = Vec::with_capacity(nodes.len());
        let mut source: Option<ContactId> = None;
        let mut staged = 0usize;
        for node in &nodes {
            match node.id.clone().filter(|id| !id.is_empty()) {
                Some(id) => {
                    if source.is_none() {
                        source = Some(
                            self.locate(&id)
                                .ok_or_else(|| Error::Protocol(format!("不认识这条消息: {id}")))?,
                        );
                    }
                    ids.push(id);
                }
                None => {
                    if node.elements.is_empty() {
                        return Err(Error::Protocol("合并转发的节点既没有 id 也没有内容".into()));
                    }
                    ids.push(self.stage_node(node).await?);
                    staged += 1;
                }
            }
        }
        if staged > 0 && source.is_some() {
            return Err(Error::Unsupported(
                "同一条转发里不能既转发已有消息又写自定义内容：内核按「同一会话的消息」组装".into(),
            ));
        }
        // 源会话：有 id 的按第一条定位；全是自定义内容的都在「我的设备」里
        let (source, source_peer) = match source {
            Some(contact) => (contact, self.peer_of(contact).await?),
            None => {
                let me = self
                    .current()
                    .await?
                    .ok_or_else(|| Error::Protocol("取不到当前登录账号".into()))?;
                let uid = self.uid_of(me.uin).await?;
                (
                    ContactId {
                        scene: Scene::Private,
                        peer: me.uin,
                    },
                    uid,
                )
            }
        };

        // 内核代发前先记下会话里已有的转发资源与消息 id，之后好认出刚发的那条
        let known: Vec<String> = self
            .history(contact, None, 10)
            .await?
            .iter()
            .flat_map(|message| {
                let mut ids = vec![message.id.clone()];
                for element in &message.elements {
                    if let Element::Forward { id: Some(id), .. } = element {
                        ids.push(id.clone());
                    }
                }
                ids
            })
            .collect();

        // 转发体由内核直接组包上传：服务端存好正文回填 resId，客户端才拉得开。
        // `buildMultiForwardMsg` 只拼 ark 卡片不上传，resid 是空的，真机上打不开。
        let infos: Vec<Value> = ids
            .iter()
            .map(|id| json!({ "msgId": id, "senderShowName": "" }))
            .collect();

        // 自定义内容才谈得上「发送者是谁」：让钩子把客户端组好的请求体截下来，
        // 按节点写好号码与昵称再放回去，客户端照常发。钩子不可用（非 Windows、
        // 客户端版本对不上）就原样发——内容照旧，只是发送者是本账号真身。
        if staged > 0 && self.hook_ready().await {
            self.send_forged(contact, &peer, &infos, &nodes, source, &source_peer)
                .await?;
        } else {
            let sent = self
                .call(
                    "session",
                    &["getMsgService", "multiForwardMsgWithComment"],
                    json!([
                        infos,
                        target(source, &source_peer),
                        target(contact, &peer),
                        [],
                        {}
                    ]),
                )
                .await?;
            result_ok("发送合并转发", &sent)?;
        }

        // 内核自己发，回执走消息事件；轮一小会儿历史认领这条消息，把 id 交出去
        for _ in 0..6 {
            tokio::time::sleep(Duration::from_millis(400)).await;
            let list = self.history(contact, None, 10).await?;
            let found = list.iter().rev().find_map(|message| {
                let forward = message.elements.iter().find_map(|element| match element {
                    Element::Forward { id: Some(id), .. } if !id.is_empty() => Some(id.clone()),
                    _ => None,
                })?;
                (!known.contains(&forward) && !known.contains(&message.id))
                    .then(|| (message.id.clone(), forward))
            });
            if let Some((message_id, res_id)) = found {
                self.remember(&message_id, contact);
                self.remember_forward(&res_id, contact, &message_id);
                if staged > 0 {
                    self.remember_custom(&message_id, &res_id, &nodes);
                }
                return Ok(message_id);
            }
        }
        Err(Error::Protocol("发送合并转发后没等到消息回执".into()))
    }

    async fn stranger(&self, user: Uin) -> Result<Value> {
        // 两步：号码换成 uid，再按 uid 拉详情。两份各自缺字段，合起来才够用
        let by_uin = self
            .call(
                "session",
                &["getProfileService", "getUserDetailInfoByUin"],
                json!([user.to_string()]),
            )
            .await?;
        let uid = text(by_uin.pointer("/detail/uid"));
        if uid.is_empty() {
            return Ok(by_uin);
        }
        let detail = self
            .call(
                "session",
                &["getProfileService", "getUserDetailInfo"],
                json!([uid]),
            )
            .await?;
        Ok(merge(by_uin, detail))
    }

    async fn group_detail(&self, group: Uin) -> Result<Value> {
        let raw = self
            .call(
                "session",
                &["getGroupService", "getGroupDetailInfo"],
                json!([group.to_string(), 0]),
            )
            .await?;
        // `result` 是数字时是错误码，是对象时才是详情
        if let Some(code) = raw.get("result").and_then(Value::as_i64) {
            if code != 0 {
                let err = text(raw.get("errMsg"));
                return Err(Error::Protocol(format!(
                    "取群详情失败: result={code} {err}"
                )));
            }
        }
        if let Some(info) = raw.get("groupInfo").or_else(|| raw.get("detailInfo")) {
            return Ok(info.clone());
        }
        Ok(raw)
    }

    async fn member_info(&self, group: Uin, user: Uin) -> Result<Sender> {
        let uid = self.uid_of(user).await?;
        let raw = self
            .call(
                "session",
                &["getGroupService", "getMemberInfo"],
                json!([group.to_string(), [uid], true]),
            )
            .await?;
        result_ok("取群成员", &raw)?;
        members(&raw)
            .into_iter()
            .next()
            .ok_or_else(|| Error::Protocol(format!("群里没有 {user}")))
    }

    async fn set_group_ban(&self, group: Uin, user: Uin, duration: u32) -> Result<()> {
        let uid = self.uid_of(user).await?;
        // 单位是秒，0 表示解除
        let raw = self
            .call(
                "session",
                &["getGroupService", "setMemberShutUp"],
                json!([group.to_string(), [{ "uid": uid, "timeStamp": duration }]]),
            )
            .await?;
        result_ok("禁言", &raw)
    }

    async fn set_group_whole_ban(&self, group: Uin, enable: bool) -> Result<()> {
        let raw = self
            .call(
                "session",
                &["getGroupService", "setGroupShutUp"],
                json!([group.to_string(), enable]),
            )
            .await?;
        result_ok("全员禁言", &raw)
    }

    async fn set_group_kick(&self, group: Uin, user: Uin, reject: bool) -> Result<()> {
        let uid = self.uid_of(user).await?;
        // optFlag：1 只踢，0 踢并拒绝再次加群（对齐参考实现，字段值尚未联调校准）
        let request = json!({
            "groupCode": group.to_string(),
            "kickFlag": 0,
            "kickList": [{ "optFlag": if reject { 0 } else { 1 }, "optOperate": 0, "optMemberUid": &uid, "optBytesMsg": "" }],
            "kickListUids": [&uid],
            "kickMsg": "",
        });
        let raw = self
            .call(
                "session",
                &["getGroupService", "kickMemberV2"],
                json!([request]),
            )
            .await?;
        result_ok("踢人", &raw)
    }

    async fn set_group_card(&self, group: Uin, user: Uin, card: &str) -> Result<()> {
        let uid = self.uid_of(user).await?;
        // 客户端这个接口是 void 语义，不看回执
        self.call(
            "session",
            &["getGroupService", "modifyMemberCardName"],
            json!([group.to_string(), uid, card]),
        )
        .await?;
        Ok(())
    }

    async fn set_group_name(&self, group: Uin, name: &str) -> Result<()> {
        let raw = self
            .call(
                "session",
                &["getGroupService", "modifyGroupName"],
                json!([group.to_string(), name, false]),
            )
            .await?;
        result_ok("改群名", &raw)
    }

    async fn leave_group(&self, group: Uin, dismiss: bool) -> Result<()> {
        let raw = self
            .call(
                "session",
                &["getGroupService", "quitGroupV2"],
                json!([{ "groupCode": group.to_string(), "needDeleteLocalMsg": dismiss }]),
            )
            .await?;
        result_ok("退群", &raw)
    }

    async fn send_like(&self, user: Uin, count: u32) -> Result<()> {
        let uid = self.uid_of(user).await?;
        // sourceId 71 是「资料点赞」的来源标识，客户端要
        let raw = self
            .call(
                "session",
                &["getProfileLikeService", "setBuddyProfileLike"],
                json!([{
                    "friendUid": uid,
                    "sourceId": 71,
                    "doLikeCount": count,
                    "doLikeTollCount": 0,
                }]),
            )
            .await?;
        result_ok("点赞", &raw)
    }

    async fn poke(&self, contact: ContactId, user: Uin) -> Result<()> {
        let peer = self.peer_of(contact).await?;
        // 戳一戳是单独一条接口：sendNudge(会话, 被戳的人号码, 会话号码)。
        // 后两个都必须是字符串 —— 传数字内核按类型不对直接拒（result=-100）。
        // 会话号码：群聊是群号，私聊是对方号码。
        let chat = json!({ "chatType": chat_type(contact.scene), "peerUid": peer, "guildId": "" });
        let aio = match contact.scene {
            Scene::Group => contact.peer.to_string(),
            _ => user.to_string(),
        };
        let reply = self
            .call(
                "session",
                &["getMsgService", "sendNudge"],
                json!([chat, user.to_string(), aio]),
            )
            .await?;
        let code = reply.get("result").and_then(Value::as_i64).unwrap_or(-1);
        if code != 0 {
            let err = reply
                .get("errMsg")
                .and_then(Value::as_str)
                .unwrap_or_default();
            return Err(Error::Protocol(format!(
                "内核拒绝戳一戳: result={code} {err}"
            )));
        }
        Ok(())
    }

    async fn set_friend_remark(&self, user: Uin, remark: &str) -> Result<()> {
        let uid = self.uid_of(user).await?;
        // void 语义：客户端不回执
        self.call(
            "session",
            &["getBuddyService", "setBuddyRemark"],
            json!([{ "uid": uid, "remark": remark }]),
        )
        .await?;
        Ok(())
    }

    async fn answer_friend_request(&self, flag: &str, accept: bool, remark: &str) -> Result<()> {
        // flag 是申请里的 `reqTime`：拿它去列表里找出那条，才拿得到对方 uid
        let raw = self
            .call("session", &["getBuddyService", "getBuddyReq"], json!([]))
            .await?;
        result_ok("取好友申请", &raw)?;
        let list = raw
            .get("buddyReqs")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let req = list
            .iter()
            .find(|req| text(req.get("reqTime")) == flag)
            .ok_or_else(|| Error::Protocol(format!("没有这条好友申请: {flag}")))?;
        let uid = text(req.get("friendUid"));
        let req_time = text(req.get("reqTime"));
        // 应答接口在客户端里是 void 语义，不看回执
        self.call(
            "session",
            &["getBuddyService", "approvalFriendRequest"],
            json!([{ "friendUid": &uid, "reqTime": req_time, "accept": accept }]),
        )
        .await?;
        if accept && !remark.is_empty() {
            self.call(
                "session",
                &["getBuddyService", "setBuddyRemark"],
                json!([{ "uid": &uid, "remark": remark }]),
            )
            .await?;
        }
        Ok(())
    }

    async fn answer_group_request(&self, flag: &str, approve: bool, reason: &str) -> Result<()> {
        // flag 是通知里的 `seq`：先把通知列表拉回来，才拿得到 type 与群号
        let raw = self
            .call(
                "session",
                &["getGroupService", "getSingleScreenNotifies"],
                json!([false, "", 50]),
            )
            .await?;
        let list = notify_list(&raw);
        let notify = list
            .iter()
            .find(|notify| text(notify.get("seq")) == flag)
            .ok_or_else(|| Error::Protocol(format!("没有这条入群请求: {flag}")))?;
        let seq = text(notify.get("seq"));
        let kind = int(notify.get("type")).unwrap_or(0);
        let group = text(notify.pointer("/group/groupCode"));
        // operateType：1 同意 / 2 拒绝；附言不能空，客户端要求至少一个空格
        let postscript = if reason.is_empty() {
            " ".to_string()
        } else {
            reason.to_string()
        };
        let body = json!({
            "operateType": if approve { 1 } else { 2 },
            "targetMsg": { "seq": seq, "type": kind, "groupCode": group, "postscript": postscript },
        });
        // void 语义：客户端不回执
        self.call(
            "session",
            &["getGroupService", "operateSysNotify"],
            json!([false, body]),
        )
        .await?;
        Ok(())
    }

    async fn set_emoji_like(&self, message_id: &str, emoji_id: &str, set: bool) -> Result<()> {
        let contact = self.locate(message_id).ok_or_else(|| {
            Error::Protocol(format!(
                "不认识这条消息: {message_id}（只认收到或发出过的）"
            ))
        })?;
        let peer = self.peer_of(contact).await?;
        // 表态要的是 msgSeq，不是 msgId，先按 id 拉一次
        let list = self
            .msgs_by_id(contact, &peer, &[message_id.to_string()])
            .await?;
        let msg = list
            .first()
            .ok_or_else(|| Error::Protocol(format!("消息不存在: {message_id}")))?;
        let seq = int(msg.get("msgSeq")).unwrap_or(0);
        let emoji: i64 = emoji_id
            .parse()
            .map_err(|_| Error::Protocol(format!("表情 id 不是数字: {emoji_id}")))?;
        // 第三参是表情 id，第四参 emojiType 固定 1
        let raw = self
            .call(
                "session",
                &["getMsgService", "setMsgEmojiLikes"],
                json!([target(contact, &peer), seq, emoji, 1, set]),
            )
            .await?;
        result_ok("表情表态", &raw)
    }

    async fn set_group_admin(&self, group: Uin, user: Uin, enable: bool) -> Result<()> {
        let uid = self.uid_of(user).await?;
        // 内核角色枚举：3 管理员、2 普通成员
        let role = if enable { 3 } else { 2 };
        let raw = self
            .call(
                "session",
                &["getGroupService", "modifyMemberRole"],
                json!([group.to_string(), uid, role]),
            )
            .await?;
        result_ok("设管理员", &raw)
    }

    async fn set_group_portrait(&self, group: Uin, file: &str) -> Result<()> {
        let media = self.media_file(file, media::Kind::Image, None).await?;
        let raw = self
            .call(
                "session",
                &["getGroupService", "setHeader"],
                json!([group.to_string(), media.path.to_string_lossy().to_string()]),
            )
            .await?;
        header_ok("改群头像", &raw)
    }

    async fn essence_list(&self, group: Uin) -> Result<Vec<(Message, i64)>> {
        // 内核的 `getGroupLatestEssenceList` 这个版本要的参数形状对不上（实测 errCode 5），
        // 所以和 NapCat 一样走 Web 接口：只要 qun.qq.com 的 Cookie + bkn
        let cookies = self.cookies("qun.qq.com").await?;
        let cookie = text(cookies.get("cookies"));
        let bkn = text(cookies.get("bkn"));
        let contact = ContactId::group(group);
        let peer = group.to_string();
        let mut out = Vec::new();
        for page in 0..20 {
            let url = format!(
                "https://qun.qq.com/cgi-bin/group_digest/digest_list?bkn={bkn}&page_start={page}&page_limit=50&group_code={group}"
            );
            let data = http_json(&url, &cookie).await?;
            // NapCat 对非 0 回执当作取不到、直接停
            if int(data.get("retcode")) != Some(0) {
                break;
            }
            let page_data = data.get("data").cloned().unwrap_or(Value::Null);
            let list = page_data
                .get("msg_list")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            for item in &list {
                let seq = int(item.get("msg_seq")).unwrap_or(0);
                let random = int(item.get("msg_random")).unwrap_or(0);
                // 先用序号问内核要原始消息（能拿到完整段）；取不到再退回 Web 给的那点内容
                let message = match self.essence_message(&contact, &peer, seq, random).await {
                    Some(message) => message,
                    None => essence_fallback(group, item, seq, random),
                };
                // 记一笔去向：下游拿列表里的 message_id 移除精华时能反查到群
                self.remember_quiet(&message.id, contact);
                out.push((message, random));
            }
            if page_data
                .get("is_end")
                .and_then(Value::as_bool)
                .unwrap_or(true)
            {
                break;
            }
        }
        Ok(out)
    }

    async fn set_essence(&self, message_id: &str) -> Result<()> {
        let (group, random, seq) = self.essence_target(message_id).await?;
        let raw = self
            .call(
                "session",
                &["getGroupService", "addGroupEssence"],
                json!([{
                    "groupCode": group.to_string(),
                    "msgRandom": random,
                    "msgSeq": seq,
                }]),
            )
            .await?;
        essence_ok("设精华", &raw)
    }

    async fn delete_essence(&self, message_id: &str) -> Result<()> {
        let (group, random, seq) = self.essence_target(message_id).await?;
        let raw = self
            .call(
                "session",
                &["getGroupService", "removeGroupEssence"],
                json!([{
                    "groupCode": group.to_string(),
                    "msgRandom": random,
                    "msgSeq": seq,
                }]),
            )
            .await?;
        essence_ok("移除精华", &raw)
    }

    async fn group_root_files(&self, group: Uin, count: u32) -> Result<Value> {
        let params = json!({
            "sortType": 1,
            "fileCount": count,
            "startIndex": 0,
            "sortOrder": 2,
            "showOnlinedocFolder": 0,
        });
        let items = self.group_file_items(group, params, count).await?;
        Ok(split_group_files(group, &items))
    }

    async fn group_files(&self, group: Uin, folder: &str, count: u32) -> Result<Value> {
        let params = json!({
            "sortType": 1,
            "fileCount": count,
            "startIndex": 0,
            "sortOrder": 2,
            "showOnlinedocFolder": 0,
            "folderId": folder,
        });
        let items = self.group_file_items(group, params, count).await?;
        // 按文件夹取时 NapCat 只回 files，folders 固定空数组
        let mut out = split_group_files(group, &items);
        if let Some(map) = out.as_object_mut() {
            map.insert("folders".to_string(), json!([]));
        }
        Ok(out)
    }

    async fn group_file_system(&self, group: Uin) -> Result<Value> {
        let raw = self
            .call(
                "session",
                &["getRichMediaService", "batchGetGroupFileCount"],
                json!([[group.to_string()]]),
            )
            .await?;
        // 回执是 `{groupFileCounts:[n]}`，群里没这个字段就是群不存在
        let count = raw
            .get("groupFileCounts")
            .and_then(Value::as_array)
            .and_then(|list| list.first())
            .and_then(Value::as_i64)
            .ok_or_else(|| Error::Protocol(format!("群 {group} 取不到文件数（群不存在？）")))?;
        // 容量直接问内核的 `getGroupSpace`：回执里 `groupSpaceResult` 给已用/总量
        // （都是字符串）；拿不到就按 NapCat 的默认 10G 兜底
        let (used, total) = match self
            .call(
                "session",
                &["getRichMediaService", "getGroupSpace"],
                json!([group.to_string()]),
            )
            .await
        {
            Ok(raw) => {
                let space = raw.get("groupSpaceResult").cloned().unwrap_or(Value::Null);
                (
                    int(space.get("usedSpace")).unwrap_or(0),
                    int(space.get("totalSpace")).unwrap_or(0),
                )
            }
            Err(error) => {
                tracing::debug!(error = %error, "取群文件空间失败");
                (0, 0)
            }
        };
        // 内核不给总量时按 NapCat 的默认 10G 兜底
        let total = if total > 0 {
            total
        } else {
            10 * 1024 * 1024 * 1024
        };
        Ok(json!({
            "file_count": count,
            "limit_count": 10000,
            "used_space": used,
            "total_space": total,
        }))
    }

    async fn delete_group_file(&self, group: Uin, file_id: &str) -> Result<Value> {
        // 第二个参数是业务号：群文件固定 102
        let raw = self
            .call(
                "session",
                &["getRichMediaService", "deleteGroupFile"],
                json!([group.to_string(), [102], [file_id]]),
            )
            .await?;
        result_ok("删群文件", &raw)?;
        Ok(Value::Null)
    }

    async fn create_group_folder(&self, group: Uin, name: &str) -> Result<Value> {
        let raw = self
            .call(
                "session",
                &["getRichMediaService", "createGroupFolder"],
                json!([group.to_string(), name]),
            )
            .await?;
        result_ok("建群文件夹", &raw)?;
        // 真正成没成看里层的 `resultWithGroupItem.result.retCode`：外层的 result 只
        // 表示「请求送出去了」，内核拒绝（比如不是群主或管理员）时照样回 0。
        if let Some(item) = raw.get("resultWithGroupItem") {
            let result = item.get("result");
            let code = result
                .and_then(|result| result.get("retCode"))
                .and_then(Value::as_i64)
                .unwrap_or(0);
            if code != 0 {
                let said = text(result.and_then(|result| result.get("clientWording")));
                let msg = text(result.and_then(|result| result.get("retMsg")));
                return Err(Error::Protocol(format!(
                    "建群文件夹失败: retCode={code} {said} {msg}"
                )));
            }
            return Ok(item.clone());
        }
        Ok(Value::Null)
    }

    async fn set_profile(&self, nickname: &str, personal_note: &str, sex: &str) -> Result<()> {
        let account = self
            .current()
            .await?
            .ok_or_else(|| Error::Protocol("当前没有登录账号".to_string()))?;
        let uid = self.uid_of(account.uin).await?;
        // 内核这个接口是全量覆盖：没给的那几项先取现有资料填回去。
        // `getUserDetailInfo` 直接调只回 `{result:0}`，资料是走监听异步推回来的，
        // 所以这里用桥的 fetch：挂上资料监听，触发 fetchUserDetailInfo 等第一份回调。
        let raw = self
            .fetch(json!({
                "root": "session",
                "path": ["getProfileService"],
                "attach_path": ["getProfileService"],
                "attach": "addKernelProfileListener",
                "event": "onUserDetailInfoChanged",
                "trigger": "fetchUserDetailInfo",
                // 参数依次是：资料库、要谁的 uid、模式（0=KDB）、字段过滤
                "args": ["BuddyProfileStore", [uid], 0, [0]],
            }))
            .await?;
        let detail = raw.get("detail").cloned().unwrap_or(raw);
        let simple = detail.get("simpleInfo").unwrap_or(&detail);
        let base = simple.get("baseInfo").unwrap_or(&Value::Null);
        let core = simple.get("coreInfo").unwrap_or(&Value::Null);

        let nick = if nickname.is_empty() {
            let existing = text(core.get("nick"));
            if existing.is_empty() {
                account.nickname.clone()
            } else {
                existing
            }
        } else {
            nickname.to_string()
        };
        let note = if personal_note.is_empty() {
            text(base.get("longNick"))
        } else {
            personal_note.to_string()
        };
        // 性别内核要数字：1 男、2 女、0 未知；OneBot 常给 "male"/"female"
        let sex_code = match sex {
            "" => int(base.get("sex")).unwrap_or(0),
            "male" | "男" => 1,
            "female" | "女" => 2,
            other => other.parse::<i64>().unwrap_or(0),
        };
        // 生日三项内核要字符串，没填就空串
        let birthday = json!({
            "birthday_year": text(base.get("birthday_year")),
            "birthday_month": text(base.get("birthday_month")),
            "birthday_day": text(base.get("birthday_day")),
        });
        let raw = self
            .call(
                "session",
                &["getProfileService", "modifyDesktopMiniProfile"],
                json!([{
                    "nick": nick,
                    "longNick": note,
                    "sex": sex_code,
                    "birthday": birthday,
                }]),
            )
            .await?;
        result_ok("改资料", &raw)
    }

    async fn set_avatar(&self, file: &str) -> Result<()> {
        let media = self.media_file(file, media::Kind::Image, None).await?;
        let raw = self
            .call(
                "session",
                &["getProfileService", "setHeader"],
                json!([media.path.to_string_lossy().to_string()]),
            )
            .await?;
        header_ok("改头像", &raw)
    }

    async fn online_clients(&self) -> Result<Value> {
        // 内核的 getOnLineDev 目前只回空（2001002）；NapCat 也是等半秒后直接给 []
        let _ = self
            .call("session", &["getMsgService", "getOnLineDev"], json!([]))
            .await;
        Ok(json!([]))
    }

    async fn delete_friend(&self, user: Uin) -> Result<()> {
        let uid = self.uid_of(user).await?;
        // 只删好友，不拉黑、不双向删除（对齐 NapCat 的默认值）
        let raw = self
            .call(
                "session",
                &["getBuddyService", "delBuddy"],
                json!([{
                    "friendUid": uid,
                    "tempBlock": false,
                    "tempBothDel": false,
                }]),
            )
            .await?;
        result_ok("删好友", &raw)
    }

    async fn download_file(&self, url: &str, name: &str) -> Result<String> {
        let url = url.to_string();
        let name = name.to_string();
        // 下载是同步 IO，挪到阻塞线程里，别卡住桥的异步循环
        let path = tokio::task::spawn_blocking(move || {
            let hint = if name.is_empty() {
                None
            } else {
                Some(name.as_str())
            };
            media::materialize(&url, media::Kind::File, hint)
        })
        .await
        .map_err(|error| Error::Protocol(format!("下载任务失败: {error}")))??;
        Ok(path.to_string_lossy().to_string())
    }

    async fn cookies(&self, domain: &str) -> Result<Value> {
        let account = self
            .current()
            .await?
            .ok_or_else(|| Error::Protocol("当前没有登录账号".to_string()))?;
        let jar = self
            .jump_cookies(
                account.uin,
                &format!("https%3A%2F%2F{domain}%2F{}%2Finfocenter", account.uin),
            )
            .await?;
        let mut pairs: Vec<(String, String)> = jar.into_iter().collect();
        // 跳转回执里没有 p_skey 时向内核要一次（NapCat 也是这么补的）
        if !pairs.iter().any(|(name, _)| name == "p_skey") {
            match self.pskey(domain).await {
                Ok(value) if !value.is_empty() => pairs.push(("p_skey".to_string(), value)),
                Ok(_) => {}
                Err(error) => tracing::debug!(error = %error, "取 p_skey 失败"),
            }
        }
        let text = pairs
            .iter()
            .map(|(name, value)| format!("{name}={value}"))
            .collect::<Vec<_>>()
            .join("; ");
        // 空间类域名认 p_skey，其余认 skey
        let key = if domain.contains("qzone.qq.com") {
            "p_skey"
        } else {
            "skey"
        };
        let bkn = pairs
            .iter()
            .find(|(name, _)| name == key)
            .or_else(|| pairs.iter().find(|(name, _)| name == "skey"))
            .map(|(_, value)| bkn_of(value))
            .unwrap_or_default();
        Ok(json!({ "cookies": text, "bkn": bkn }))
    }

    async fn csrf_token(&self, domain: &str) -> Result<i64> {
        let account = self
            .current()
            .await?
            .ok_or_else(|| Error::Protocol("当前没有登录账号".to_string()))?;
        // NapCat 用 h5.qzone 的跳转拿 skey；调用方给了域名就用它的
        let target = if domain.is_empty() {
            "https%3A%2F%2Fh5.qzone.qq.com%2Fqqnt%2Fqzoneinpcqq%2Ffriend%3Frefresh%3D0%26clientuin%3D0%26darkMode%3D0".to_string()
        } else {
            format!("https%3A%2F%2F{domain}%2F{}%2Finfocenter", account.uin)
        };
        let jar = self.jump_cookies(account.uin, &target).await?;
        let skey = jar
            .get("skey")
            .filter(|value| !value.is_empty())
            .ok_or_else(|| Error::Protocol("拿不到 skey，算不出 bkn".to_string()))?;
        bkn_of(skey)
            .parse::<i64>()
            .map_err(|_| Error::Protocol("bkn 不是数字".to_string()))
    }
}

/// 按消息 id 批量拉原始消息。
impl Driver {
    async fn msgs_by_id(
        &self,
        contact: ContactId,
        peer: &str,
        ids: &[String],
    ) -> Result<Vec<Value>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let raw = self
            .call(
                "session",
                &["getMsgService", "getMsgsByMsgId"],
                json!([target(contact, peer), ids]),
            )
            .await?;
        result_ok("取消息", &raw)?;
        Ok(msg_list(&raw))
    }

    /// 群精华定位：消息 id → (群号, msgRandom, msgSeq)。
    ///
    /// 内核加/删精华只认 msgRandom + msgSeq，而 OneBot 只给 message_id，
    /// 所以先按 id 把原始消息拉回来取这两个数。
    async fn essence_target(&self, message_id: &str) -> Result<(Uin, i64, i64)> {
        // 精华列表取不到原消息时会发合成 id（`essence:群:序号:随机`），这里直接拆
        if let Some((group, seq, random)) = parse_essence_id(message_id) {
            return Ok((group, random, seq));
        }
        let contact = self.locate(message_id).ok_or_else(|| {
            Error::Protocol(format!(
                "不认识这条消息: {message_id}（只认收到或发出过的）"
            ))
        })?;
        if contact.scene != Scene::Group {
            return Err(Error::Protocol("精华消息只支持群聊消息".to_string()));
        }
        let peer = self.peer_of(contact).await?;
        let list = self
            .msgs_by_id(contact, &peer, &[message_id.to_string()])
            .await?;
        let msg = list
            .first()
            .ok_or_else(|| Error::Protocol(format!("消息不存在: {message_id}")))?;
        let random = int(msg.get("msgRandom")).unwrap_or(0);
        let seq = int(msg.get("msgSeq")).unwrap_or(0);
        if random == 0 || seq == 0 {
            return Err(Error::Protocol(format!(
                "这条消息没有精华定位字段: {message_id}"
            )));
        }
        Ok((contact.peer, random, seq))
    }

    /// 按序号 + 随机数问内核要原始消息（精华列表里只有序号）。
    async fn essence_message(
        &self,
        contact: &ContactId,
        peer: &str,
        seq: i64,
        random: i64,
    ) -> Option<Message> {
        let raw = self
            .call(
                "session",
                &["getMsgService", "getMsgsBySeqAndCount"],
                json!([target(*contact, peer), seq.to_string(), 1, true, true]),
            )
            .await
            .ok()?;
        let item = msg_list(&raw).into_iter().find(|item| {
            int(item.get("msgSeq")) == Some(seq) && int(item.get("msgRandom")) == Some(random)
        })?;
        crate::parse::message(&item)
    }

    /// 群文件列表的一页：内核是「回调推结果」，所以挂监听再触发（见 `fetch`）。
    async fn group_files_page(&self, group: Uin, params: Value) -> Result<Value> {
        self.fetch(json!({
            "root": "session",
            "path": ["getRichMediaService"],
            "attach_path": ["getMsgService"],
            "attach": "addKernelMsgListener",
            "event": "onGroupFileInfoUpdate",
            "trigger": "getGroupFileList",
            "args": [group.to_string(), params],
        }))
        .await
    }

    /// 按 `startIndex` 一页页翻，直到取满 `count` 条或内核说没了。
    async fn group_file_items(&self, group: Uin, params: Value, count: u32) -> Result<Vec<Value>> {
        let want = count.max(1) as usize;
        let mut items: Vec<Value> = Vec::new();
        let mut start = int(params.get("startIndex")).unwrap_or(0);
        for _ in 0..20 {
            let mut page_params = params.clone();
            if let Some(map) = page_params.as_object_mut() {
                map.insert("startIndex".to_string(), json!(start));
            }
            let raw = self.group_files_page(group, page_params).await?;
            let page = raw
                .get("item")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            if page.is_empty() {
                break;
            }
            items.extend(page);
            if items.len() >= want {
                items.truncate(want);
                break;
            }
            let end = raw.get("isEnd").and_then(Value::as_bool).unwrap_or(false);
            let next = int(raw.get("nextIndex")).unwrap_or(0);
            // 内核没给下一页（或原地打转）就到此为止
            if end || next <= 0 || next == start {
                break;
            }
            start = next;
        }
        Ok(items)
    }

    /// 登录票据服务给的 clientkey：拼登录跳转 URL 要用。
    async fn client_key(&self) -> Result<String> {
        let raw = self
            .call(
                "session",
                &["getTicketService", "forceFetchClientKey"],
                json!([""]),
            )
            .await?;
        let key = text(raw.get("clientKey"));
        if key.is_empty() {
            let code = raw.get("result").and_then(Value::as_i64).unwrap_or(-1);
            return Err(Error::Protocol(format!("取 clientkey 失败: result={code}")));
        }
        Ok(key)
    }

    /// 内核的 pskey：回执里 `domainPskeyMap` 是 Map<domain, pskey>，桥会摊成对数组。
    async fn pskey(&self, domain: &str) -> Result<String> {
        let raw = self
            .call(
                "session",
                &["getTipOffService", "getPskey"],
                json!([[domain], true]),
            )
            .await?;
        let map = raw.get("domainPskeyMap").cloned().unwrap_or(raw);
        if let Some(list) = map.as_array() {
            for item in list {
                if let Some(pair) = item.as_array() {
                    if pair.first().and_then(Value::as_str) == Some(domain) {
                        return Ok(text(pair.get(1)));
                    }
                }
            }
        } else if let Some(object) = map.as_object() {
            return Ok(text(object.get(domain)));
        }
        Ok(String::new())
    }

    /// 跟一遍登录跳转链，收集沿途的 Cookie。
    ///
    /// 跳转每一跳只往 `Set-Cookie` 里塞一个字段，所以不能开自动跳转——
    /// 自动跟会把中间跳的 Cookie 丢掉。
    async fn jump_cookies(
        &self,
        uin: Uin,
        u1: &str,
    ) -> Result<std::collections::BTreeMap<String, String>> {
        let client_key = self.client_key().await?;
        let url = format!(
            "https://ssl.ptlogin2.qq.com/jump?ptlang=1033&clientuin={uin}&clientkey={client_key}&u1={u1}&keyindex=19%27"
        );
        tokio::task::spawn_blocking(move || jump_cookies_blocking(&url))
            .await
            .map_err(|error| Error::Protocol(format!("Cookie 任务失败: {error}")))?
    }
}

/// 最近会话、历史消息与置顶。
///
/// 三件事都挂在「会话」这一层：先有会话（群号或好友 uid），才谈得上它里面
/// 有什么消息、排第几。私聊的 uid 换算统一走 `peer_of` / 换算表，别在这儿
/// 各写一套。
impl Driver {
    /// 最近会话列表。
    ///
    /// 取列表的入口在版本之间换过名字与参数（见 `recent_tries`），所以按顺序
    /// 试，谁先给出非空列表就用谁。全部失败才算失败。
    ///
    /// `errCode` 非 0 是内核自己的状态说明，常见的是 `msg service is nullptr`：
    /// 要么消息服务还没起来（登录刚完成，过几秒再问就有），要么手里这个会话
    /// 根本不是客户端在用的那个。这种必须当成「还没好」让调用方重试，不能当成
    /// 「没有会话」——否则启动那一瞬间的空结果就成了定论。全都不成时先让桥
    /// 重新挑一个会话再试一轮（客户端每登录一次就往后排一个会话，旧的那个上
    /// 最近会话服务会失效），挑不到才跑一次 `probe` 把诊断打进日志。
    ///
    /// 列表项：`chatType` 1 私聊 / 2 群聊；`peerUid` 群聊是群号、私聊是 `u_xxx`；
    /// `msgTime` 是秒（与消息里的时间戳同一把尺子）；`topFlag` 就是会话列表里
    /// 那个置顶。私聊的 uid 一次问一批换成号码，换不出来的那条跳过——号码对不上
    /// 就没法跟消息里的会话归一起。
    pub async fn recent_contacts(&self, count: u32) -> Result<Vec<RecentContact>> {
        let tries = recent_tries(count.clamp(1, RECENT_MAX));
        let (mut found, mut blank, mut errors) = self.try_recent(&tries).await;
        if found.is_none() {
            match self
                .channel
                .request("repick", json!({ "root": "session" }))
                .await
            {
                Ok(state) if state.get("picked").and_then(Value::as_bool) == Some(true) => {
                    tracing::info!("会话换人了，已经重新挑了一个，再试一轮");
                    let (again, empty, why) = self.try_recent(&tries).await;
                    found = again;
                    blank = blank.or(empty);
                    errors = why;
                }
                Ok(state) => tracing::debug!(state = %state, "没有别的会话可挑"),
                // 旧桥还没有这个动作：不算故障，照旧往下报错
                Err(error) => tracing::debug!(%error, "重新挑会话失败"),
            }
        }
        let raw = match found.or(blank) {
            Some(raw) => {
                // 有一个姿势通了就不算故障，但没通的那些留着痕迹，免得下回又从头猜
                if !errors.is_empty() {
                    tracing::debug!(errors = %errors.join("；"), "部分取会话列表的姿势没通");
                }
                raw
            }
            None => {
                self.probe().await;
                return Err(Error::Qqnt(format!(
                    "取会话列表失败: {}",
                    errors.join("；")
                )));
            }
        };
        // 临时诊断：把最近会话快照原样落盘，确认「收进群助手」的群到底在哪
        let _ = std::fs::write(
            std::env::temp_dir().join("nekyra-recent-raw.json"),
            serde_json::to_string_pretty(&raw).unwrap_or_default(),
        );
        let list = recent_list(&raw);
        if list.is_empty() {
            tracing::debug!(raw = %raw, "会话列表是空的");
            // 空列表可能是「挑错了会话」，也可能是「客户端还没同步完」：把各会话
            // 的状态摊一次（只跑一次），才知道该换会话还是该接着等
            self.probe().await;
            return Ok(Vec::new());
        }
        // 私聊的 peerUid 是 uid：攒起来一次问完，别一条一问
        let uids: Vec<String> = list
            .iter()
            .filter(|item| chat_kind(item) == 1)
            .filter_map(|item| text_or_none(item.get("peerUid")))
            .filter(|uid| uid.starts_with("u_"))
            .collect();
        if !uids.is_empty() {
            // 换不出来不算故障：对方可能已删好友，这条会话本来也没法回消息
            if let Ok(pairs) = self.uins_of(&uids).await {
                // 最近会话是唯一能拿到「非好友 / 自己另一个号」uid 的地方：
                // 顺手记进换算表和 `peers`，否则翻这些会话的历史时会说
                // 「不在好友列表里，取不到 uid」
                let mut peers = self.peers.lock().unwrap();
                for (uid, uin) in &pairs {
                    peers.insert(*uin, uid.clone());
                }
                drop(peers);
                names::remember(pairs);
            }
        }
        let contacts: Vec<RecentContact> = list.iter().filter_map(recent_contact).collect();
        if contacts.is_empty() {
            // 有列表却一条都认不出来，多半是字段名又变了：把第一条原样打出来
            tracing::warn!(first = %list[0], "会话列表一条都认不出来");
        }
        Ok(contacts)
    }

    /// 按顺序试几种取列表的姿势。
    ///
    /// 返回：第一个有内容的回执、第一个「通了但是空」的回执、以及每种姿势各自的
    /// 失败原因。空回执要留着——登录刚完成时列表确实可能是空的，不能当故障。
    async fn try_recent(
        &self,
        tries: &[(&'static [&'static str], Value)],
    ) -> (Option<Value>, Option<Value>, Vec<String>) {
        let mut blank: Option<Value> = None;
        let mut errors: Vec<String> = Vec::new();
        for (path, args) in tries {
            match self.call("session", path, args.clone()).await {
                Ok(raw) => {
                    let code = int(raw.get("errCode")).unwrap_or(0);
                    if code != 0 {
                        let message = text(raw.get("errMsg"));
                        errors.push(format!("{} errCode={code} {message}", path.join(".")));
                        continue;
                    }
                    if recent_list(&raw).is_empty() {
                        blank.get_or_insert(raw);
                        continue;
                    }
                    tracing::debug!(path = %path.join("."), "会话列表取到了");
                    return (Some(raw), blank, errors);
                }
                Err(error) => errors.push(format!("{} {error}", path.join("."))),
            }
        }
        (None, blank, errors)
    }

    /// 取会话列表一直失败时的一次性诊断。
    ///
    /// 失败只有两种可能：入口名字/参数不对，或者手里这个会话不是客户端在用的
    /// 那个 —— 没初始化过的会话，最近会话服务里连消息服务都是空的，回执正是
    /// `msg service is nullptr`。所以三层都问一遍：原生模块导出了哪些类、会话
    /// 与最近会话服务上有哪些方法、内核自己认的会话 id 上这个接口是什么状态。
    ///
    /// 只跑一次：结论不会因为多问几遍而变化，而每行日志都不短。
    pub async fn probe(&self) {
        if self.probed.swap(true, Ordering::SeqCst) {
            return;
        }
        let targets = [
            ("会话", Vec::new()),
            ("消息服务", vec!["getMsgService".to_string()]),
            ("最近会话服务", vec!["getRecentContactService".to_string()]),
        ];
        for (label, path) in targets {
            let args = json!({ "root": "session", "path": path });
            match self.channel.request("keys", args).await {
                Ok(names) => tracing::info!(label, names = %names, "诊断：对象上的名字"),
                Err(error) => tracing::info!(label, %error, "诊断：列名字失败"),
            }
        }
        match self
            .channel
            .request("exports", json!({ "root": "session" }))
            .await
        {
            Ok(names) => tracing::info!(names = %names, "诊断：原生模块导出的类"),
            Err(error) => tracing::info!(%error, "诊断：列导出的类失败"),
        }
        match self.channel.request("sessions", json!({})).await {
            Ok(state) => tracing::info!(state = %state, "诊断：各会话上的最近会话服务"),
            Err(error) => tracing::info!(%error, "诊断：会话 id 探测失败"),
        }
        // 会话入口在各版本上会改名，把候选类的成员一次列清：静态入口与原型方法
        // 都在里面，照着它改 `roots()` 即可
        for factory in [
            "NodeIQQNTWrapperSession",
            "NodeIQQNTWrapperEngine",
            "NodeIQQNTStartupSessionWrapper",
            "NodeQQNTWrapperUtil",
        ] {
            match self
                .channel
                .request("members", json!({ "factory": factory }))
                .await
            {
                Ok(state) => tracing::info!(factory, state = %state, "诊断：类的成员"),
                Err(error) => tracing::info!(factory, %error, "诊断：列类成员失败"),
            }
        }
        // 名字列得出来、读却读不到，是「入口挂在访问器上」还是「getter 一读就抛」：
        // 把读值状态、异常消息与属性描述符摊出来，才知道该换哪种读法
        let probes = [
            (
                "会话类的入口",
                json!({
                    "path": ["NodeIQQNTWrapperSession"],
                    "names": ["getNTWrapperSession", "getSessionIdList", "getSession", "create"],
                }),
            ),
            (
                "启动会话包装器",
                json!({
                    "path": ["NodeIQQNTStartupSessionWrapper", "create"],
                    "call": [],
                    "names": ["getSessionIdList", "start", "getSession", "getNTWrapperSession"],
                }),
            ),
            (
                "全局对象带 session 的名字",
                json!({ "global": true, "filter": "ession" }),
            ),
            (
                "全局对象带 wrapper 的名字",
                json!({ "global": true, "filter": "rapper" }),
            ),
        ];
        for (label, args) in probes {
            match self.channel.request("props", args).await {
                Ok(state) => tracing::info!(label, state = %state, "诊断：入口试读"),
                Err(error) => tracing::info!(label, %error, "诊断：入口试读失败"),
            }
        }
        // 最近会话服务到底活没活：名字列得出来不代表调得动，逐个试调，
        // 把回执（errCode / 断言 / 空列表）原样打出来才对得上
        let calls = [
            ("getRecentContactList", json!([])),
            ("getRecentContactListSync", json!([])),
            ("getRecentContactListSyncLimit", json!([100])),
            ("getRecentContactListSnapShot", json!([100])),
            ("getContacts", json!([])),
            ("getMsgUnreadCount", json!([])),
            ("getRecentContactInfos", json!([])),
            ("fetchAndSubscribeABatchOfRecentContact", json!([])),
        ];
        for (method, args) in calls {
            match self
                .call("session", &["getRecentContactService", method], args)
                .await
            {
                Ok(raw) => tracing::info!(method, raw = %raw, "诊断：最近会话接口试调"),
                Err(error) => tracing::info!(method, %error, "诊断：最近会话接口试调"),
            }
        }
        // 客户端自己刷新列表走的是「挂监听 + 触发」这条路：同步接口坏了的时候
        // 只有它还有可能把列表推上来，试一次看回调到底推不推东西
        match self
            .fetch(json!({
                "root": "session",
                "path": ["getRecentContactService"],
                "attach": "addKernelRecentContactListener",
                "event": "onRecentContactListChanged",
                "trigger": "getRecentContactList",
                "args": [],
            }))
            .await
        {
            Ok(raw) => tracing::info!(raw = %raw, "诊断：监听式取最近会话"),
            Err(error) => tracing::info!(%error, "诊断：监听式取最近会话"),
        }
    }

    /// 一个会话的历史消息，按时间升序（老的在前）。
    ///
    /// `getMsgsIncludeSelf(会话, msgId, 条数, 是否含自己发的)`：`msgId` 给 `"0"`
    /// 表示「从最新一条往回取」，给某条消息 id 就表示「以它为界往更早取」——
    /// 往上翻页靠的就是这个游标。内核回的是从新到旧，这里翻过来才是聊天的
    /// 阅读顺序，也才好直接接在本地已有消息的后面。
    /// 合并转发的预览节点：内核不给内容时，从消息的转发元素里抠出每条摘要。
    ///
    /// 我们发出去的转发是 ark 卡片，服务端只留了摘要，`getMultiMsg` 拿不到
    /// 正文；这时候宁可给摘要，也别让下游收到一个空手而归的错误。
    async fn forward_preview(
        &self,
        contact: ContactId,
        peer: &str,
        message_id: &str,
    ) -> Result<Vec<ForwardNode>> {
        let list = self
            .msgs_by_id(contact, peer, &[message_id.to_string()])
            .await?;
        let mut nodes = Vec::new();
        for raw in &list {
            nodes.extend(preview_nodes(raw));
        }
        if nodes.is_empty() {
            return Err(Error::Protocol("这条转发既没有内容也没有预览".into()));
        }
        Ok(nodes)
    }

    pub async fn history(
        &self,
        contact: ContactId,
        before: Option<&str>,
        count: u32,
    ) -> Result<Vec<Message>> {
        if count == 0 {
            return Ok(Vec::new());
        }
        let peer = self.peer_of(contact).await?;
        // 空串当「没给」：前端从列表里取最早那条的 id 直接传过来，可能为空
        let cursor = before.filter(|id| !id.is_empty());
        // 这个接口的 msgId 是「含自己」的语义：给某条 id，返回的那一屏会把它
        // 本身也算进去（实测 before=X、count=3 回来的第一条就是 X）。翻页要的
        // 是「X 之前」的 count 条，所以多要一条、再把游标自己剔掉；否则每翻一页
        // 都白搭一条，前端还会把重复的 X 当成「翻不动了」。
        let want = if cursor.is_some() { count + 1 } else { count };
        let raw = self
            .call(
                "session",
                &["getMsgService", "getMsgsIncludeSelf"],
                json!([target(contact, &peer), cursor.unwrap_or("0"), want, true]),
            )
            .await?;
        result_ok("取历史消息", &raw)?;
        // 历史不走事件总线，uid 换号码这一步得自己做：戳一戳灰条只带 uid，
        // 不换出号码，历史里那句提示就拼不出「谁戳了谁」
        let gaps = names::gaps(&raw, 64);
        if !gaps.is_empty() {
            match self.uins_of(&gaps).await {
                Ok(pairs) => names::remember(pairs),
                Err(error) => {
                    // 桥出错是临时故障，别把 uid 记成「问不出来」，下次还得再试
                    names::forget(&gaps);
                    tracing::debug!(error = %error, "历史消息里的 uid 换号码失败");
                }
            }
        }
        let mut list = crate::parse::plain_messages(&msg_list(&raw));
        list.reverse();
        // 顺手记下序号：OneBot 那边翻页只回传 `message_seq`，得能换回 msgId
        for message in &list {
            // 拉过的消息也记一笔去向：之后按 id 取内容、撤回都不用先发一遍
            self.remember_quiet(&message.id, contact);
            self.remember_seq(contact, message.seq, &message.id);
            // 历史里的合并转发也要记一笔：下游拿着 resId 来要内容时得找得到它
            for element in &message.elements {
                if let Element::Forward {
                    id: Some(res_id), ..
                } = element
                {
                    self.remember_forward(res_id, contact, &message.id);
                }
            }
        }
        // 游标那条是调用方已经有的，不进这一批
        if let Some(id) = cursor {
            list.retain(|message| message.id != id);
        }
        Ok(list)
    }

    /// 按「会话内序号」取历史消息：以这条序号之前为界，往更早取一批。
    ///
    /// OneBot 的 `get_group_msg_history` 收的是整数 `message_seq`，而内核翻页
    /// 要的是 msgId，中间靠 `seqs` 这张表换。换不出来说明那条消息我们没见过
    /// （早于进程启动、或已被裁掉），此时明确报错，别拿最新一批糊弄过去——
    /// 那样客户端会以为翻到头了，其实是错位。
    pub async fn history_by_seq(
        &self,
        contact: ContactId,
        seq: i64,
        count: u32,
    ) -> Result<Vec<Message>> {
        let message_id = self.msg_id_of(contact, seq).ok_or_else(|| {
            Error::Protocol(format!(
                "{} 里没有序号 {seq} 的消息，取不到翻页游标",
                contact.peer
            ))
        })?;
        self.history(contact, Some(&message_id), count).await
    }

    /// 置顶 / 取消置顶一个会话。
    ///
    /// 会话列表的置顶归最近会话服务管，`setContactListTop(peerUid, isTop)` 两个
    /// 参数：私聊给 `u_xxx`，群聊给群号。它不认时退到消息服务的本地置顶，那个
    /// 收的是完整会话对象，效果只在客户端本地可见，但总比点了没反应强。
    pub async fn set_top(&self, contact: ContactId, top: bool) -> Result<()> {
        let peer = self.peer_of(contact).await?;
        match self
            .call(
                "session",
                &["getRecentContactService", "setContactListTop"],
                json!([&peer, top]),
            )
            .await
        {
            Ok(_) => Ok(()),
            Err(first) => self
                .call(
                    "session",
                    &["getMsgService", "setContactLocalTop"],
                    json!([target(contact, &peer), top]),
                )
                .await
                .map(|_| ())
                .map_err(|second| {
                    Error::Protocol(format!("置顶失败：{first}；退路也失败：{second}"))
                }),
        }
    }
}

/// 取最近会话列表的几种姿势。
///
/// 实测（9.9.38）：`getRecentContactListSnapShot(条数)` 是唯一能出数据的，
/// 回执是 `{info:{sortedContactList,changedList}}`；`getRecentContactListSync` 与
/// `getRecentContactListSyncLimit` 只回 `errCode=1 msg service is nullptr`，
/// 而 `getRecentContactList` 只是触发一次加载、本身回 `{result:0}`。
/// 同步那个只吃零个参数（多给一个直接断言失败），限量版必须给一个数字。
/// 按顺序试，谁先给出列表就用谁。
///
/// `count` 是「最近多少个会话」：这个服务没有任何翻页游标（`getRecentContactList*`
/// 全家都只吃一个数量），想看到更早的会话，唯一的路子就是把数字加大重取，
/// 返回的永远是从最新开始的整张表。所以这个值由调用方按需给。
fn recent_tries(count: u32) -> Vec<(&'static [&'static str], Value)> {
    vec![
        // 快照这个实测最可靠：回执是 `{info:{sortedContactList,changedList}}`，
        // 而 Sync / SyncLimit 在这个版本上只会回 errCode=1 `msg service is nullptr`。
        // 数量由调用方决定：给少了列表就短一截，给多了内核要重新过一遍整张表
        (
            &["getRecentContactService", "getRecentContactListSnapShot"],
            json!([count]),
        ),
        (
            &["getRecentContactService", "getRecentContactListSnapShot"],
            json!([true]),
        ),
        // 异步那个：客户端自己刷新列表用的就是它，回的是 Promise，桥会挂回调等兑现
        (
            &["getRecentContactService", "getRecentContactList"],
            json!([]),
        ),
        (
            &["getRecentContactService", "getRecentContactListSync"],
            json!([]),
        ),
        // 限量版要一个数字：少给会直接断言失败，所以跟着要同一个量
        (
            &["getRecentContactService", "getRecentContactListSyncLimit"],
            json!([count]),
        ),
        (&["getRecentContactListSync"], json!([])),
    ]
}

/// 最近会话回执里的列表。
///
/// 形状随版本与入口变：裸数组、`{contactList}` / `{recentContactList}`、
/// 或者回调把「变更类型 + 列表」两段包成数组推上来。这里只认「元素是带
/// `peerUid` 的对象」的数组，其余层层往下找，找不到就回空。
fn recent_list(raw: &Value) -> Vec<Value> {
    match raw {
        Value::Array(items) => {
            // 本身就是要的列表
            if items.iter().any(|item| item.get("peerUid").is_some()) {
                return items.clone();
            }
            // 参数组：逐个往下找
            for item in items {
                let found = recent_list(item);
                if !found.is_empty() {
                    return found;
                }
            }
            Vec::new()
        }
        Value::Object(_) => {
            for key in [
                // 快照那个把列表包在 `info` 里：`{info:{sortedContactList,changedList}}`
                "info",
                "sortedContactList",
                "changedList",
                "recentContactList",
                "contactList",
                // `getRecentContactInfos` 的形态
                "relation",
                "list",
                "result",
                "data",
            ] {
                let Some(inner) = raw.get(key) else { continue };
                let found = recent_list(inner);
                if !found.is_empty() {
                    return found;
                }
            }
            Vec::new()
        }
        _ => Vec::new(),
    }
}

/// 最近会话的会话类型：群 2 / 私聊 1。别的（公众号、频道）这里不认。
fn chat_kind(raw: &Value) -> i64 {
    int(raw.get("chatType"))
        .or_else(|| int(raw.get("chatTypeEnum")))
        .unwrap_or(0)
}

/// 一条最近会话 → 统一会话。
fn recent_contact(raw: &Value) -> Option<RecentContact> {
    let scene = match chat_kind(raw) {
        1 => Scene::Private,
        2 => Scene::Group,
        _ => return None,
    };
    let peer_uid = text(raw.get("peerUid"));
    let peer = match scene {
        // 群聊的 peerUid 就是群号，直接当号码用
        Scene::Group => peer_uid
            .parse::<Uin>()
            .ok()
            .or_else(|| int(raw.get("peerUin")))
            .filter(|uin| *uin > 0)?,
        // 私聊的 peerUid 是 uid：查换算表，查不到就只剩内核给的号码可试。
        // 陌生人的条目 peerUin 会给 0，这种换不出号码，直接跳过
        Scene::Private => names::uin(&peer_uid)
            .or_else(|| int(raw.get("peerUin")))
            .filter(|uin| *uin > 0)?,
    };
    // 显示名：备注最贴近用户在客户端里看到的名字，没有就退回群名/昵称，
    // 私聊再退一步用最后发言人的昵称
    let name = text_or_none(raw.get("remark"))
        .or_else(|| text_or_none(raw.get("peerName")))
        .or_else(|| match scene {
            Scene::Private => text_or_none(raw.get("sendNickName")),
            Scene::Group => None,
        })
        .unwrap_or_default();
    // 时间戳跟消息那边同一把尺子：内核 `msgTime` 原样就是秒，不换算，
    // 否则和 `Message::timestamp` 混在一起排序会串味
    let last_time = int(raw.get("msgTime")).unwrap_or(0);
    // 免打扰与群助手：
    // 群聊看 `shieldFlag`（QQ 群消息设置的 `GroupMsgMask`）——1 接收并提醒、
    // 2 接收但不提醒、3 收进群助手且不提醒、4 屏蔽群消息。
    // 2/3/4 都算「不提醒」，网页上显示灰底数字徽章；只有 3 才是收进群助手，
    // 4 是屏蔽，既不报红点也不该塞进群助手。
    // 私聊没有群消息设置，看 `isMsgDisturb`（免打扰开关），也没有群助手。
    let shield = int(raw.get("shieldFlag")).unwrap_or(0);
    let (muted, folded) = match scene {
        Scene::Group => (matches!(shield, 2 | 3 | 4), shield == 3),
        Scene::Private => (flag(raw.get("isMsgDisturb")), false),
    };
    Some(RecentContact {
        id: ContactId { scene, peer },
        name,
        last_time,
        unread: int(raw.get("unreadCnt"))
            .or_else(|| int(raw.get("unread")))
            .unwrap_or(0)
            .clamp(0, i64::from(u32::MAX)) as u32,
        // 快照里置顶叫 `topFlag`，别的入口叫 `isTop` / `top`
        top: flag(raw.get("topFlag")) || flag(raw.get("isTop")) || flag(raw.get("top")),
        muted,
        folded,
        // 左栏预览用客户端给的摘要：中枢里没有这个会话的消息时，
        // 只有这里能填出「最后一条说了什么」
        last_text: text(raw.get("msgAbstract")).trim().to_string(),
    })
}

/// 内核统一用 `{result, errMsg}` 回执：`result` 为 0 才算成功。
fn result_ok(what: &str, raw: &Value) -> Result<()> {
    let code = raw.get("result").and_then(Value::as_i64).unwrap_or(-1);
    if code != 0 {
        let err = text(raw.get("errMsg"));
        return Err(Error::Protocol(format!("{what}失败: result={code} {err}")));
    }
    Ok(())
}

/// 头像类回执：`result` 为 0 才算成功；1004022 是「不是图片」。
fn header_ok(what: &str, raw: &Value) -> Result<()> {
    let code = raw.get("result").and_then(Value::as_i64).unwrap_or(-1);
    if code == 1004022 {
        return Err(Error::Protocol(format!(
            "{what}失败: 文件不是图片格式（1004022）"
        )));
    }
    result_ok(what, raw)
}

/// 精华类回执用的是 `errCode`（没有时看 `result`）。
fn essence_ok(what: &str, raw: &Value) -> Result<()> {
    let code = raw
        .get("errCode")
        .and_then(Value::as_i64)
        .or_else(|| raw.get("result").and_then(Value::as_i64))
        .unwrap_or(0);
    if code != 0 {
        let err = text(raw.get("errMsg"));
        return Err(Error::Protocol(format!("{what}失败: errCode={code} {err}")));
    }
    Ok(())
}

/// 精华列表里取不到原消息时用的合成 id：`essence:{群号}:{序号}:{随机数}`。
///
/// 内核加/删精华只认序号和随机数，而 OneBot 只给 message_id，所以把它们编进
/// id 里，回头 `set_essence_msg` / `delete_essence_msg` 还能拆出来。
fn essence_id(group: Uin, seq: i64, random: i64) -> String {
    format!("essence:{group}:{seq}:{random}")
}

/// 拆合成 id；不是这个形状就给 `None`。
fn parse_essence_id(message_id: &str) -> Option<(Uin, i64, i64)> {
    let mut parts = message_id.split(':');
    if parts.next()? != "essence" {
        return None;
    }
    Some((
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
        parts.next()?.parse().ok()?,
    ))
}

/// 取不到原消息时，用 Web 接口给的内容拼一条消息出来。
///
/// 字段对齐 NapCat：`msg_type` 1 是文本、3 是图片，其余类型直接丢掉。
fn essence_fallback(group: Uin, item: &Value, seq: i64, random: i64) -> Message {
    let elements = item
        .get("msg_content")
        .and_then(Value::as_array)
        .map(|list| list.iter().filter_map(essence_element).collect())
        .unwrap_or_default();
    Message {
        id: essence_id(group, seq, random),
        seq,
        contact: ContactId::group(group),
        sender: Sender {
            uin: int(item.get("sender_uin")).unwrap_or(0),
            nickname: text(item.get("sender_nick")),
            card: None,
        },
        elements,
        timestamp: int(item.get("add_digest_time")).unwrap_or(0),
    }
}

/// 精华 Web 接口里的一段内容 → 消息元素。
fn essence_element(item: &Value) -> Option<Element> {
    match int(item.get("msg_type"))? {
        1 => Some(Element::Text {
            text: text(item.get("text")),
        }),
        3 => Some(Element::Image {
            url: text_or_none(item.get("image_url")),
            file: None,
            summary: None,
            sub_type: 0,
            width: None,
            height: None,
        }),
        _ => None,
    }
}

/// GET 一个返回 JSON 的地址，带上 Cookie（ureq 是同步的，丢到阻塞线程上跑）。
async fn http_json(url: &str, cookie: &str) -> Result<Value> {
    let url = url.to_string();
    let cookie = cookie.to_string();
    tokio::task::spawn_blocking(move || -> Result<Value> {
        media::install_crypto();
        let agent = ureq::Agent::new_with_config(
            ureq::Agent::config_builder()
                .max_redirects(5)
                .http_status_as_error(false)
                .build(),
        );
        let mut response = agent
            .get(&url)
            .header("User-Agent", JUMP_UA)
            .header("Cookie", &cookie)
            .call()
            .map_err(|error| Error::Protocol(format!("请求 {url} 失败: {error}")))?;
        let status = response.status().as_u16();
        let body = response
            .body_mut()
            .read_to_vec()
            .map_err(|error| Error::Protocol(format!("读取响应失败: {error}")))?;
        if status >= 400 {
            return Err(Error::Protocol(format!("请求 {url} 失败: HTTP {status}")));
        }
        serde_json::from_slice(&body)
            .map_err(|error| Error::Protocol(format!("响应不是 JSON: {error}")))
    })
    .await
    .map_err(|error| Error::Protocol(format!("请求线程异常: {error}")))?
}

/// 把群文件列表回调里的条目拆成 `{files, folders}`（字段对齐 NapCat）。
fn split_group_files(group: Uin, items: &[Value]) -> Value {
    let mut files = Vec::new();
    let mut folders = Vec::new();
    for item in items {
        // 回调里两个字段都在，不用的那个是 null，所以得看「是不是对象」而不是「有没有这个键」
        if let Some(info) = item.get("fileInfo").filter(|value| value.is_object()) {
            files.push(group_file_json(group, info));
        } else if let Some(info) = item.get("folderInfo").filter(|value| value.is_object()) {
            folders.push(group_folder_json(group, info));
        }
    }
    json!({ "files": files, "folders": folders })
}

/// 一条群文件 → NapCat 的字段。
///
/// `file_id` 直接用内核的原始 `fileId`：NapCat 那份是它内存里的随机映射，
/// 换不来；删文件时原样传回去内核就认。
fn group_file_json(group: Uin, info: &Value) -> Value {
    json!({
        "group_id": group,
        "file_id": text(info.get("fileId")),
        "file_name": text(info.get("fileName")),
        "busid": info.get("busId").cloned().unwrap_or(Value::Null),
        "size": int(info.get("fileSize")).unwrap_or(0),
        "file_size": int(info.get("fileSize")).unwrap_or(0),
        "upload_time": info.get("uploadTime").cloned().unwrap_or(Value::Null),
        "dead_time": info.get("deadTime").cloned().unwrap_or(Value::Null),
        "modify_time": info.get("modifyTime").cloned().unwrap_or(Value::Null),
        "download_times": info.get("downloadTimes").cloned().unwrap_or(Value::Null),
        "uploader": int(info.get("uploaderUin")).unwrap_or(0),
        "uploader_name": text(info.get("uploaderName")),
    })
}

/// 一个群文件夹 → NapCat 的字段。
fn group_folder_json(group: Uin, info: &Value) -> Value {
    let id = text(info.get("folderId"));
    json!({
        "group_id": group,
        "folder_id": id.clone(),
        "folder": id,
        "folder_name": text(info.get("folderName")),
        "create_time": info.get("createTime").cloned().unwrap_or(Value::Null),
        "creator": int(info.get("createUin")).unwrap_or(0),
        "creator_name": text(info.get("creatorName")),
        "total_file_count": info.get("totalFileCount").cloned().unwrap_or(Value::Null),
    })
}

/// 从 skey 算 bkn：djb2 的变体，取低 31 位。
///
/// 算法照 NapCat 抄：`h = 5381; h = (h<<5)+h+c; h & 0x7fffffff`，返回字符串。
fn bkn_of(skey: &str) -> String {
    let mut hash: u32 = 5381;
    for byte in skey.bytes() {
        hash = (hash << 5).wrapping_add(hash).wrapping_add(byte as u32);
    }
    (hash & 0x7fff_ffff).to_string()
}

/// 取 Cookie 跳转链用的 User-Agent：ptlogin2 对非浏览器 UA 直接回 404/503。
const JUMP_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36";

/// 走一遍跳转链，收集沿途每一跳的 `Set-Cookie`。
///
/// 登录跳转是 302 接力，每一跳只塞一个字段（uin、skey、p_skey…），
/// 要跟到不再跳为止才凑得齐；ureq 自动跟随会把中间跳的 Cookie 丢掉，
/// 所以关掉自动跳转自己跟。
fn jump_cookies_blocking(url: &str) -> Result<std::collections::BTreeMap<String, String>> {
    media::install_crypto();
    // 最后一跳常常是 404（infocenter 页面本身不存在），但 Cookie 在前几跳就齐了，
    // 所以别把 4xx/5xx 当错误；重定向自己跟（见下）。
    let agent = ureq::Agent::new_with_config(
        ureq::Agent::config_builder()
            .max_redirects(0)
            .http_status_as_error(false)
            .build(),
    );
    let mut jar = std::collections::BTreeMap::new();
    let mut next = url.to_string();
    for _ in 0..8 {
        let mut response = agent
            .get(&next)
            // ptlogin2 认浏览器 UA：不带就给 404/503
            .header("User-Agent", JUMP_UA)
            .call()
            .map_err(|error| Error::Protocol(format!("请求 Cookie 失败: {error}")))?;
        for value in response.headers().get_all("set-cookie") {
            let line = value.to_str().unwrap_or_default();
            // 只要 name=value 那一段，属性（Path/Expires…）不要
            let Some(first) = line.split(';').next() else {
                continue;
            };
            let Some((name, value)) = first.split_once('=') else {
                continue;
            };
            let (name, value) = (name.trim(), value.trim());
            if !name.is_empty() && !value.is_empty() {
                jar.insert(name.to_string(), value.to_string());
            }
        }
        let status = response.status().as_u16();
        let location = response
            .headers()
            .get("location")
            .and_then(|value| value.to_str().ok())
            .map(str::to_string);
        // 响应体读掉，连接才能复用
        let _ = response.body_mut().read_to_vec();
        match (status, location) {
            (301 | 302, Some(location)) => next = join_url(&next, &location),
            _ => break,
        }
    }
    Ok(jar)
}

/// 把 `Location` 里的相对地址补成绝对地址。
fn join_url(base: &str, location: &str) -> String {
    if location.starts_with("http://") || location.starts_with("https://") {
        return location.to_string();
    }
    let Some(scheme_end) = base.find("://") else {
        return location.to_string();
    };
    let host_start = scheme_end + 3;
    let host_end = base[host_start..]
        .find('/')
        .map(|index| host_start + index)
        .unwrap_or(base.len());
    let origin = &base[..host_end];
    if location.starts_with('/') {
        format!("{origin}{location}")
    } else {
        format!("{origin}/{location}")
    }
}

/// 回执里的消息列表。
fn msg_list(raw: &Value) -> Vec<Value> {
    raw.get("msgList")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

/// 转发体里的一条消息 → 转发节点。
fn node_of(raw: &Value) -> Option<ForwardNode> {
    let uin = int(raw.get("senderUin")).unwrap_or(0);
    let nickname = text_or_none(raw.get("sendMemberName"))
        .or_else(|| text_or_none(raw.get("sendNickName")))
        .unwrap_or_else(|| uin.to_string());
    Some(ForwardNode {
        id: text_or_none(raw.get("msgId")),
        uin,
        nickname,
        elements: crate::parse::elements_of(raw),
    })
}

/// 一条消息里的合并转发预览节点。
///
/// 两个来源：真机转发的元素带一段 XML（每条被转发消息一行 `<title>`），
/// 我们自己发的 ark 卡片带 `meta.detail.news[].text`。两者都只有摘要，
/// 没有号码——够让人看出「转发了哪些东西」，全文得内核给。
fn preview_nodes(raw: &Value) -> Vec<ForwardNode> {
    let mut out = Vec::new();
    let Some(elements) = raw.get("elements").and_then(Value::as_array) else {
        return out;
    };
    for element in elements {
        if let Some(xml) = text_or_none(element.pointer("/multiForwardMsgElement/xmlContent")) {
            out.extend(titles_of(&xml).into_iter().map(preview_node));
        }
        if let Some(ark) = text_or_none(element.pointer("/arkElement/bytesData")) {
            if let Some(nodes) = crate::parse::multimsg_nodes(&ark) {
                out.extend(nodes);
            }
        }
    }
    out
}

/// 只有一行摘要的转发节点：号码给 0，昵称空着，别假装知道是谁说的。
fn preview_node(text: String) -> ForwardNode {
    ForwardNode {
        id: None,
        uin: 0,
        nickname: String::new(),
        elements: vec![Element::Text { text }],
    }
}

/// 从转发元素的 XML 里抠出摘要：每条被转发消息一个 `<title>`。
///
/// 顶上那个 `<summary>聊天记录</summary>` 是卡片标题，不是某一条，跳过。
fn titles_of(xml: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = xml;
    while let Some(start) = rest.find("<title") {
        let after = &rest[start..];
        // 标签带属性（`<title color="…" size="26">`），先跳到它自己的 `>`
        let Some(open) = after.find('>') else {
            break;
        };
        let body = &after[open + 1..];
        let Some(end) = body.find("</title>") else {
            break;
        };
        let title = unescape_xml(body[..end].trim());
        // 卡片标题会写成「聊天记录」或「群聊的聊天记录」，都不是某一条消息
        let header = title == "聊天记录" || title.ends_with("的聊天记录");
        if !title.is_empty() && !header {
            out.push(title);
        }
        rest = &body[end + "</title>".len()..];
    }
    out
}

/// XML 文本里的几个实体还原：转发摘要是人写的，里面常见 `<` `&` 与 `,`。
fn unescape_xml(input: &str) -> String {
    input
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&#44;", ",")
        .replace("&amp;", "&")
}

/// 两份详情合成一份：后一份（按 uid 拉的）更全，缺的字段用前一份补。
fn merge(base: Value, over: Value) -> Value {
    let Value::Object(mut base) = base else {
        return over;
    };
    let Value::Object(over) = over else {
        return Value::Object(base);
    };
    for (key, value) in over {
        match (base.get_mut(&key), value) {
            (Some(Value::Object(old)), Value::Object(new)) => {
                for (inner, value) in new {
                    old.insert(inner, value);
                }
            }
            (_, value) => {
                base.insert(key, value);
            }
        }
    }
    Value::Object(base)
}

/// 单屏通知列表：`result` 可能是数组，也可能裹在 notifies 里。
fn notify_list(raw: &Value) -> Vec<Value> {
    let result = raw.get("result").unwrap_or(raw);
    if let Some(list) = result.as_array() {
        return list.clone();
    }
    for key in ["notifies", "groupNotifies"] {
        if let Some(list) = result.get(key).and_then(Value::as_array) {
            return list.clone();
        }
    }
    Vec::new()
}

/// 从账号目录认 uin：目录名就是号码，取最后一段纯数字。
fn path_uin(path: &str) -> Option<Uin> {
    path.split(['\\', '/'])
        .filter_map(|part| part.parse::<Uin>().ok())
        .next_back()
}

/// 统一元素 → 内核元素。
///
/// 元素 id 从内核给的前一号起逐个递增；匿名标记不是内容，跳过且不占号。
/// 媒体（图片/语音/视频/文件）先落成本地文件，图片、语音、视频还要按客户端要求
/// 放进它的数据目录——只给路径不放置，`sendMsg` 会回
/// `rich media transfer failed`；视频另要 `videoMd5` 文件指纹供上传对账。
impl Driver {
    async fn kernel_elements(
        &self,
        list: &[Element],
        base: u128,
        contact: ContactId,
        peer: &str,
    ) -> Result<Vec<Value>> {
        let mut out = Vec::with_capacity(list.len());
        let mut index = 0usize;
        for element in list {
            // 匿名标记只影响发送开关，不是消息内容
            if matches!(element, Element::Anonymous { .. }) {
                continue;
            }
            let element_id = (base + index as u128).to_string();
            index += 1;
            out.push(
                self.kernel_element(element, element_id, contact, peer)
                    .await?,
            );
        }
        if out.is_empty() {
            return Err(Error::Protocol("没有可发送的元素".into()));
        }
        Ok(out)
    }

    async fn kernel_element(
        &self,
        element: &Element,
        element_id: String,
        contact: ContactId,
        peer: &str,
    ) -> Result<Value> {
        Ok(match element {
            Element::Text { text } => text_element(element_id, text),
            Element::At { uin, name } => {
                // 内核的 @ 是文本元素的附属字段：atUid 放号码、atNtUid 放 uid，
                // 缺了 atNtUid 客户端就只显示号码；文本要给 @昵称
                let uid = self.uid_of(*uin).await?;
                let label = match name.clone().filter(|label| !label.is_empty()) {
                    Some(label) => label,
                    None => match contact.scene {
                        // 群里 @ 成员：没给名字就拿群名片/昵称，别拿号码凑数
                        Scene::Group => self
                            .member_info(contact.peer, *uin)
                            .await
                            .map(|member| {
                                format!(
                                    "@{}",
                                    member
                                        .card
                                        .filter(|card| !card.is_empty())
                                        .unwrap_or(member.nickname)
                                )
                            })
                            .unwrap_or_else(|_| format!("@{uin}")),
                        _ => format!("@{uin}"),
                    },
                };
                at_element(element_id, &label, 2, &uin.to_string(), &uid)
            }
            Element::MentionAll => at_element(element_id, "@全体成员", 1, "", ""),
            Element::Face { id, big } => face_element(element_id, id, *big),
            Element::Image {
                url,
                file,
                summary,
                sub_type,
                width,
                height,
            } => {
                let source = pick_source(file.as_deref(), url.as_deref(), "图片")?;
                let media = self
                    .media_file(&source, media::Kind::Image, file.as_deref())
                    .await?;
                self.pic_element(
                    element_id,
                    &media,
                    *sub_type,
                    summary.as_deref(),
                    *width,
                    *height,
                )
                .await?
            }
            Element::Voice {
                url,
                file,
                duration,
                ..
            } => {
                let source = pick_source(file.as_deref(), url.as_deref(), "语音")?;
                let media = self
                    .media_file(&source, media::Kind::Voice, file.as_deref())
                    .await?;
                let seconds = duration.unwrap_or_else(|| media.guess_seconds());
                self.ptt_element(element_id, &media, seconds).await?
            }
            Element::Video {
                url,
                file,
                width,
                height,
                ..
            } => {
                let source = pick_source(file.as_deref(), url.as_deref(), "视频")?;
                let media = self
                    .media_file(&source, media::Kind::Video, file.as_deref())
                    .await?;
                // 视频跟图片一样得先放进客户端数据目录；内核上传前还要对账文件指纹，
                // 缺 videoMd5 会回 rich media transfer failed
                let name = media.file_name();
                let placed = self.place_media(&media, 5, &name).await?;
                let video_md5 = media::md5_of(&media.path);
                // 封面跟视频一起传，缺了封面（或封面文件不在）同样回 rich media transfer failed；
                // 抽帧交给客户端
                let thumb = self.video_thumb(&media, &placed).await?;
                video_element(
                    element_id, &media, &placed, &video_md5, &thumb, *width, *height,
                )
            }
            Element::File {
                name,
                url,
                size,
                folder,
            } => {
                let source = pick_source(url.as_deref(), Some(name.as_str()), "文件")?;
                let media = self
                    .media_file(&source, media::Kind::File, Some(name.as_str()))
                    .await?;
                file_element(
                    element_id,
                    &media,
                    name,
                    *size,
                    folder.as_deref().unwrap_or_default(),
                )
            }
            Element::Reply { id } => self.reply_element(element_id, id, contact, peer).await?,
            Element::Json { data } | Element::Xml { data } => ark_element(element_id, data),
            Element::Markdown { content } => markdown_element(element_id, content),
            Element::Mface {
                emoji_id,
                emoji_package_id,
                key,
                summary,
            } => {
                // 商城表情的 key 是服务端按「表情包 + 表情」下发的加密串：
                // 没给就现问一次，缺了它客户端只能画本地兜底图（一个问号）
                let key = match key.is_empty() {
                    true => self.market_face_key(emoji_package_id, emoji_id).await?,
                    false => key.clone(),
                };
                market_face_element(
                    element_id,
                    emoji_id,
                    emoji_package_id,
                    &key,
                    summary.as_deref(),
                )
            }
            // 骰子与猜拳在客户端里就是两个固定表情，点数由服务端摇
            Element::Dice { .. } => face_element(element_id, "358", false),
            Element::Rps { .. } => face_element(element_id, "359", false),
            Element::Music(music) => ark_element(element_id, &music_card(music)),
            Element::Contact { kind, id } => ark_element(element_id, &contact_card(kind, id)),
            Element::Location {
                lat,
                lon,
                title,
                content,
            } => ark_element(element_id, &location_card(*lat, *lon, title, content)),
            Element::Share {
                url,
                title,
                content,
                image,
            } => ark_element(
                element_id,
                &share_card(url, title, content, image.as_deref()),
            ),
            // 合并转发要整条消息只有这一段：客户端是「把已有消息拼成转发体」，
            // 跟别的内容混在一起它不收
            Element::Forward { .. } => {
                return Err(Error::Unsupported(
                    "合并转发要整条消息只有一段 forward，且节点要给已有消息的 id（客户端不接受自定义内容）"
                        .into(),
                ));
            }
            // 戳一戳不是消息元素：它走单独的 `sendNudge`，必须整条消息只有这一段，
            // 混在文字里没有地方可以塞
            Element::Poke { .. } => {
                return Err(Error::Unsupported(
                    "戳一戳要整条消息只有一段 poke，不能和别的内容拼在一起".into(),
                ));
            }
            Element::Anonymous { .. } => unreachable!("匿名标记在上层已跳过"),
            // 系统提示是客户端自己生成的，人发不出去
            Element::Tip { .. } => {
                return Err(Error::Unsupported("系统提示不是能发送的消息内容".into()));
            }
        })
    }

    /// 把一段自定义内容发到自己的「我的设备」，换出一条真实消息 id。
    ///
    /// 内核组装合并转发只认已有消息 id，自定义内容只能先落成一条消息；
    /// 落在自己跟自己的会话里，目标群里的人看不到这些临时消息。
    async fn stage_node(&self, node: &ForwardNode) -> Result<String> {
        let me = self
            .current()
            .await?
            .ok_or_else(|| Error::Protocol("取不到当前登录账号".into()))?;
        let contact = ContactId {
            scene: Scene::Private,
            peer: me.uin,
        };
        let peer = self.uid_of(me.uin).await?;

        let raw = self
            .call(
                "session",
                &["getMsgService", "generateMsgUniqueId"],
                json!([chat_type(contact.scene), stamp()]),
            )
            .await?;
        let msg_id = text(Some(&raw));
        let base: u128 = msg_id
            .parse()
            .map_err(|_| Error::Protocol(format!("内核未返回合法 msgId: {msg_id:?}")))?;
        let kernel = self
            .kernel_elements(&node.elements, base.saturating_sub(1), contact, &peer)
            .await?;
        let chat = json!({ "chatType": chat_type(contact.scene), "peerUid": &peer, "guildId": "" });
        let reply = self
            .call(
                "session",
                &["getMsgService", "sendMsg"],
                json!([&msg_id, chat, kernel, { "$map": {} }]),
            )
            .await?;
        let code = reply.get("result").and_then(Value::as_i64).unwrap_or(-1);
        if code != 0 {
            let err = reply
                .get("errMsg")
                .and_then(Value::as_str)
                .unwrap_or_default();
            return Err(Error::Protocol(format!(
                "自定义内容发不出去: result={code} {err}"
            )));
        }
        Ok(msg_id)
    }

    /// 商城表情的加密 key：`getMarketEmoticonEncryptKeys(表情包 id, [表情 id])`
    /// 回一张「表情 id → key」的表。
    ///
    /// 商城表情的 id 与 key 都是服务端下发的：key 拿不到时客户端只会画本地
    /// 兜底图（一个问号），所以这里宁可报错也不发一张空壳。
    async fn market_face_key(&self, package: &str, emoji: &str) -> Result<String> {
        let package: i64 = package.trim().parse().map_err(|_| {
            Error::Protocol(format!("商城表情要给数字的表情包 id，收到 {package:?}"))
        })?;
        if emoji.is_empty() {
            return Err(Error::Protocol("商城表情缺 emoji_id".into()));
        }
        let raw = self
            .call(
                "session",
                &["getMsgService", "getMarketEmoticonEncryptKeys"],
                json!([package, [emoji]]),
            )
            .await?;
        // 桥把 Map 摊成 `[[表情 id, key], …]`
        let key = raw
            .get("encryptKeyMap")
            .and_then(Value::as_array)
            .and_then(|pairs| {
                pairs.iter().find_map(|pair| {
                    let pair = pair.as_array()?;
                    (text(pair.first()) == emoji).then(|| text(pair.get(1)))
                })
            })
            .unwrap_or_default();
        if key.is_empty() {
            return Err(Error::Protocol(format!(
                "商城表情 {package}/{emoji} 取不到 key: {}",
                text(raw.get("errMsg"))
            )));
        }
        Ok(key)
    }

    /// 号码 → 内核 uid。@ 与私聊都要用 uid，号码只在好友名单和群服务里能换。
    async fn uid_of(&self, uin: Uin) -> Result<String> {
        if let Some(uid) = self.peers.lock().unwrap().get(&uin).cloned() {
            return Ok(uid);
        }
        let raw = self
            .call(
                "session",
                &["getGroupService", "getUidByUins"],
                json!([[uin.to_string()]]),
            )
            .await?;
        let uid = uid_pairs(raw.get("uids").unwrap_or(&raw))
            .into_iter()
            .find(|(found, _)| *found == uin)
            .map(|(_, uid)| uid)
            .ok_or_else(|| Error::Protocol(format!("{uin} 换不到 uid")))?;
        self.peers.lock().unwrap().insert(uin, uid.clone());
        Ok(uid)
    }

    /// 媒体来源 → 本地文件。落盘是阻塞活，扔进阻塞线程池，别堵运行时。
    async fn media_file(
        &self,
        source: &str,
        kind: media::Kind,
        hint: Option<&str>,
    ) -> Result<MediaFile> {
        let source = source.to_string();
        let hint = hint.map(str::to_string);
        tokio::task::spawn_blocking(move || {
            let path = media::materialize(&source, kind, hint.as_deref())?;
            let size = media::size_of(&path);
            let md5 = media::md5_of(&path);
            Ok::<_, Error>(MediaFile { path, size, md5 })
        })
        .await
        .map_err(|why| Error::Protocol(format!("媒体落盘失败: {why}")))?
    }

    /// 富媒体放置：路径由客户端算，文件由客户端搬。
    async fn place_media(
        &self,
        media: &MediaFile,
        element_type: i64,
        file_name: &str,
    ) -> Result<String> {
        let raw = self
            .call(
                "session",
                &["getMsgService", "getRichMediaFilePathForGuild"],
                json!([{
                    "md5HexStr": media.md5,
                    "fileName": file_name,
                    "elementType": element_type,
                    "elementSubType": 0,
                    "thumbSize": 0,
                    "needCreate": true,
                    "downloadType": 1,
                    "file_uuid": "",
                }]),
            )
            .await?;
        let placed = text(Some(&raw));
        if placed.is_empty() {
            return Err(Error::Protocol("客户端没给出富媒体目标路径".into()));
        }
        // 放不进去就发不出去，这一步失败要立刻停
        self.call(
            "util",
            &["copyFile"],
            json!([media.path.to_string_lossy(), placed]),
        )
        .await?;
        Ok(placed)
    }

    /// 让客户端给视频抽一帧当封面。
    ///
    /// 内核上传视频时封面要跟着一起传，缺了封面直接回 `rich media transfer failed`，
    /// 所以这一步失败就得停。抽帧是客户端的活：`createThumbnailImage` 读得懂视频、
    /// 按给定上限缩放，我们不碰解码。
    async fn video_thumb(&self, media: &MediaFile, placed: &str) -> Result<VideoThumb> {
        let path = thumb_path(placed, &media.md5);
        let out = path.to_string_lossy().into_owned();
        // 客户端放置时只建了 `Ori` 那半边，`Thumb` 目录得自己建
        if let Some(dir) = path.parent() {
            let dir = dir.to_path_buf();
            tokio::task::spawn_blocking(move || std::fs::create_dir_all(&dir))
                .await
                .map_err(|why| Error::Protocol(format!("建视频封面目录失败: {why}")))??;
        }
        let raw = self
            .call(
                "util",
                &["createThumbnailImage"],
                json!([
                    THUMB_SERVICE,
                    placed,
                    &out,
                    { "width": THUMB_LIMIT, "height": THUMB_LIMIT },
                    "png",
                    Value::Null,
                ]),
            )
            .await?;
        let code = raw.get("result").and_then(Value::as_i64).unwrap_or(-1);
        if code != 0 {
            return Err(Error::Protocol(format!(
                "客户端抽不出视频封面: result={code} {}",
                text(raw.get("errMsg"))
            )));
        }
        let probe = path.clone();
        let (size, md5) =
            tokio::task::spawn_blocking(move || (media::size_of(&probe), media::md5_of(&probe)))
                .await
                .map_err(|why| Error::Protocol(format!("读视频封面失败: {why}")))?;
        if size == 0 {
            return Err(Error::Protocol(format!("客户端没写出视频封面: {out}")));
        }
        // 封面是按视频原始分辨率抽的，它的宽高就是视频宽高；量尺寸也交给客户端的解码器
        let (width, height) = self.image_size(&path).await;
        Ok(VideoThumb {
            path: out,
            md5,
            size,
            width,
            height,
        })
    }

    async fn pic_element(
        &self,
        element_id: String,
        media: &MediaFile,
        sub_type: u8,
        summary: Option<&str>,
        width: Option<u32>,
        height: Option<u32>,
    ) -> Result<Value> {
        let name = media.file_name();
        let placed = self.place_media(media, 2, &name).await?;
        // 调用方给了就用给的，没给就问客户端量：宽高是 0 时客户端按 0×0 排版，
        // 缩略图会糊成一小团
        let (width, height) = match (width, height) {
            (Some(width), Some(height)) if width > 0 && height > 0 => (width, height),
            _ => self.image_size(&media.path).await,
        };
        Ok(json!({
            "elementType": 2,
            "elementId": element_id,
            "picElement": {
                "md5HexStr": media.md5,
                "fileSize": media.size.to_string(),
                "picWidth": width,
                "picHeight": height,
                "fileName": name,
                "sourcePath": placed,
                "original": true,
                "picType": 1000,
                "picSubType": sub_type,
                "fileUuid": "",
                "fileSubId": "",
                "thumbFileSize": 0,
                "summary": summary.unwrap_or_default(),
            }
        }))
    }

    async fn ptt_element(
        &self,
        element_id: String,
        media: &MediaFile,
        seconds: u32,
    ) -> Result<Value> {
        let name = media.file_name();
        let placed = self.place_media(media, 4, &name).await?;
        Ok(json!({
            "elementType": 4,
            "elementId": element_id,
            "pttElement": {
                "fileName": name,
                "filePath": placed,
                "md5HexStr": media.md5,
                "fileSize": media.size.to_string(),
                "duration": seconds.max(1),
                "formatType": 1,
                "voiceType": 1,
                "voiceChangeType": 0,
                "canConvert2Text": true,
                "waveAmplitudes": [0, 18, 9, 23, 16, 17, 16, 15, 44, 17, 24, 20, 14, 16, 12, 14],
                "fileSubId": "",
                "playState": 1,
                "autoConvertText": 0,
                "storeID": 0,
                "otherBusinessInfo": { "aiVoiceType": 0 },
            }
        }))
    }

    /// 引用：内核按 (会话, 消息 id) 回查序号与发送者，缺了这些字段客户端不认。
    async fn reply_element(
        &self,
        element_id: String,
        message_id: &str,
        contact: ContactId,
        peer: &str,
    ) -> Result<Value> {
        let raw = self
            .call(
                "session",
                &["getMsgService", "getMsgsByMsgId"],
                json!([target(contact, peer), [message_id]]),
            )
            .await?;
        let found = raw
            .get("msgList")
            .and_then(Value::as_array)
            .and_then(|list| list.first())
            .cloned()
            .unwrap_or(Value::Null);

        let seq = text(found.get("msgSeq"));
        let time = found.get("msgTime").and_then(Value::as_i64).unwrap_or(0);
        let sender_uid = text(found.get("senderUid"));
        let sender_uin = text(found.get("senderUin"));

        Ok(json!({
            "elementType": 7,
            "elementId": element_id,
            "replyElement": {
                "replayMsgId": message_id,
                // 查不到就用 id 顶上：客户端至少能显示一条引用
                "replayMsgSeq": if seq.is_empty() { message_id.to_string() } else { seq },
                "replayMsgTime": time.to_string(),
                "senderUid": sender_uid,
                "senderUin": sender_uin.clone(),
                "senderUinStr": sender_uin,
            }
        }))
    }
}

/// 已落盘的媒体。
struct MediaFile {
    path: PathBuf,
    size: u64,
    md5: String,
}

/// 视频封面：客户端抽出来的一帧。
///
/// 内核上传视频时封面要一起传，路径、指纹、大小、宽高缺一样都回
/// `rich media transfer failed`。
struct VideoThumb {
    /// 客户端数据目录里的封面路径（`Thumb\<视频 md5>_0.png`）
    path: String,
    md5: String,
    size: u64,
    /// 封面宽高：按原始分辨率抽的，也就是视频宽高
    width: u32,
    height: u32,
}

impl MediaFile {
    fn file_name(&self) -> String {
        self.path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "file".to_string())
    }

    /// 语音时长兜底：silk 大约 3KB/秒，估个够用的数就行。
    fn guess_seconds(&self) -> u32 {
        (self.size / 1024 / 3).max(1) as u32
    }
}

/// 媒体来源：`file` 像路径/直链就用它，否则退回 `url`。
fn pick_source(file: Option<&str>, url: Option<&str>, kind: &str) -> Result<String> {
    let usable = |value: &str| {
        !value.is_empty()
            && (value.starts_with("http")
                || value.starts_with("base64://")
                || value.starts_with("file://")
                || value.starts_with('/')
                || value.as_bytes().get(1) == Some(&b':')
                || value.contains('\\'))
    };
    if let Some(file) = file.filter(|file| usable(file)) {
        return Ok(file.to_string());
    }
    if let Some(url) = url.filter(|url| !url.is_empty()) {
        return Ok(url.to_string());
    }
    if let Some(file) = file.filter(|file| !file.is_empty()) {
        return Ok(file.to_string());
    }
    Err(Error::Protocol(format!("{kind}段既没有 file 也没有 url")))
}

/// 表情元素。`big` 走大表情通道（`faceType=2`）。
fn face_element(element_id: String, id: &str, big: bool) -> Value {
    let index: i64 = id.parse().unwrap_or(0);
    json!({
        "elementType": 6,
        "elementId": element_id,
        "faceElement": {
            "faceIndex": index,
            "faceType": if big { 2 } else { 1 },
            "faceText": format!("/{index}"),
            "sourceType": 1,
            "stickerType": 1,
            "resultId": "",
            "surrondType": 0,
        }
    })
}

/// 文本元素带上 @ 信息：`atType` 1=全体、2=某人；`at_uid` 是号码、`at_nt_uid` 是 uid。
fn at_element(
    element_id: String,
    content: &str,
    at_type: i64,
    at_uid: &str,
    at_nt_uid: &str,
) -> Value {
    let mut element = text_element(element_id, content);
    if let Some(text) = element
        .get_mut("textElement")
        .and_then(Value::as_object_mut)
    {
        text.insert("atType".into(), json!(at_type));
        // atUid 是号码、atNtUid 是 uid，两个都得给客户端才认
        text.insert("atUid".into(), json!(at_uid));
        text.insert("atNtUid".into(), json!(at_nt_uid));
    }
    element
}

/// 卡片元素：json 与 xml 都塞进 ark 的 `bytesData`。
fn ark_element(element_id: String, data: &str) -> Value {
    json!({
        "elementType": 10,
        "elementId": element_id,
        "arkElement": { "bytesData": data }
    })
}

fn markdown_element(element_id: String, content: &str) -> Value {
    json!({
        "elementType": 14,
        "elementId": element_id,
        "markdownElement": { "content": content }
    })
}

/// 商城表情。字段是客户端认的那几个，缺了会退化成空白气泡。
fn market_face_element(
    element_id: String,
    emoji_id: &str,
    emoji_package_id: &str,
    key: &str,
    summary: Option<&str>,
) -> Value {
    json!({
        "elementType": 11,
        "elementId": element_id,
        "marketFaceElement": {
            "emojiId": emoji_id,
            "emojiPackageId": emoji_package_id.parse::<i64>().unwrap_or(0),
            "key": key,
            "faceName": summary.unwrap_or_default(),
            "staticFacePath": "",
            "dynamicFacePath": "",
        }
    })
}

/// 视频封面的落脚点。
///
/// 客户端把视频原件放在 `…\Video\<月>\Ori\<md5>.mp4`，封面按约定放在隔壁
/// `Thumb\<md5>_0.png`。放置路径是客户端给的，照着它的目录换成 `Thumb`；
/// 认不出 `Ori` 就直接放同一目录。
fn thumb_path(placed: &str, md5: &str) -> PathBuf {
    let placed = Path::new(placed);
    let dir = placed.parent().unwrap_or_else(|| Path::new(""));
    let dir = match dir.file_name().and_then(|name| name.to_str()) {
        Some("Ori") => dir.parent().unwrap_or(dir).join("Thumb"),
        _ => dir.to_path_buf(),
    };
    dir.join(format!("{md5}_0.png"))
}

/// 视频元素。`filePath` 要给客户端数据目录里那份，`videoMd5` 是文件指纹（小写）；
/// 封面四件套（`thumbPath`/`thumbMd5`/`thumbSize`/`thumbWidth`/`thumbHeight`）缺一样
/// 内核就回 `rich media transfer failed`。宽高以量出来的封面为准，调用方给的只在
/// 量不到时兜底；`fileTime` 是时长（秒），客户端没有读本地视频时长的接口，只能留 0。
fn video_element(
    element_id: String,
    media: &MediaFile,
    placed: &str,
    video_md5: &str,
    thumb: &VideoThumb,
    width: Option<u32>,
    height: Option<u32>,
) -> Value {
    let width = if thumb.width > 0 {
        thumb.width
    } else {
        width.unwrap_or(0)
    };
    let height = if thumb.height > 0 {
        thumb.height
    } else {
        height.unwrap_or(0)
    };
    json!({
        "elementType": 5,
        "elementId": element_id,
        "videoElement": {
            "filePath": placed,
            "fileName": media.file_name(),
            "fileSize": media.size.to_string(),
            "videoMd5": video_md5,
            "videoUrl": "",
            "thumbPath": { "$map": { "0": &thumb.path } },
            "thumbMd5": &thumb.md5,
            "thumbSize": thumb.size,
            "thumbWidth": width,
            "thumbHeight": height,
            "fileTime": 0,
        }
    })
}

/// 文件元素的形状对齐 NapCat：只给文件名、所在文件夹、本地路径与大小。
///
/// 多写 `fileUuid`/`fileSubId`/`fileBizId`/`file10MMd5` 这些字段时，内核会把
/// `sendMsg` 的 Promise 一直挂着不兑现（消息其实已经发出去，调用方却等到桥超时），
/// 所以只留客户端真正用到的这四个字段。`folderId` 是群文件所在文件夹，空串是根目录。
fn file_element(
    element_id: String,
    media: &MediaFile,
    name: &str,
    size: Option<u64>,
    folder: &str,
) -> Value {
    json!({
        "elementType": 3,
        "elementId": element_id,
        "fileElement": {
            "fileName": if name.is_empty() { media.file_name() } else { name.to_string() },
            "folderId": folder,
            "filePath": media.path.to_string_lossy(),
            "fileSize": size.unwrap_or(media.size).to_string(),
        }
    })
}

/// 分享卡片（`com.tencent.structmsg` 的新闻模板）。
fn share_card(url: &str, title: &str, content: &str, image: Option<&str>) -> String {
    json!({
        "app": "com.tencent.structmsg",
        "desc": "新闻",
        "view": "news",
        "ver": "0.0.0.1",
        "prompt": format!("[分享]{}", if title.is_empty() { url } else { title }),
        "meta": {
            "news": {
                "action": "",
                "appid": 100951776,
                "appname": "腾讯新闻",
                "desc": content,
                "jumpUrl": url,
                "preview": image.unwrap_or_default(),
                "tag": "",
                "title": if title.is_empty() { url } else { title },
                "uin": 0,
            }
        },
        "config": { "ctime": now_ms() / 1000, "forward": true, "type": "normal", "token": "" }
    })
    .to_string()
}

/// 音乐卡片。QQ 音乐 / 网易云 / 虾米 走 `com.tencent.music.lua`。
fn music_card(music: &nekyra_core::Music) -> String {
    let title = music
        .title
        .clone()
        .unwrap_or_else(|| "音乐分享".to_string());
    let jump = music
        .url
        .clone()
        .or_else(|| music.audio.clone())
        .unwrap_or_default();
    json!({
        "app": "com.tencent.music.lua",
        "desc": "音乐",
        "view": "music",
        "ver": "0.0.0.1",
        "prompt": format!("[分享]{title}"),
        "meta": {
            "music": {
                "appid": 0,
                "desc": music.content.clone().unwrap_or_default(),
                "jumpUrl": jump,
                "musicUrl": music.audio.clone().unwrap_or_default(),
                "preview": music.image.clone().unwrap_or_default(),
                "tag": music.kind,
                "title": title,
            }
        },
        "config": { "ctime": now_ms() / 1000, "forward": true, "type": "normal", "token": "" }
    })
    .to_string()
}

/// 推荐好友 / 推荐群。
fn contact_card(kind: &str, id: &str) -> String {
    let group = kind.eq_ignore_ascii_case("group");
    let label = if group {
        "推荐群聊"
    } else {
        "推荐好友"
    };
    json!({
        "app": "com.tencent.contact.lua",
        "desc": "联系人",
        "view": "contact",
        "ver": "0.0.0.1",
        "prompt": format!("[{label}]{id}"),
        "meta": {
            "contact": {
                "action": "",
                "appid": 0,
                "avatar": format!("https://q2.qlogo.cn/headimg_dl?dst_uin={id}&spec=100"),
                "bizid": 0,
                "jumpUrl": if group {
                    format!("https://qun.qq.com/join.html?gc={id}")
                } else {
                    format!("https://qm.qq.com/cgi-bin/qm/qr?k={id}")
                },
                "nickname": id,
                "tag": label,
                "type": if group { "group" } else { "qq" },
                "uin": id,
            }
        },
        "config": { "ctime": now_ms() / 1000, "forward": true, "type": "normal", "token": "" }
    })
    .to_string()
}

/// 位置卡片。
fn location_card(lat: f64, lon: f64, title: &str, content: &str) -> String {
    json!({
        "app": "com.tencent.map",
        "desc": "地图",
        "view": "Location",
        "ver": "0.0.0.1",
        "prompt": format!("[位置]{}", if title.is_empty() { content } else { title }),
        "meta": {
            "Location.Search": {
                "desc": content,
                "jumpUrl": format!("https://apis.map.qq.com/uri/v1/marker?marker=coord:{lat},{lon};title:{}", if title.is_empty() { "位置" } else { title }),
                "latitude": lat.to_string(),
                "longitude": lon.to_string(),
                "title": title,
            }
        },
        "config": { "ctime": now_ms() / 1000, "forward": true, "type": "normal", "token": "" }
    })
    .to_string()
}

/// 内核的会话类型：群 2 / 私聊 1。
fn chat_type(scene: Scene) -> i64 {
    match scene {
        Scene::Group => 2,
        Scene::Private => 1,
    }
}

/// 内核要的会话对象：群聊还要带 guildId 占位。
fn target(contact: ContactId, peer: &str) -> Value {
    json!({ "chatType": chat_type(contact.scene), "peerUid": peer, "guildId": "" })
}

/// 发号器要的毫秒时间戳。同一毫秒连发会撞号，这里保证严格递增。
fn stamp() -> String {
    use std::sync::atomic::{AtomicI64, Ordering};
    static LAST: AtomicI64 = AtomicI64::new(0);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|gap| gap.as_millis() as i64)
        .unwrap_or(0);
    LAST.fetch_max(now, Ordering::SeqCst)
        .max(now)
        .saturating_add(1)
        .to_string()
}

/// 当前毫秒时刻。
fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|gap| gap.as_millis() as i64)
        .unwrap_or(0)
}

/// 内核报上来的发送终态。
#[derive(Clone, Copy, PartialEq, Eq)]
enum SendStatus {
    /// 发出去了：2 成功、3 成功（暂无会话内序号）
    Ok,
    /// 0 发送失败
    Failed,
}

/// 从一帧桥事件里认出「我们这条消息」的发送终态。
///
/// `onMsgInfoListUpdate` 成批推消息对象，每条带 `msgId` 与 `sendStatus`：
/// 0 失败、1 发送中、2 成功、3 成功（暂无序号）。没落定就返回 `None` 接着等。
fn send_status(payload: &Value, msg_id: &str) -> Option<SendStatus> {
    if payload.get("kind").and_then(Value::as_str) != Some("event")
        || payload.get("name").and_then(Value::as_str) != Some("onMsgInfoListUpdate")
    {
        return None;
    }
    let data = payload.get("data")?;
    let list = match data {
        Value::Array(list) => list.as_slice(),
        single => std::slice::from_ref(single),
    };
    for item in list {
        if text(item.get("msgId")) != msg_id {
            continue;
        }
        return match int(item.get("sendStatus")) {
            Some(2) | Some(3) => Some(SendStatus::Ok),
            Some(0) => Some(SendStatus::Failed),
            // 1 是还在发，其余值不认识：都当没落定
            _ => None,
        };
    }
    None
}

/// 好友名单摊平：回调按分类下发且分类可以嵌套，人都在 `buddyList` 里。
/// 顺手收一份 uin → uid：私聊发送只认 uid。
fn friends(data: &Value) -> (Vec<Contact>, HashMap<Uin, String>) {
    let mut out = Vec::new();
    let mut peers = HashMap::new();
    walk_friends(data, &mut out, &mut peers);
    (out, peers)
}

fn walk_friends(node: &Value, out: &mut Vec<Contact>, peers: &mut HashMap<Uin, String>) {
    match node {
        Value::Array(items) => items.iter().for_each(|item| walk_friends(item, out, peers)),
        Value::Object(map) => {
            if let Some(Value::Array(buddies)) = map.get("buddyList") {
                for buddy in buddies {
                    if let Some((contact, uid)) = friend(buddy) {
                        if let Some(uid) = uid {
                            peers.insert(contact.id.peer, uid);
                        }
                        out.push(contact);
                    }
                }
            }
            map.values().for_each(|item| walk_friends(item, out, peers));
        }
        _ => {}
    }
}

fn friend(buddy: &Value) -> Option<(Contact, Option<String>)> {
    let core = buddy.get("coreInfo")?;
    let uin = int(core.get("uin"))?;
    let nick = text(core.get("nick"));
    let contact = Contact {
        id: ContactId::private(uin),
        name: if nick.is_empty() {
            uin.to_string()
        } else {
            nick
        },
        remark: text_or_none(core.get("remark")),
    };
    Some((contact, text_or_none(core.get("uid"))))
}

fn group(node: &Value) -> Option<Contact> {
    let code = int(node.get("groupCode"))?;
    let name = text(node.get("groupName"));
    Some(Contact {
        id: ContactId::group(code),
        name: if name.is_empty() {
            code.to_string()
        } else {
            name
        },
        remark: None,
    })
}

/// 群消息设置里「收进群助手」的取值。
///
/// 实测（159 个群）：1 有 8 个、2 有 2 个、3 有 1 个、4 有 148 个。
/// 其中值为 2 的群全部不在最近会话里，正是客户端「摘走」的表现，
/// 用户也确认其中之一（955786856「兔」）在客户端的群助手里，所以取 2。
const ASSISTANT_MSG_MASK: i64 = 2;

/// 群消息设置：各版本字段名不一样，几个常见的都认一下。
fn group_msg_mask(node: &Value) -> Option<i64> {
    int(node.get("cmdUinMsgMask"))
        .or_else(|| int(node.get("msgMask")))
        .or_else(|| int(node.get("groupMsgMask")))
}

/// 成员资料在 `infos` 里：内核给的是 Map，桥把它摊成 `[[uid, 资料], ...]`。
fn members(result: &Value) -> Vec<Sender> {
    match result.get("infos") {
        Some(Value::Array(pairs)) => pairs
            .iter()
            .filter_map(|pair| member(pair.get(1)?))
            .collect(),
        Some(Value::Object(map)) => map.values().filter_map(member).collect(),
        _ => Vec::new(),
    }
}

/// uid → 号码的结果摊平：Map 摊成 `[[uid, 号码], …]`，也认 `{uid, uin}` 对象数组。
fn uin_pairs(node: &Value) -> Vec<(String, i64)> {
    match node {
        Value::Array(list) => list
            .iter()
            .filter_map(|item| match item {
                Value::Array(pair) => Some((text(pair.first()), int(pair.get(1))?)),
                other => Some((text(other.get("uid")), int(other.get("uin"))?)),
            })
            .filter(|(uid, _)| !uid.is_empty())
            .collect(),
        Value::Object(map) => map
            .iter()
            .filter_map(|(uid, uin)| Some((uid.clone(), int(Some(uin))?)))
            .collect(),
        _ => Vec::new(),
    }
}

/// 号码 → uid 的结果摊平。
///
/// 内核回的是 `[["号码", "uid"], …]`，顺序跟 `getUinByUids` 相反；两种顺序都兜住，
/// 认数组对、`{uin, uid}` 对象，也认 `{号码: uid}` 映射。
fn uid_pairs(node: &Value) -> Vec<(i64, String)> {
    match node {
        Value::Array(list) => list
            .iter()
            .filter_map(|item| match item {
                Value::Array(pair) => {
                    let first = pair.first();
                    let second = pair.get(1);
                    // 先按 [号码, uid] 认，认不出再按 [uid, 号码] 兜
                    match int(first) {
                        Some(uin) => Some((uin, text(second))),
                        None => Some((int(second)?, text(first))),
                    }
                }
                other => Some((int(other.get("uin"))?, text(other.get("uid")))),
            })
            .filter(|(_, uid)| !uid.is_empty())
            .collect(),
        Value::Object(map) => map
            .iter()
            .filter_map(|(uin, uid)| {
                let uin = uin.trim().parse::<i64>().ok()?;
                let uid = text(Some(uid));
                (!uid.is_empty()).then_some((uin, uid))
            })
            .collect(),
        _ => Vec::new(),
    }
}

fn member(profile: &Value) -> Option<Sender> {
    let uin = int(profile.get("uin"))?;
    let nick = text(profile.get("nick"));
    Some(Sender {
        uin,
        nickname: if nick.is_empty() {
            uin.to_string()
        } else {
            nick
        },
        card: text_or_none(profile.get("cardName")),
    })
}

fn text_element(element_id: String, content: &str) -> Value {
    json!({
        "elementType": 1,
        "elementId": element_id,
        "textElement": { "content": content, "atType": 0, "atUid": "", "atTList": [] },
    })
}

#[cfg(test)]
mod tests {
    // 测试名用中文描述，里面夹着 `elementType` 这类协议字段名，不算蛇形命名
    #![allow(non_snake_case)]

    use super::*;

    fn item(peer: &str, kind: i64) -> Value {
        json!({ "peerUid": peer, "chatType": kind })
    }

    #[test]
    fn 会话列表认裸数组() {
        let raw = json!([item("123", 2), item("u_x", 1)]);
        assert_eq!(recent_list(&raw).len(), 2);
    }

    #[test]
    fn 会话列表认包在字段里的() {
        let raw = json!({ "errCode": 0, "errMsg": "", "contactList": [item("123", 2)] });
        assert_eq!(recent_list(&raw).len(), 1);
    }

    #[test]
    fn 会话列表认回调的多段参数() {
        // `onRecentContactListChanged` 推的是「变更类型 + 列表」两段
        let raw = json!([0, [item("123", 2)]]);
        assert_eq!(recent_list(&raw).len(), 1);
    }

    #[test]
    fn 会话列表对不上形状就给空() {
        assert!(recent_list(&Value::Null).is_empty());
        assert!(recent_list(&json!({ "errCode": 0 })).is_empty());
        // 纯标量数组：既不是会话列表也不是参数组
        assert!(recent_list(&json!([1, 2, 3])).is_empty());
    }

    #[test]
    fn 号码换uid认内核的号码在前() {
        // 内核 `getUidByUins` 回的是 `[["号码", "uid"], …]`
        let raw = json!({
            "errCode": 0,
            "errMsg": "",
            "uids": [["3889756288", "u_OnS1y45z16rSLajdGGjLpw"]],
        });
        let pairs = uid_pairs(raw.get("uids").unwrap());
        assert_eq!(
            pairs,
            vec![(3889756288, "u_OnS1y45z16rSLajdGGjLpw".to_string())]
        );
    }

    #[test]
    fn 号码换uid两种顺序都认() {
        // 也兜住 `[uid, 号码]` 与 `{uin, uid}` 对象两种形态
        let raw = json!([["u_abc", "123"], { "uin": "456", "uid": "u_def" }]);
        assert_eq!(
            uid_pairs(&raw),
            vec![(123, "u_abc".to_string()), (456, "u_def".to_string())]
        );
    }

    /// 造一份媒体描述：路径按 Windows 风格给，`file_name` 才拆得出来。
    fn media(name: &str, size: u64) -> MediaFile {
        MediaFile {
            path: PathBuf::from(format!("C:/tmp/{name}")),
            size,
            md5: "md5-hex".into(),
        }
    }

    #[test]
    fn 文本元素是elementType1() {
        let element = text_element("1".into(), "hi");
        assert_eq!(element["elementType"], json!(1));
        assert_eq!(element["elementId"], json!("1"));
        assert_eq!(element["textElement"]["content"], json!("hi"));
        assert_eq!(element["textElement"]["atType"], json!(0));
        assert_eq!(element["textElement"]["atUid"], json!(""));
    }

    #[test]
    fn at元素在文本上补atType与atUid() {
        // 1 = @全体成员，没有具体对象，atUid/atNtUid 都留空
        let all = at_element("2".into(), "@全体成员 ", 1, "", "");
        assert_eq!(all["elementType"], json!(1));
        assert_eq!(all["textElement"]["content"], json!("@全体成员 "));
        assert_eq!(all["textElement"]["atType"], json!(1));
        assert_eq!(all["textElement"]["atUid"], json!(""));
        assert_eq!(all["textElement"]["atNtUid"], json!(""));

        // 2 = @某人，atUid 是号码、atNtUid 是 uid，缺 atNtUid 客户端只显示号码
        let one = at_element("3".into(), "@小明 ", 2, "123", "u_abc");
        assert_eq!(one["textElement"]["atType"], json!(2));
        assert_eq!(one["textElement"]["atUid"], json!("123"));
        assert_eq!(one["textElement"]["atNtUid"], json!("u_abc"));
    }

    #[test]
    fn 表情元素是elementType6并按大小表情区分faceType() {
        let big = face_element("4".into(), "178", true);
        assert_eq!(big["elementType"], json!(6));
        assert_eq!(big["elementId"], json!("4"));
        assert_eq!(big["faceElement"]["faceIndex"], json!(178));
        assert_eq!(big["faceElement"]["faceType"], json!(2));
        assert_eq!(big["faceElement"]["faceText"], json!("/178"));

        let small = face_element("5".into(), "1", false);
        assert_eq!(small["faceElement"]["faceIndex"], json!(1));
        assert_eq!(small["faceElement"]["faceType"], json!(1));
        // 不是数字的 id 退化成 0，不 panic
        let broken = face_element("6".into(), "abc", false);
        assert_eq!(broken["faceElement"]["faceIndex"], json!(0));
    }

    #[test]
    fn 卡片走ark通道markdown走elementType14() {
        let ark = ark_element("7".into(), "{\"app\":\"x\"}");
        assert_eq!(ark["elementType"], json!(10));
        assert_eq!(ark["arkElement"]["bytesData"], json!("{\"app\":\"x\"}"));

        let markdown = markdown_element("8".into(), "# 标题");
        assert_eq!(markdown["elementType"], json!(14));
        assert_eq!(markdown["markdownElement"]["content"], json!("# 标题"));
    }

    #[test]
    fn 商城表情是elementType11且字段齐全() {
        let face = market_face_element("9".into(), "e1", "12", "k1", Some("[表情]"));
        assert_eq!(face["elementType"], json!(11));
        assert_eq!(face["marketFaceElement"]["emojiId"], json!("e1"));
        assert_eq!(face["marketFaceElement"]["emojiPackageId"], json!(12));
        assert_eq!(face["marketFaceElement"]["key"], json!("k1"));
        assert_eq!(face["marketFaceElement"]["faceName"], json!("[表情]"));

        // 没给摘要时 faceName 是空串，不能是 null
        let bare = market_face_element("10".into(), "e2", "x", "k2", None);
        assert_eq!(bare["marketFaceElement"]["faceName"], json!(""));
        assert_eq!(bare["marketFaceElement"]["emojiPackageId"], json!(0));
    }

    #[test]
    fn 视频与文件元素带出路径与大小() {
        let thumb = VideoThumb {
            path: "C:/data/video/Thumb/abc123_0.png".into(),
            md5: "thumbmd5".into(),
            size: 4096,
            width: 620,
            height: 438,
        };
        let video = video_element(
            "11".into(),
            &media("a.mp4", 2048),
            "C:/data/video/Ori/a.mp4",
            "abc123",
            &thumb,
            None,
            None,
        );
        assert_eq!(video["elementType"], json!(5));
        assert_eq!(video["videoElement"]["fileName"], json!("a.mp4"));
        assert_eq!(video["videoElement"]["fileSize"], json!("2048"));
        // 路径用客户端数据目录里那份，不是源文件路径
        assert_eq!(
            video["videoElement"]["filePath"],
            json!("C:/data/video/Ori/a.mp4")
        );
        // 上传对账的文件指纹必须带上，缺了内核回 rich media transfer failed
        assert_eq!(video["videoElement"]["videoMd5"], json!("abc123"));
        // 封面四件套同样缺不得：路径（Map 里的 0 号键）、指纹、大小、宽高
        assert_eq!(
            video["videoElement"]["thumbPath"]["$map"]["0"],
            json!("C:/data/video/Thumb/abc123_0.png")
        );
        assert_eq!(video["videoElement"]["thumbMd5"], json!("thumbmd5"));
        assert_eq!(video["videoElement"]["thumbSize"], json!(4096));
        // 宽高以封面量出来的为准，调用方给的只在量不到时兜底
        assert_eq!(video["videoElement"]["thumbWidth"], json!(620));
        assert_eq!(video["videoElement"]["thumbHeight"], json!(438));
        let unmeasured = video_element(
            "12".into(),
            &media("a.mp4", 2048),
            "C:/data/video/Ori/a.mp4",
            "abc123",
            &VideoThumb {
                width: 0,
                height: 0,
                ..thumb
            },
            Some(320),
            Some(240),
        );
        assert_eq!(unmeasured["videoElement"]["thumbWidth"], json!(320));
        assert_eq!(unmeasured["videoElement"]["thumbHeight"], json!(240));

        // 封面路径按客户端的目录约定：Ori 换成隔壁的 Thumb，名字是 <md5>_0.png
        assert_eq!(
            thumb_path("C:/data/Video/2026-12/Ori/abc123.mp4", "abc123"),
            PathBuf::from("C:/data/Video/2026-12/Thumb/abc123_0.png")
        );
        assert_eq!(
            thumb_path("C:/tmp/abc123.mp4", "abc123"),
            PathBuf::from("C:/tmp/abc123_0.png")
        );

        let file = file_element(
            "12".into(),
            &media("b.bin", 1024),
            "改个名.txt",
            Some(99),
            "",
        );
        assert_eq!(file["elementType"], json!(3));
        assert_eq!(file["fileElement"]["fileName"], json!("改个名.txt"));
        assert_eq!(file["fileElement"]["fileSize"], json!("99"));
        assert_eq!(file["fileElement"]["folderId"], json!(""));

        // 没给名字就退回文件名，没给大小就用实际大小
        let unnamed = file_element("13".into(), &media("b.bin", 1024), "", None, "");
        assert_eq!(unnamed["fileElement"]["fileName"], json!("b.bin"));
        assert_eq!(unnamed["fileElement"]["fileSize"], json!("1024"));
    }

    #[test]
    fn 会话类型群为2私聊为1且目标带peerUid() {
        assert_eq!(chat_type(Scene::Group), 2);
        assert_eq!(chat_type(Scene::Private), 1);

        let group = target(ContactId::group(123), "u_group");
        assert_eq!(group["chatType"], json!(2));
        assert_eq!(group["peerUid"], json!("u_group"));
        assert_eq!(group["guildId"], json!(""));

        let private = target(ContactId::private(456), "u_123");
        assert_eq!(private["chatType"], json!(1));
        assert_eq!(private["peerUid"], json!("u_123"));
    }

    #[test]
    fn 分享音乐推荐位置卡片都是合法json() {
        let share = serde_json::from_str::<Value>(&share_card(
            "http://x/s",
            "标题",
            "摘要",
            Some("http://x/i.png"),
        ))
        .unwrap();
        assert_eq!(share["app"], json!("com.tencent.structmsg"));
        assert_eq!(share["view"], json!("news"));
        assert_eq!(share["meta"]["news"]["jumpUrl"], json!("http://x/s"));
        assert_eq!(share["meta"]["news"]["title"], json!("标题"));
        assert_eq!(share["meta"]["news"]["desc"], json!("摘要"));
        assert_eq!(share["meta"]["news"]["preview"], json!("http://x/i.png"));
        assert_eq!(share["prompt"], json!("[分享]标题"));

        // 标题为空时退回用链接当标题
        let bare = serde_json::from_str::<Value>(&share_card("http://x/s", "", "", None)).unwrap();
        assert_eq!(bare["meta"]["news"]["title"], json!("http://x/s"));

        let music = serde_json::from_str::<Value>(&music_card(&nekyra_core::Music {
            kind: "custom".into(),
            audio: Some("http://x/a.mp3".into()),
            title: Some("歌".into()),
            ..Default::default()
        }))
        .unwrap();
        assert_eq!(music["app"], json!("com.tencent.music.lua"));
        assert_eq!(music["view"], json!("music"));
        assert_eq!(music["meta"]["music"]["tag"], json!("custom"));
        assert_eq!(music["meta"]["music"]["title"], json!("歌"));
        assert_eq!(music["meta"]["music"]["musicUrl"], json!("http://x/a.mp3"));
        // 没有 url 时跳转链接退回音频直链
        assert_eq!(music["meta"]["music"]["jumpUrl"], json!("http://x/a.mp3"));

        let contact = serde_json::from_str::<Value>(&contact_card("group", "123")).unwrap();
        assert_eq!(contact["app"], json!("com.tencent.contact.lua"));
        assert_eq!(contact["meta"]["contact"]["type"], json!("group"));
        assert_eq!(contact["meta"]["contact"]["uin"], json!("123"));
        assert_eq!(
            contact["meta"]["contact"]["jumpUrl"],
            json!("https://qun.qq.com/join.html?gc=123")
        );

        let friend = serde_json::from_str::<Value>(&contact_card("qq", "456")).unwrap();
        assert_eq!(friend["meta"]["contact"]["type"], json!("qq"));
        assert_eq!(
            friend["meta"]["contact"]["jumpUrl"],
            json!("https://qm.qq.com/cgi-bin/qm/qr?k=456")
        );

        let location =
            serde_json::from_str::<Value>(&location_card(39.9, 116.4, "北京", "天安门")).unwrap();
        assert_eq!(location["app"], json!("com.tencent.map"));
        assert_eq!(location["view"], json!("Location"));
        assert_eq!(
            location["meta"]["Location.Search"]["latitude"],
            json!("39.9")
        );
        assert_eq!(
            location["meta"]["Location.Search"]["longitude"],
            json!("116.4")
        );
        assert_eq!(location["meta"]["Location.Search"]["title"], json!("北京"));
        assert_eq!(location["prompt"], json!("[位置]北京"));
    }

    #[test]
    fn 媒体来源优先路径再退直链() {
        // 直链与本地路径都能直接用
        assert_eq!(
            pick_source(Some("http://x/a.jpg"), Some("http://y/b.jpg"), "图片").unwrap(),
            "http://x/a.jpg"
        );
        assert_eq!(
            pick_source(Some("C:\\tmp\\a.jpg"), None, "图片").unwrap(),
            "C:\\tmp\\a.jpg"
        );
        // 光秃秃的文件名不算可用来源，退到 url
        assert_eq!(
            pick_source(Some("a.jpg"), Some("http://y/b.jpg"), "图片").unwrap(),
            "http://y/b.jpg"
        );
        // 只有不可用的 file 时也不至于报错，最后兜底用它
        assert_eq!(pick_source(Some("a.jpg"), None, "图片").unwrap(), "a.jpg");
        // 两边都没有才报错
        assert!(pick_source(None, None, "图片").is_err());
        assert!(pick_source(Some(""), Some(""), "图片").is_err());
    }
}
