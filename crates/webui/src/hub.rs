//! WebUI 的数据中枢。
//!
//! 三个来源：事件总线（消息、通知、请求）、登录流程（二维码与阶段）、
//! 客户端动作（联系人、发消息）。前两个在这里落成状态，第三个由路由直接转发。
//!
//! 状态都放在同一个 `Mutex` 之外的小锁里：读多写少，锁粒度小，浏览器那侧
//! 一次请求只碰一把锁，不会互相等。

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use serde::Deserialize;

use nekyra_core::{
    Account, Contact, ContactId, Element, Event, Message, QqntApi, RECENT_MAX, RECENT_PAGE,
    RecentContact, Scene, Sender,
};
use serde::Serialize;
use tokio::sync::{Notify, broadcast};

use crate::dto;

/// 每个会话滚动保留多少条实时消息：够翻一屏，也不会把内存吃掉。
const HISTORY_LIMIT: usize = 300;

/// 往上翻补进来的历史可以暂时超过滚动窗口，但不能无限涨。
///
/// 两者分开是因为裁剪方向相反：滚动窗口砍的是最老的，而翻页刚补进来的恰好
/// 就是最老的——只用 300 这一条线，翻一页就会被立刻裁掉，等于白翻。
const HISTORY_CAP: usize = 2_000;

/// 每个会话最多记多少条待读：只是给红点用，不必精确。
const UNREAD_LIMIT: u32 = 99;

/// 当前毫秒时刻：给「自己发出去的消息」盖时间戳用（对外仍是秒，跟
/// `msgTime` 同一把尺子，这里只是先取毫秒再整除）。
fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|span| span.as_millis() as i64)
        .unwrap_or(0)
}

/// 登录页要显示的状态。
#[derive(Debug, Clone, Default, Serialize)]
pub struct LoginSnapshot {
    /// `waiting` 等客户端就绪 / `scan` 有二维码待扫 / `online` 已登录 / `offline` 掉线
    pub phase: String,
    /// 二维码内容，前端自己画成图
    pub qrcode: Option<String>,
    /// 二维码过期时刻（秒级时间戳）
    pub expire_at: i64,
    /// 已登录的账号
    pub account: Option<Account>,
    /// 给用户看的一句话
    pub message: String,
}

impl LoginSnapshot {
    fn new(phase: &str, message: &str) -> Self {
        Self {
            phase: phase.to_string(),
            message: message.to_string(),
            ..Self::default()
        }
    }
}

/// 一条消息在网页上的样子。
#[derive(Debug, Clone, Serialize)]
pub struct ChatMessage {
    pub id: String,
    pub scene: Scene,
    pub peer: i64,
    pub sender: i64,
    pub nickname: String,
    /// 时间戳（秒，与内核 `msgTime` 同一把尺子）
    pub time: i64,
    /// 是不是自己发的：决定气泡靠哪边
    pub outgoing: bool,
    /// 纯文本摘要，列表与气泡兜底都用它
    pub text: String,
    /// 原样的消息元素，前端按类型渲染
    pub elements: Vec<Element>,
}

/// 会话列表里的一行。
#[derive(Debug, Clone, Serialize)]
pub struct ChatSummary {
    pub scene: Scene,
    pub peer: i64,
    pub name: String,
    pub last_text: String,
    pub last_time: i64,
    pub unread: u32,
    /// 置顶：客户端里置顶过的会话永远排在最前
    pub is_top: bool,
    /// 消息免打扰：来了消息不提醒，前端显示灰点而不是红点
    pub muted: bool,
    /// 收进群助手：归到「群助手」分组里，同样只显示灰点
    pub folded: bool,
}

/// 一批历史消息：回填时整段推给浏览器，省得一条一条地追加。
#[derive(Debug, Clone, Serialize)]
pub struct HistoryBatch {
    pub scene: Scene,
    pub peer: i64,
    /// 按时间升序（老的在前）
    pub messages: Vec<ChatMessage>,
}

/// 联系人快照：好友与群各一份。
#[derive(Debug, Clone, Default, Serialize)]
pub struct ContactsSnapshot {
    pub friends: Vec<Contact>,
    pub groups: Vec<Contact>,
}

impl ContactsSnapshot {
    /// 会话 → 显示名。群里显示群名，私聊优先备注。
    fn name_of(&self, contact: ContactId) -> Option<&str> {
        let list = match contact.scene {
            Scene::Group => &self.groups,
            Scene::Private => &self.friends,
        };
        let found = list.iter().find(|item| item.id == contact)?;
        Some(
            found
                .remark
                .as_deref()
                .filter(|remark| !remark.is_empty())
                .unwrap_or(&found.name),
        )
    }
}

/// 推给浏览器的一条事件。
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum UiEvent {
    /// 新消息
    Message { data: ChatMessage },
    /// 一批历史消息补进来了：整段替换该会话已显示的内容最省事
    History { data: HistoryBatch },
    /// 会话列表变了（置顶、未读、新会话）
    Chats { data: Vec<ChatSummary> },
    /// 系统提示（灰条）
    Notice { data: serde_json::Value },
    /// 请求：加好友、入群
    Request { data: serde_json::Value },
    /// 登录状态变了
    Login { data: LoginSnapshot },
    /// 联系人刷新完了
    Contacts { data: ContactsSnapshot },
}

/// 数据中枢。克隆只是复制 `Arc`，各处共享同一份状态。
#[derive(Clone)]
pub struct Hub {
    inner: Arc<Inner>,
}

struct Inner {
    login: Mutex<LoginSnapshot>,
    chats: Mutex<ChatStore>,
    contacts: Mutex<ContactsSnapshot>,
    /// 浏览器那侧的订阅者；没有订阅者时发送会失败，忽略即可
    tx: broadcast::Sender<UiEvent>,
    /// 当前登录账号，0 表示还不知道
    self_id: AtomicI64,
    /// 等后台去补预览的会话：中枢里一条消息都没有的那些
    pending: Mutex<VecDeque<ContactId>>,
    /// 已经排过队的会话：同一个会话不重复排，免得一遍遍白拉
    queued: Mutex<HashSet<ContactId>>,
    /// 队列里有新活了，叫一下后台任务
    wake: Notify,
    /// 已经向客户端要过多少个会话。
    ///
    /// 最近会话接口没有游标，「加载更多」只能把这个数加大重取整张表，
    /// 所以当前要到的量得记着，否则每次都会从头要同一批。
    recent_limit: AtomicU32,
    /// 群助手列表是否已经问过一遍。内核登录完成前那次调用会失败，得等会话
    /// 快照到了再补一次，所以用个标记记住「已经问到了」。
    assistant_done: AtomicBool,
}

#[derive(Default)]
struct ChatStore {
    /// 会话 → 最近的消息，按时间升序
    messages: HashMap<ContactId, VecDeque<ChatMessage>>,
    /// 会话 → 客户端给的最近会话：置顶、未读、最后活跃时刻只有这里有
    recent: HashMap<ContactId, RecentContact>,
    /// 本地数的未读：客户端那份没跟上时的补充
    unread: HashMap<ContactId, u32>,
    /// 会话 → 补好的预览。
    ///
    /// 客户端快照的摘要对图片、卡片、合并转发一律只给「[消息]」这种占位，
    /// 这里存我们自己拉到的最后一条真实消息的摘要；补好就落盘，重启后直接
    /// 用，不用再把每个会话重新问一遍。
    previews: HashMap<ContactId, Preview>,
    /// 收进「群助手」的群。客户端把这些群从最近会话里摘走了，快照里没有，
    /// 只能按群消息设置反查出来单独存一份。
    assistant: Vec<Contact>,
}

/// 补好的一句左栏预览：内容 + 那条消息的时间。
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Preview {
    text: String,
    time: i64,
}

/// 同时问几个会话的预览。
///
/// 一个个串行问，几百个会话要等几十秒；一次开太多又怕把桥打满。
const PREVIEW_CONCURRENCY: usize = 8;

/// 预览缓存放哪：跟着工作目录走，和配置、日志在同一层。
fn preview_file() -> std::path::PathBuf {
    std::env::current_dir()
        .unwrap_or_default()
        .join("cache")
        .join("previews.json")
}

impl Hub {
    pub fn new() -> Self {
        let (tx, _) = broadcast::channel(256);
        let hub = Self {
            inner: Arc::new(Inner {
                login: Mutex::new(LoginSnapshot::new("waiting", "正在连接客户端…")),
                chats: Mutex::new(ChatStore::default()),
                contacts: Mutex::new(ContactsSnapshot::default()),
                tx,
                self_id: AtomicI64::new(0),
                pending: Mutex::new(VecDeque::new()),
                queued: Mutex::new(HashSet::new()),
                wake: Notify::new(),
                recent_limit: AtomicU32::new(RECENT_PAGE),
                assistant_done: AtomicBool::new(false),
            }),
        };
        // 上次补好的预览先摆上：刷新页面、重启进程都能立刻有内容
        hub.load_previews();
        hub
    }

    /// 订阅浏览器事件流。
    pub fn subscribe(&self) -> broadcast::Receiver<UiEvent> {
        self.inner.tx.subscribe()
    }

    fn publish(&self, event: UiEvent) {
        // 没有浏览器连着时这里必然失败，不是错误
        let _ = self.inner.tx.send(event);
    }

    // ---- 会话列表加载更多 ----

    /// 当前已经向客户端要过多少个会话。
    pub fn recent_limit(&self) -> u32 {
        self.inner.recent_limit.load(Ordering::Relaxed)
    }

    /// 把要的会话数量加大一档，返回新的数量。
    ///
    /// 最近会话接口只有「最近 N 条」一个参数、没有游标：想看更早的会话只能
    /// 加大 N 重取整张表。已经到上限就不再涨，调用方据此判断「没有更多了」。
    pub fn bump_recent_limit(&self) -> u32 {
        let mut now = self.recent_limit();
        loop {
            let next = now.saturating_add(RECENT_PAGE).min(RECENT_MAX);
            match self.inner.recent_limit.compare_exchange(
                now,
                next,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => return next,
                // 另一个请求抢先加过一档：按它加完的量接着算，别把它的进度盖掉
                Err(seen) => now = seen,
            }
        }
    }

    // ---- 左栏预览补齐 ----

    /// 后台把「还没有真实预览的会话」补上最新一条。
    ///
    /// 客户端快照给的摘要（`msgAbstract`）只对纯文本消息靠谱：表情、卡片、
    /// 合并转发一律给「[消息]」这种占位。会话一多，左栏整片都是「[消息]」，
    /// 跟客户端完全对不上。这里把每个会话的最后一条真实消息拉回来存成预览。
    ///
    /// 以前是串行 60ms 一个，几百个会话要等几十秒，而且进程一重启全部重来；
    /// 现在几路并发一起问，补好就落盘，下次启动先读盘，只有真正缺的才去问。
    pub async fn run_summary_backfill(&self, api: Arc<dyn QqntApi>) {
        loop {
            // 一次取一小批并发问：串行一个个问，几百个会话要等几十秒
            let batch: Vec<ContactId> = {
                let mut pending = self.inner.pending.lock().unwrap();
                let take = pending.len().min(PREVIEW_CONCURRENCY);
                (0..take).filter_map(|_| pending.pop_front()).collect()
            };
            if batch.is_empty() {
                // 队列空了：顺手把群助手补一下。启动时这一问多半撞在内核还没
                // 登录完上，所以不能只在开头问一次，得等会话快照到了再试。
                if !self.inner.assistant_done.load(Ordering::Relaxed) {
                    match api.assistant_groups().await {
                        Ok(list) => {
                            self.inner.assistant_done.store(true, Ordering::Relaxed);
                            if !list.is_empty() {
                                self.set_assistant(list);
                            }
                        }
                        Err(error) => tracing::debug!(error = %error, "取群助手列表失败"),
                    }
                }
                // 队列空了先把最终状态推出去（最后可能剩不足一批的）
                self.publish(UiEvent::Chats { data: self.chats() });
                self.inner.wake.notified().await;
                continue;
            }
            let mut tasks = Vec::with_capacity(batch.len());
            for contact in batch {
                let api = Arc::clone(&api);
                tasks.push(tokio::spawn(async move {
                    (contact, api.history(contact, None, 1).await)
                }));
            }
            let mut filled = 0usize;
            for task in tasks {
                let Ok((contact, result)) = task.await else {
                    continue;
                };
                let Ok(list) = result else {
                    // 问不到就把它放回去，下次会话快照来了还能再试
                    self.inner.queued.lock().unwrap().remove(&contact);
                    continue;
                };
                // 内核回的是新→旧，第一条就是最新那条
                let Some(message) = list.into_iter().next() else {
                    self.inner.queued.lock().unwrap().remove(&contact);
                    continue;
                };
                let preview = Preview {
                    text: summary(&message.elements),
                    time: message.timestamp,
                };
                self.inner
                    .chats
                    .lock()
                    .unwrap()
                    .previews
                    .insert(contact, preview);
                filled += 1;
            }
            if filled > 0 {
                // 中枢变了，整张列表重推一遍，前端那些行的预览就更新了
                self.publish(UiEvent::Chats { data: self.chats() });
                self.save_previews();
            }
        }
    }

    /// 预览落盘：重启后不用再把每个会话重新问一遍。
    fn save_previews(&self) {
        let list: Vec<(ContactId, Preview)> = {
            let store = self.inner.chats.lock().unwrap();
            store
                .previews
                .iter()
                .map(|(contact, preview)| (*contact, preview.clone()))
                .collect()
        };
        let path = preview_file();
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        match serde_json::to_string(&list) {
            Ok(text) => {
                if let Err(error) = std::fs::write(&path, text) {
                    tracing::debug!(error = %error, "预览缓存写不进去");
                }
            }
            Err(error) => tracing::debug!(error = %error, "预览缓存序列化失败"),
        }
    }

    /// 记下「收进群助手」的群，并把它们的预览排进补齐队列。
    pub fn set_assistant(&self, list: Vec<Contact>) {
        {
            let mut store = self.inner.chats.lock().unwrap();
            store.assistant = list;
            // 锁顺序跟 ingest 保持一致：先 chats 再 pending/queued，免得两边互等
            let mut pending = self.inner.pending.lock().unwrap();
            let mut queued = self.inner.queued.lock().unwrap();
            let ids: Vec<ContactId> = store.assistant.iter().map(|contact| contact.id).collect();
            for id in ids {
                let known = store.messages.contains_key(&id) || store.previews.contains_key(&id);
                if !known && queued.insert(id) {
                    pending.push_back(id);
                }
            }
            if !pending.is_empty() {
                self.inner.wake.notify_one();
            }
        }
        self.publish(UiEvent::Chats { data: self.chats() });
    }

    /// 启动时把上次补好的预览读回来。
    fn load_previews(&self) {
        let Ok(text) = std::fs::read_to_string(preview_file()) else {
            return;
        };
        let Ok(list) = serde_json::from_str::<Vec<(ContactId, Preview)>>(&text) else {
            // 文件坏了就当没有，重新补一遍即可，不要因此起不来
            tracing::debug!("预览缓存读不动，忽略");
            return;
        };
        let mut store = self.inner.chats.lock().unwrap();
        for (contact, preview) in list {
            store.previews.insert(contact, preview);
        }
    }

    // ---- 登录状态 ----

    pub fn login(&self) -> LoginSnapshot {
        self.inner.login.lock().unwrap().clone()
    }

    /// 换一个阶段，顺手清掉过期的二维码。
    pub fn set_phase(&self, phase: &str, message: &str) {
        let snapshot = {
            let mut login = self.inner.login.lock().unwrap();
            login.phase = phase.to_string();
            login.message = message.to_string();
            if phase != "scan" {
                login.qrcode = None;
                login.expire_at = 0;
            }
            login.clone()
        };
        self.publish(UiEvent::Login { data: snapshot });
    }

    /// 拿到一张新二维码。
    pub fn set_qr(&self, url: String, expire_at: i64) {
        let snapshot = {
            let mut login = self.inner.login.lock().unwrap();
            login.phase = "scan".to_string();
            login.qrcode = Some(url);
            login.expire_at = expire_at;
            login.message = "请用手机 QQ 扫码登录".to_string();
            login.clone()
        };
        self.publish(UiEvent::Login { data: snapshot });
    }

    /// 登录成功。
    pub fn set_account(&self, account: Account) {
        self.inner.self_id.store(account.uin, Ordering::Relaxed);
        let snapshot = {
            let mut login = self.inner.login.lock().unwrap();
            login.phase = "online".to_string();
            login.qrcode = None;
            login.expire_at = 0;
            login.message = "已登录".to_string();
            login.account = Some(account);
            login.clone()
        };
        self.publish(UiEvent::Login { data: snapshot });
    }

    /// 掉线：保留账号，等重新登录。
    pub fn set_offline(&self, message: &str) {
        let snapshot = {
            let mut login = self.inner.login.lock().unwrap();
            login.phase = "offline".to_string();
            login.message = message.to_string();
            login.clone()
        };
        self.publish(UiEvent::Login { data: snapshot });
    }

    pub fn self_id(&self) -> i64 {
        self.inner.self_id.load(Ordering::Relaxed)
    }

    // ---- 联系人 ----

    /// 中枢里攒下的消息总数：控制台「总览」用，看这进程到底干了多少活。
    pub fn message_total(&self) -> usize {
        let store = self.inner.chats.lock().unwrap();
        store.messages.values().map(|list| list.len()).sum()
    }

    pub fn contacts(&self) -> ContactsSnapshot {
        self.inner.contacts.lock().unwrap().clone()
    }

    pub fn set_contacts(&self, contacts: ContactsSnapshot) {
        *self.inner.contacts.lock().unwrap() = contacts.clone();
        self.publish(UiEvent::Contacts { data: contacts });
    }

    // ---- 消息 ----

    /// 吃一条总线事件：消息落进历史，三类事件都推给浏览器。
    pub fn ingest(&self, event: Event) {
        match event {
            Event::Message(message) => {
                let chat = self.chat_of(message);
                self.remember(chat.clone(), true);
                self.publish(UiEvent::Message { data: chat });
            }
            // 历史是「补显示」：插到它该在的位置，不造红点，也不逐条推气泡——
            // 一条条推会以到达顺序追加，历史就跑到实时消息后面去了
            Event::History(list) => {
                let Some(contact) = list.first().map(|message| message.contact) else {
                    return;
                };
                let batch: Vec<ChatMessage> = list
                    .into_iter()
                    .map(|message| self.chat_of(message))
                    .collect();
                for chat in &batch {
                    self.remember(chat.clone(), false);
                }
                self.publish(UiEvent::History {
                    data: HistoryBatch {
                        scene: contact.scene,
                        peer: contact.peer,
                        messages: batch,
                    },
                });
            }
            // 会话快照：置顶、未读、最后活跃时刻一并换新，然后整张列表推一遍
            Event::Recent(list) => {
                {
                    let mut store = self.inner.chats.lock().unwrap();
                    let mut pending = self.inner.pending.lock().unwrap();
                    let mut queued = self.inner.queued.lock().unwrap();
                    for item in list {
                        // 已经有真实内容的不用再问：中枢里存过消息，或者上次已经补好
                        let known = store.messages.contains_key(&item.id)
                            || store.previews.contains_key(&item.id);
                        if !known && queued.insert(item.id) {
                            pending.push_back(item.id);
                            self.inner.wake.notify_one();
                        }
                        store.recent.insert(item.id, item);
                    }
                }
                self.publish(UiEvent::Chats { data: self.chats() });
            }
            Event::Notice(notice) => self.publish(UiEvent::Notice {
                data: dto::notice(&notice),
            }),
            Event::Request(request) => self.publish(UiEvent::Request {
                data: dto::request(&request),
            }),
        }
    }

    /// 记一条「我们自己经接口发出去」的消息。
    ///
    /// 客户端不会把我们发出去的消息再推一遍事件，网页那侧等不到气泡，看起来
    /// 就像「发出去了但聊天里看不到」。所以发成功之后得自己补一条：落进历史
    /// 再推给浏览器。自己发的不造红点；同一 id 后到的事件会整条覆盖
    /// （`remember` 以 id 为唯一键），不会变成两条。
    pub fn record_sent(&self, contact: ContactId, id: String, elements: Vec<Element>) {
        let nickname = self
            .inner
            .login
            .lock()
            .unwrap()
            .account
            .as_ref()
            .map(|account| account.nickname.clone())
            .unwrap_or_default();
        let message = Message {
            id,
            seq: 0,
            contact,
            sender: Sender {
                uin: self.self_id(),
                nickname,
                card: None,
            },
            elements,
            timestamp: now_ms() / 1000,
        };
        let chat = self.chat_of(message);
        self.remember(chat.clone(), false);
        self.publish(UiEvent::Message { data: chat });
    }

    /// 统一消息 → 网页上的样子。
    pub(crate) fn chat_of(&self, message: Message) -> ChatMessage {
        let self_id = self.self_id();
        let text = summary(&message.elements);
        ChatMessage {
            id: message.id,
            scene: message.contact.scene,
            peer: message.contact.peer,
            sender: message.sender.uin,
            nickname: message.sender.nickname,
            time: message.timestamp,
            outgoing: message.sender.uin == self_id && self_id != 0,
            text,
            elements: message.elements,
        }
    }

    /// 存一条消息。
    ///
    /// 以 `id` 为唯一键：同 id 已经在就整条换成新的——实时那份比历史那份全，
    /// 后到的实时消息该盖掉先到的历史版本。新消息按时间插到该在的位置，
    /// 历史补进来时才不会全堆在末尾；`unread` 只有实时消息才加，历史不造红点。
    fn remember(&self, message: ChatMessage, unread: bool) {
        let contact = ContactId {
            scene: message.scene,
            peer: message.peer,
        };
        let mut store = self.inner.chats.lock().unwrap();
        let list = store.messages.entry(contact).or_default();
        if let Some(slot) = list.iter_mut().find(|seen| seen.id == message.id) {
            *slot = message;
            return;
        }
        // 绝大多数是实时消息：比末尾新，`position` 找不到就接在最后
        let at = list
            .iter()
            .position(|old| old.time > message.time)
            .unwrap_or(list.len());
        // 插在末尾就是实时消息，按滚动窗口裁；插在中间是往上翻补进来的历史，
        // 留到硬顶再裁
        let newest = at == list.len();
        list.insert(at, message);
        let limit = if newest { HISTORY_LIMIT } else { HISTORY_CAP };
        while list.len() > limit {
            list.pop_front();
        }
        if unread {
            let count = store.unread.entry(contact).or_insert(0);
            *count = count.saturating_add(1).min(UNREAD_LIMIT);
        }
    }

    /// 会话列表：置顶的在前，其余按最后活跃时间倒序。
    ///
    /// 两个来源合起来：本地攒下的消息（内容新鲜），加上客户端给的最近会话
    /// （带置顶、未读，还有「一句都没说过」的空会话）。
    pub fn chats(&self) -> Vec<ChatSummary> {
        let contacts = self.contacts();
        let store = self.inner.chats.lock().unwrap();
        // 群助手里的群不在最近会话里，单独记着，下面按这个集合补条目
        let assistant: HashSet<ContactId> =
            store.assistant.iter().map(|contact| contact.id).collect();
        let mut keys: Vec<ContactId> = store.messages.keys().copied().collect();
        keys.extend(
            store
                .recent
                .keys()
                .filter(|id| !store.messages.contains_key(id))
                .copied(),
        );
        keys.extend(
            assistant
                .iter()
                .filter(|id| !store.messages.contains_key(id) && !store.recent.contains_key(id))
                .copied(),
        );
        let mut list: Vec<ChatSummary> = keys
            .into_iter()
            .map(|contact| {
                let last = store.messages.get(&contact).and_then(|list| list.back());
                let recent = store.recent.get(&contact);
                // 中枢最后一条 vs 客户端快照，谁更新听谁的：中枢更旧说明这个会话
                // 有新消息还没进网页（离线期间到的），这时预览必须用客户端的摘要，
                // 否则左栏会一直停在旧的那句上。
                let fresh = match (last, recent) {
                    (Some(message), Some(item)) if message.time < item.last_time => None,
                    _ => last,
                };
                ChatSummary {
                    scene: contact.scene,
                    peer: contact.peer,
                    name: contacts
                        .name_of(contact)
                        .filter(|name| !name.is_empty())
                        .map(str::to_string)
                        .or_else(|| {
                            recent
                                .map(|item| item.name.clone())
                                .filter(|name| !name.is_empty())
                        })
                        .unwrap_or_else(|| contact.peer.to_string()),
                    last_text: match fresh {
                        Some(message) => message.text.clone(),
                        None => store
                            .previews
                            .get(&contact)
                            .map(|preview| preview.text.clone())
                            .filter(|text| !text.is_empty())
                            .or_else(|| {
                                recent
                                    .map(|item| item.last_text.clone())
                                    .filter(|text| !text.is_empty())
                            })
                            .or_else(|| last.map(|message| message.text.clone()))
                            .unwrap_or_default(),
                    },
                    last_time: match fresh {
                        Some(message) => message.time,
                        None => recent
                            .map(|item| item.last_time)
                            .or_else(|| store.previews.get(&contact).map(|preview| preview.time))
                            .or_else(|| last.map(|message| message.time))
                            .unwrap_or(0),
                    },
                    // 未读取两边的大者：客户端知道登录前的，本地知道刚到的
                    unread: store
                        .unread
                        .get(&contact)
                        .copied()
                        .unwrap_or(0)
                        .max(recent.map(|item| item.unread).unwrap_or(0)),
                    is_top: recent.map(|item| item.top).unwrap_or(false),
                    muted: recent.map(|item| item.muted).unwrap_or(false),
                    // 快照里标的，或者是从群列表按消息设置反查出来的群助手群
                    folded: recent.map(|item| item.folded).unwrap_or(false)
                        || assistant.contains(&contact),
                }
            })
            .collect();
        list.sort_by(|left, right| {
            right
                .is_top
                .cmp(&left.is_top)
                .then(right.last_time.cmp(&left.last_time))
        });
        list
    }

    /// 一个会话的历史消息。
    pub fn history(&self, contact: ContactId) -> Vec<ChatMessage> {
        let store = self.inner.chats.lock().unwrap();
        store
            .messages
            .get(&contact)
            .map(|list| list.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// 置顶结果已经写进客户端了，这里把本地那份对齐并推一遍列表。
    pub fn set_top(&self, contact: ContactId, top: bool) {
        {
            let mut store = self.inner.chats.lock().unwrap();
            let entry = store
                .recent
                .entry(contact)
                .or_insert_with(|| RecentContact {
                    id: contact,
                    name: String::new(),
                    last_time: 0,
                    unread: 0,
                    top,
                    muted: false,
                    folded: false,
                    last_text: String::new(),
                });
            entry.top = top;
        }
        self.publish(UiEvent::Chats { data: self.chats() });
    }

    /// 前端打开会话时清零未读。
    pub fn mark_read(&self, contact: ContactId) {
        let mut store = self.inner.chats.lock().unwrap();
        store.unread.remove(&contact);
        // 客户端那份也要清零：否则下一次会话快照一到，红点又冒出来
        if let Some(recent) = store.recent.get_mut(&contact) {
            recent.unread = 0;
        }
    }
}

impl Default for Hub {
    fn default() -> Self {
        Self::new()
    }
}

/// 消息元素的纯文本摘要。
///
/// 只求「列表里能看出是哪条」：图片、语音这些给个方括号标签就够了，
/// 真要看内容前端会按元素类型渲染。
fn summary(elements: &[Element]) -> String {
    let mut text = String::new();
    for element in elements {
        match element {
            Element::Text { text: body } => text.push_str(body),
            Element::At { uin, name } => {
                text.push('@');
                text.push_str(name.as_deref().unwrap_or(&uin.to_string()));
            }
            Element::MentionAll => text.push_str("@全体成员"),
            Element::Face { .. } => text.push_str("[表情]"),
            Element::Image { summary, .. } => text.push_str(summary.as_deref().unwrap_or("[图片]")),
            Element::Voice { .. } => text.push_str("[语音]"),
            Element::Video { summary, .. } => text.push_str(summary.as_deref().unwrap_or("[视频]")),
            Element::File { name, .. } => {
                text.push_str("[文件] ");
                text.push_str(name);
            }
            Element::Json { .. } | Element::Xml { .. } => text.push_str("[卡片]"),
            Element::Poke { .. } => text.push_str("[戳一戳]"),
            Element::Dice { .. } => text.push_str("[骰子]"),
            Element::Rps { .. } => text.push_str("[猜拳]"),
            Element::Mface { summary, .. } => {
                text.push_str(summary.as_deref().unwrap_or("[表情包]"))
            }
            Element::Markdown { content } => text.push_str(content),
            // 系统提示本身就是一句人话；戳一戳这类灰条正文里是号码占位，
            // 列表预览没有换昵称的上下文，用不带号码的 brief
            Element::Tip { text: body, brief } => text.push_str(brief.as_deref().unwrap_or(body)),
            Element::Music(music) => {
                text.push_str("[音乐] ");
                text.push_str(music.title.as_deref().unwrap_or(""));
            }
            Element::Contact { .. } => text.push_str("[推荐]"),
            Element::Location { title, .. } => {
                text.push_str("[位置] ");
                text.push_str(title);
            }
            Element::Share { .. } => text.push_str("[链接]"),
            Element::Forward { .. } => text.push_str("[合并转发]"),
            Element::Anonymous { .. } | Element::Reply { .. } => {}
        }
    }
    text.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use nekyra_core::{Message, Sender};

    fn message(id: &str, peer: i64, sender: i64, body: &str) -> Event {
        Event::Message(Message {
            id: id.to_string(),
            seq: 0,
            contact: ContactId::group(peer),
            sender: Sender {
                uin: sender,
                nickname: "小明".to_string(),
                card: None,
            },
            elements: vec![Element::Text {
                text: body.to_string(),
            }],
            timestamp: 1_700_000_000,
        })
    }

    /// 指定时刻的一条消息：排序类断言要靠它把先后拉开。
    fn at(id: &str, peer: i64, nickname: &str, time: i64) -> Message {
        Message {
            id: id.to_string(),
            seq: 0,
            contact: ContactId::group(peer),
            sender: Sender {
                uin: 777,
                nickname: nickname.to_string(),
                card: None,
            },
            elements: vec![Element::Text {
                text: id.to_string(),
            }],
            timestamp: time,
        }
    }

    #[test]
    fn 消息进历史并推出事件() {
        let hub = Hub::new();
        hub.set_account(Account {
            uin: 1001,
            nickname: "我".to_string(),
        });
        let mut rx = hub.subscribe();
        hub.ingest(message("1", 555, 777, "你好"));
        hub.ingest(message("2", 555, 1001, "自己说的"));

        let list = hub.history(ContactId::group(555));
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].text, "你好");
        assert!(!list[0].outgoing);
        // 自己发的不算「别人说的话」
        assert!(list[1].outgoing);

        let chats = hub.chats();
        assert_eq!(chats.len(), 1);
        assert_eq!(chats[0].peer, 555);
        assert_eq!(chats[0].last_text, "自己说的");

        // 两条都推给了订阅者
        let mut count = 0;
        while rx.try_recv().is_ok() {
            count += 1;
        }
        assert_eq!(count, 2);
    }

    #[test]
    fn 同一条消息不会记两遍() {
        let hub = Hub::new();
        hub.ingest(message("9", 555, 777, "只该有一条"));
        hub.ingest(message("9", 555, 777, "只该有一条"));
        assert_eq!(hub.history(ContactId::group(555)).len(), 1);
    }

    #[test]
    fn 联系人名优先用备注() {
        let hub = Hub::new();
        hub.set_contacts(ContactsSnapshot {
            friends: vec![Contact {
                id: ContactId::private(777),
                name: "网名".to_string(),
                remark: Some("备注名".to_string()),
            }],
            groups: Vec::new(),
        });
        hub.ingest(Event::Message(Message {
            id: "3".to_string(),
            seq: 0,
            contact: ContactId::private(777),
            sender: Sender {
                uin: 777,
                nickname: "网名".to_string(),
                card: None,
            },
            elements: vec![Element::Text {
                text: "在吗".to_string(),
            }],
            timestamp: 1_700_000_100,
        }));
        assert_eq!(hub.chats()[0].name, "备注名");
    }

    #[test]
    fn 打开会话就清未读() {
        let hub = Hub::new();
        hub.ingest(message("1", 555, 777, "一"));
        assert_eq!(hub.chats()[0].unread, 1);
        hub.mark_read(ContactId::group(555));
        assert_eq!(hub.chats()[0].unread, 0);
    }

    #[test]
    fn 历史插到该在的位置且不造红点() {
        let hub = Hub::new();
        // 启动那几秒实时消息先到，历史随后才回填完
        hub.ingest(Event::Message(at("3", 555, "实时", 3_000)));
        hub.ingest(Event::History(vec![
            at("1", 555, "老", 1_000),
            at("2", 555, "中", 2_000),
        ]));

        let ids: Vec<String> = hub
            .history(ContactId::group(555))
            .into_iter()
            .map(|m| m.id)
            .collect();
        assert_eq!(ids, vec!["1", "2", "3"]);
        // 未读只算实时那条：历史是「补显示」，不该冒出 3 个红点
        assert_eq!(hub.chats()[0].unread, 1);
    }

    #[test]
    fn 实时消息盖掉同一条历史() {
        let hub = Hub::new();
        hub.ingest(Event::History(vec![at("7", 555, "历史版", 1_000)]));
        hub.ingest(Event::Message(at("7", 555, "实时版", 1_000)));

        let list = hub.history(ContactId::group(555));
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].nickname, "实时版");
    }

    #[test]
    fn 置顶的会话排在最前() {
        let hub = Hub::new();
        hub.ingest(Event::Message(at("1", 555, "旧", 1_000)));
        hub.ingest(Event::Message(at("2", 666, "新", 2_000)));
        // 666 更活跃，本来在前
        assert_eq!(hub.chats()[0].peer, 666);

        hub.set_top(ContactId::group(555), true);
        assert_eq!(hub.chats()[0].peer, 555);
        assert!(hub.chats()[0].is_top);
    }
}
