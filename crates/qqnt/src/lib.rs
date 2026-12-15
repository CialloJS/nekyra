//! QQNT 接管层。
//!
//! 不实现协议、不碰加密、不碰签名：客户端自己已经会做的事才是唯一的实现。
//! 做法是把它借出来：
//!   - 私有模块代理让客户端主进程 `require` 到我们的桥，桥只提供「按路径调用」；
//!   - 一条回环通道把调用与回调搬回宿主，动作语义全在 Rust 侧；
//!   - 被签名保护的文件一个字节都不改，删掉投放的东西即恢复原状。

pub mod bridge;
pub mod deploy;
pub mod driver;
pub mod forge;
pub mod media;
pub mod names;
pub mod parse;
pub mod sysmsg;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use nekyra_config::QqntConfig;
use nekyra_core::{Bus, Error, Event, Result};
use tokio::sync::{broadcast, watch};

pub use bridge::Channel;
pub use driver::{AccountEntry, Driver};

/// 接管会话：一条回环通道 + 一个能力实现。
#[derive(Clone)]
pub struct Qqnt {
    pub channel: Arc<Channel>,
    pub driver: Arc<Driver>,
    /// 重新拉起客户端要用的东西：退出登录会把进程请退，回登录页前得再拉一个。
    boot: Arc<Boot>,
    /// 客户端是否已经可用：登录完成且消息监听挂上了。
    ready: watch::Sender<bool>,
}

/// 拉起客户端所需的全部信息。
struct Boot {
    exe: PathBuf,
    instance: PathBuf,
    args: Vec<String>,
    silent: bool,
}

/// 多久没消息就怀疑监听掉了，重挂一次。
const QUIET: Duration = Duration::from_secs(60);

/// 连着重挂都没消息时，间隔翻倍到这个数为止。
const MAX_QUIET: Duration = Duration::from_secs(1800);

/// 回填多少个会话、每个会话补多少条。
///
/// 网页要的是「打开就能看见上下文」，不是「把聊天记录全搬一遍」：几十条足够
/// 铺满一屏，再多只是白等一趟桥。要更早的走按会话翻历史那条路。
const BACKFILL_CHATS: usize = 24;

/// 每个会话回填的条数。
const BACKFILL_COUNT: u32 = 30;

/// 会话列表空或服务没就绪时，最多等多久。
///
/// 刚登录那几秒会话服务还没起来（回执是 `msg service is nullptr`，或者服务对象
/// 干脆还是空的），第一次基本必空。等多久没有准数：机器慢、账号好友多的时候
/// 十几秒才同步完也正常，所以按截止时间轮询，而不是数次数。
const BACKFILL_DEADLINE: Duration = Duration::from_secs(60);

/// 两次重问之间隔多久：够客户端把会话列表同步下来，又不至于把启动拖长。
const BACKFILL_PAUSE: Duration = Duration::from_millis(1500);

/// 一次最多问多少个 uid：载荷里一批灰条也就几个人，问多了白等一趟桥。
const ASK_LIMIT: usize = 32;

/// 启动时先给「已经在跑」的客户端多长窗口去连桥。
///
/// 上一次拉起的客户端还活着的话，它带着我们的注入，端口一开就会自己连回来
/// （桥断开后每秒重试一次）。连上就复用，绝不重新拉起 —— 客户端每启动一次都要
/// 先把登录界面画出来，哪怕下一秒自动登录，用户也会看见它闪一下；更要命的是
/// 同一份 profile 上跑两个实例会互相把对方踢下线，会话服务跟着变成
/// `msg service is nullptr`，会话列表就永远拉不到了。
///
/// 所以这里宁可多等几秒：`instances()` 认不出我们那个实例（客户端主进程的命令行
/// 读不出来，实测 `Win32_Process.CommandLine` 也是空的），桥自己连上来才是
/// 「它确实还活着」的唯一可靠证据。窗口要盖住桥的重连间隔 —— 新版是 1 秒，
/// 但客户端里装着的可能还是旧版（3 秒），所以留 5 秒。
const REUSE_WAIT_MS: u64 = 5_000;

/// 把载荷里没见过的 uid 问成号码。
///
/// 灰条、入群申请只带 `u_xxx`，OneBot 的 `user_id` 要的是号码；换算失败
/// 不影响其余字段，解析照旧进行，只是那个号码留 0。
async fn resolve(driver: &Driver, payload: &serde_json::Value) {
    let gaps = names::gaps(payload, ASK_LIMIT);
    if gaps.is_empty() {
        return;
    }
    tracing::debug!(count = gaps.len(), uids = ?gaps, "待换号码的 uid");
    match driver.uins_of(&gaps).await {
        Ok(pairs) => {
            tracing::debug!(count = pairs.len(), "uid 换号码结果");
            names::remember(pairs)
        }
        Err(error) => {
            // 桥出错是临时故障，别把 uid 记成「问不出来」，下次还得再试
            names::forget(&gaps);
            tracing::debug!(error = %error, "uid 换号码失败");
        }
    }
}

impl Qqnt {
    /// 接管：投放桥与私有模块代理 → 占端口 → 拉起客户端 → 等桥连入。
    ///
    /// 走到这里只说明「路通了」，客户端多半还停在登录页。登录由调用方
    /// 按配置推进，事件要等登录成功后 `start_events` 才开始搬。
    pub async fn connect(cfg: &QqntConfig) -> Result<Self> {
        // 留空则按常见安装位置探测；探测不到再报错，提示手动填
        let exe = if cfg.exe.trim().is_empty() {
            deploy::detect_exe().ok_or_else(|| {
                Error::Qqnt("常见安装位置里没找到客户端，请在配置 qqnt.exe 里填写路径".into())
            })?
        } else {
            PathBuf::from(cfg.exe.trim())
        };
        if !exe.is_file() {
            return Err(Error::Qqnt(format!(
                "配置的客户端路径不存在: {}",
                exe.display()
            )));
        }

        let app_dir = deploy::locate_app(&exe, &cfg.app_dir)?;
        let proxy = deploy::proxy_source(&cfg.proxy_dll)?;
        // 客户端跑在自己的数据目录里，跟用户自己那个 QQ 完全分开
        let instance = deploy::data_dir(&cfg.data_dir)?;

        // 端口必须先占住，桥连过来时不能扑空
        let channel = Channel::listen(cfg.channel_port).await?;

        // 上一轮拉起的客户端可能还活着：它带着上次投放的桥，端口一开就会自己连回来
        // （桥那边断开后每 1 秒重试一次）。连上就直接复用 —— 再拉一个既多余，又会闪
        // 一下登录页（客户端每次启动都要先把登录界面画出来，哪怕下一秒就自动登录）。
        let live = deploy::instances(&exe, &instance);
        let reused = if live.is_empty() {
            // 扫不到也留一个短窗口：命令行读不出来时 `instances()` 会漏认，
            // 但桥自己连上来就说明它确实还活着。
            channel.wait_ready(REUSE_WAIT_MS, None).await.ok()
        } else {
            // 认得出有实例在跑，就等得久一点：桥每秒重试一次，别刚好错过。
            match channel.wait_ready(cfg.ready_timeout_ms, None).await {
                Ok(hello) => Some(hello),
                Err(err) => {
                    tracing::warn!(
                        pids = ?live,
                        error = %err,
                        "客户端在跑，但桥没连回来（多半是上次投放的桥已被清掉），重启一个干净的"
                    );
                    None
                }
            }
        };

        // 复用的前提是「它跑的桥就是当前这份构建」：桥是客户端启动时 require 进去的，
        // 旧进程里换不掉。字节不一样就把它请退，下面重新投放、重新拉起。
        // 少了这一步，改了桥却还在复用旧客户端，日志里只会冒出一堆「未知动作」。
        let mut reused = reused;
        if let Some(hello) = &reused {
            let pid = hello
                .get("pid")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0) as u32;
            if !deploy::bridge_current(&app_dir, &proxy) {
                tracing::info!(pid, "客户端里装的是旧桥，关掉重开一个");
                if deploy::stop(pid) && channel.wait_offline(Duration::from_secs(10)).await {
                    reused = None;
                } else {
                    tracing::warn!(pid, "旧客户端没退干净，先按它现在装着的桥跑");
                }
            }
        }

        let (pid, hello) = match reused {
            Some(hello) => {
                let pid = hello
                    .get("pid")
                    .and_then(serde_json::Value::as_u64)
                    .unwrap_or(0) as u32;
                tracing::info!(pid, "客户端还在跑，直接复用，不重新拉起");
                (pid, hello)
            }
            None => {
                // 兜底：桥可能刚好在窗口之后连上来（客户端每 1 秒重试一次）。
                // 连着就复用 —— 再拉一个会和它抢同一份 profile，互相把对方踢下线。
                if channel.connected().await {
                    let hello = channel.handshake().unwrap_or(serde_json::Value::Null);
                    let pid = hello
                        .get("pid")
                        .and_then(serde_json::Value::as_u64)
                        .unwrap_or(0) as u32;
                    tracing::info!(pid, "客户端刚连上桥，直接复用");
                    (pid, hello)
                } else {
                    // 有独立桌面就不必再封窗：窗口长在用户看不见的地方，让客户端照常渲染更稳。
                    // 只有桌面建不起来、退回用户桌面时，才靠封窗兜底。
                    // `silent = false` 时两条路都不走：既不建独立桌面，也不封窗，窗口正常出现。
                    let silent = cfg.silent && !deploy::isolated();
                    deploy::deploy(&app_dir, cfg.channel_port, silent, &instance)?;
                    let module = deploy::deploy_proton(&app_dir, &proxy)?;
                    tracing::info!(
                        app = %app_dir.display(),
                        module = %module.display(),
                        instance = %instance.display(),
                        "私有模块代理与桥已就位"
                    );

                    // 走到这里说明复不了：旧实例要么不在，要么桥已经连不回来。留着它们只会在
                    // 新实例起来后抢同一个桥端口，把监听挂到登出/被顶掉的那个身上 —— 表现是
                    // 「监听挂上了却永远没消息」。所以先清干净，再拉一个。
                    for old in &live {
                        if deploy::stop(*old) {
                            tracing::info!(pid = old, "旧实例已关闭");
                        } else {
                            tracing::warn!(pid = old, "关不掉这个实例，稍后可能抢桥");
                        }
                    }
                    let mut args = cfg.args.clone();
                    // 独立 profile：也是「自己人」的凭证，桥只认带这个目录的进程。
                    // 这里不带引号：Windows 侧拼命令行时按需加，Linux 侧原样传给 exec。
                    args.push(format!("--user-data-dir={}", instance.display()));
                    let pid = deploy::launch(&exe, &args, silent)?;
                    let hello = match channel.wait_ready(cfg.ready_timeout_ms, Some(pid)).await {
                        Ok(hello) => hello,
                        Err(err) => {
                            return Err(Error::Qqnt(format!(
                                "{err}（客户端没连回桥，检查客户端路径与桥投放是否被清理）"
                            )));
                        }
                    };
                    (pid, hello)
                }
            }
        };
        tracing::info!(pid, hello = %hello, "客户端桥已就绪");
        // 桥是客户端里的原生模块自己连上来的，连上来的未必是刚拉起的那个实例：
        // 多开时老实例会抢先把桥连上来，监听就挂在了一个已经登出/被顶掉的实例上，
        // 表现是「监听挂上了却永远没消息」。对不上就喊一声，别让人对着日志猜。
        if let Some(hello_pid) = hello.get("pid").and_then(serde_json::Value::as_u64) {
            if hello_pid != u64::from(pid) {
                tracing::warn!(pid, hello_pid, "桥来自另一个客户端实例，消息可能收不到");
            }
        }

        let driver = Arc::new(Driver::new(channel.clone()));
        // 退出登录要请退这个客户端，得先把它的身份记下来
        driver.set_client(exe.clone(), instance.clone());
        let boot = Arc::new(Boot {
            exe,
            instance,
            args: cfg.args.clone(),
            silent: cfg.silent,
        });
        let (ready, _) = watch::channel(false);
        Ok(Self {
            channel,
            driver,
            boot,
            ready,
        })
    }

    /// 确保客户端在跑。退出登录会把它请退，重新登录前得拉一个新的。
    ///
    /// 拉起来之后要等桥连回来：登录页的二维码是靠桥推上来的，桥没通就只会
    /// 一直停在「正在连接客户端…」。
    ///
    /// 判断「要不要拉」只看桥，不看进程扫描：客户端主进程的命令行读不出来，
    /// `instances()` 会把它当成「没在跑」，于是每次启动都多拉一个 —— 两个实例
    /// 抢同一份 profile，互相把对方踢下线，用户还会看见登录页闪一下。
    pub async fn ensure_client(&self, cfg: &QqntConfig) -> Result<()> {
        if self.channel.connected().await {
            tracing::debug!("桥还连着，客户端不用重新拉起");
            return Ok(());
        }
        // 进程扫到不等于桥能用：客户端可能正在退出，或者上次的桥没连回来。
        // 先给桥一个重连窗口，等不到就把残留实例清掉重新拉起——直接返回 Ok 的话，
        // 后面的登录监听只会立刻报「客户端桥未连接」。
        let live = deploy::instances(&self.boot.exe, &self.boot.instance);
        if !live.is_empty() && self.channel.wait_ready(REUSE_WAIT_MS, None).await.is_ok() {
            tracing::debug!("客户端还活着，桥已经连回来");
            return Ok(());
        }
        for old in &live {
            if deploy::stop(*old) {
                tracing::info!(pid = old, "旧实例已关闭");
            } else {
                tracing::warn!(pid = old, "关不掉这个实例，稍后可能抢桥");
            }
        }
        // 兜底：清残留的这几秒里桥可能刚好连回来，连着就复用，别再拉一个抢 profile
        if self.channel.connected().await {
            tracing::debug!("客户端刚连上桥，直接复用");
            return Ok(());
        }
        let mut args = self.boot.args.clone();
        args.push(format!("--user-data-dir={}", self.boot.instance.display()));
        let pid = deploy::launch(&self.boot.exe, &args, self.boot.silent)?;
        tracing::info!(pid, "客户端已重新拉起，等它连回桥");
        self.channel
            .wait_ready(cfg.ready_timeout_ms, Some(pid))
            .await
            .map_err(|err| Error::Qqnt(format!("{err}（重新拉起客户端后没等到桥）")))?;
        Ok(())
    }

    /// 标记客户端是否已经就绪：登录完成且消息监听挂上。
    pub fn set_ready(&self, ready: bool) {
        self.ready.send_replace(ready);
    }

    /// 下游（OneBot 正反向连接）跟着这个信号开合：桥连着且客户端已经就绪才算在线。
    ///
    /// 只看桥通没通不够：客户端刚拉起时桥一两秒就回来了，可会话要等登录完成才建好，
    /// 这期间放下游连进来，请求只能卡在「还没就绪」上直到超时。等真挂上监听再放行。
    pub fn online(&self) -> watch::Receiver<bool> {
        let mut link = self.channel.link();
        let mut ready = self.ready.subscribe();
        let initial = *link.borrow_and_update() && *ready.borrow_and_update();
        let (tx, rx) = watch::channel(initial);
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    changed = link.changed() => {
                        if changed.is_err() {
                            break;
                        }
                    }
                    changed = ready.changed() => {
                        if changed.is_err() {
                            break;
                        }
                    }
                }
                tx.send_replace(*link.borrow() && *ready.borrow());
            }
        });
        rx
    }

    /// 挂登录监听：扫码图片、登录成败这类状态变化都会推回事件流。
    pub async fn watch_login(&self) -> Result<()> {
        self.driver.listen_login().await?;
        Ok(())
    }

    /// 把桥推上来的回调搬进总线。
    ///
    /// 只订阅一次：客户端退出登录再登进来，桥可能断线重连，但事件流不换。
    pub fn forward_events(&self, bus: Bus) {
        let mut events = self.channel.events();
        let driver = self.driver.clone();
        tokio::spawn(async move {
            loop {
                match events.recv().await {
                    Ok(payload) => {
                        // 原始载荷先原样落一行：排查「事件根本没到」还是「到了没解析
                        // 出来」时，这一行就是分界线。日志级别调成 debug 才打。
                        tracing::debug!(
                            name = payload.get("name").and_then(|name| name.as_str()).unwrap_or(""),
                            raw = %payload,
                            "桥事件"
                        );
                        // 载荷里的 uid 先换成号码，解析时才有号可用
                        resolve(&driver, &payload).await;
                        // 一条载荷可能带出多条消息（内核是成批推上来的）
                        let events = parse::events(&payload);
                        tracing::debug!(count = events.len(), "桥事件解析结果");
                        for event in events {
                            match &event {
                                // 收到的消息也记下会话，撤回时不至于不知道发给谁；
                                // 重挂监听后同一份消息会到好几遍，这里只发第一份
                                Event::Message(message) => {
                                    if driver.seen(&message.id) {
                                        continue;
                                    }
                                    driver.remember(&message.id, message.contact);
                                    // 实时消息也记序号：OneBot 翻页拿到的 `message_seq`
                                    // 要能换回 msgId
                                    driver.remember_seq(message.contact, message.seq, &message.id);
                                    // 合并转发的资源 id 只有配着这条消息才拉得动内容
                                    for element in &message.elements {
                                        if let nekyra_core::Element::Forward {
                                            id: Some(res), ..
                                        } = element
                                        {
                                            driver.remember_forward(
                                                res,
                                                message.contact,
                                                &message.id,
                                            );
                                        }
                                    }
                                }
                                // 通知与请求没有重复投递的问题，原样放行
                                _ => {}
                            }
                            bus.publish(event);
                        }
                    }
                    // 推得太快丢了中间几条：接着收，别退出
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => return,
                }
            }
        });
    }

    /// 挂消息监听。
    ///
    /// 监听挂在会话上，而会话随每次登录重建，所以每登进来一次就要挂一次。
    /// 会话比登录回调慢半拍，挂早了会拿到「会话还没建好」，这里轮询重试，
    /// 等到真挂上为止，超时才算真出问题，直接报错，不静默降级。
    /// 挂上不等于一直有效：登录收尾时内核会重建会话服务，赶早挂的监听会被
    /// 一并带掉，补挂交给 `keep_messages`。
    pub async fn attach_messages(&self) -> Result<()> {
        let mut last = None;
        let mut attached = false;
        // 等 30 秒：客户端刚起来时要先画登录页、自动登录、再把会话服务初始化，
        // 这段比「登录回调」慢得多，10 秒经常不够，会把「还在初始化」当成故障。
        for _ in 0..120 {
            match self.driver.listen_messages().await {
                Ok(_) => {
                    attached = true;
                    break;
                }
                Err(err) => {
                    last = Some(err);
                    // 桥都断了就没必要再等：客户端不在了，重试也只会一直超时
                    if !self.channel.connected().await {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(250)).await;
                }
            }
        }
        if !attached {
            let reason = last.map(|err| err.to_string()).unwrap_or_default();
            // 挂不上多半是「手里这个会话不是客户端在用的那个」，先把客户端里的
            // 实际情况打出来：模块导出了哪些类、会话上有什么、内核认的会话 id
            // 各是什么状态。少这一行，日志里只剩一句「取不到 session」。
            self.driver.probe().await;
            return Err(Error::Qqnt(format!("消息监听挂不上：{reason}")));
        }
        self.driver.touch();
        tracing::info!("消息监听已挂上");
        self.attach_side().await;
        Ok(())
    }

    /// 回填历史：会话列表 + 每个最近会话的最近几条消息。
    ///
    /// 时机上监听已经挂好了，这是有意的：先挂监听再回填，回填那几秒里到的
    /// 消息一条都不会漏。两边在网页那边按消息 id 去重、按时间插入，谁先到
    /// 都不影响最终顺序（历史里与实时重叠的部分，实时那份会盖掉历史的）。
    /// 回填走 `Event::History`，不会被当成「新消息」报给下游机器人。
    pub async fn backfill(&self, bus: Bus) {
        // 刚登录那几秒客户端自己还在同步，会话列表可能推上来就是空的、或者干脆
        // 报「服务没就绪」：这两种都等于「还不知道」，隔一会儿再问，别把启动瞬间
        // 当成结论。按截止时间轮询而不是数次数 —— 到底几秒才同步完，看账号和机器。
        let deadline = std::time::Instant::now() + BACKFILL_DEADLINE;
        let mut attempt = 0usize;
        let recent = loop {
            attempt += 1;
            // 前几次大声说（启动时最容易被误判成「坏了」），之后就闭嘴：
            // 服务迟迟不就绪时每秒刷一行只会把日志淹掉。
            let loud = attempt <= 3;
            match self.driver.recent_contacts(nekyra_core::RECENT_PAGE).await {
                Ok(list) if !list.is_empty() => break list,
                Ok(_) => {
                    if loud {
                        tracing::info!(attempt, "最近会话是空的，过会儿再问");
                    } else {
                        tracing::debug!(attempt, "最近会话还是空的");
                    }
                }
                // `msg service is nullptr`、服务对象还是空的：都是「还没就绪」
                Err(err) => {
                    if loud {
                        tracing::info!(attempt, error = %err, "会话服务还没就绪，过会儿再问");
                    } else {
                        tracing::debug!(attempt, error = %err, "会话服务还没就绪");
                    }
                }
            }
            if std::time::Instant::now() >= deadline {
                tracing::warn!(attempt, "等不到最近会话，历史回填跳过");
                return;
            }
            tokio::time::sleep(BACKFILL_PAUSE).await;
        };
        tracing::info!(chats = recent.len(), "最近会话已取到");
        // 会话列表先发：网页的侧栏不必等消息到位就能排好序
        bus.publish(Event::Recent(recent.clone()));

        let mut filled = 0usize;
        let mut failed = 0usize;
        for item in recent.iter().take(BACKFILL_CHATS) {
            match self.driver.history(item.id, None, BACKFILL_COUNT).await {
                Ok(list) if list.is_empty() => {}
                Ok(list) => {
                    filled += list.len();
                    bus.publish(Event::History(list));
                }
                // 单个会话取不到不影响别的：删了好友、退了群都会这样
                Err(err) => {
                    failed += 1;
                    tracing::debug!(peer = item.id.peer, error = %err, "这个会话的历史没取到");
                }
            }
        }
        // 一个都没取到多半不是「会话都空」，而是取历史的调用方式不对，值得喊一声
        if filled == 0 && failed > 0 {
            tracing::warn!(failed, "一个会话的历史都没取到，检查取历史消息的调用");
        }
        tracing::info!(messages = filled, "历史回填完成");
    }

    /// 群通知与好友申请：挂在别的服务上，挂不上只记一笔。
    ///
    /// 这两类回调丢了不影响聊天，不值得让启动失败。
    async fn attach_side(&self) {
        if let Err(err) = self.driver.listen_group().await {
            tracing::warn!(error = %err, "群通知监听挂不上");
        }
        if let Err(err) = self.driver.listen_buddy().await {
            tracing::warn!(error = %err, "好友申请监听挂不上");
        }
    }

    /// 盯住消息监听：久无消息就重挂一次。
    ///
    /// 内核在登录收尾时会重建会话服务，赶早挂上的监听会被一并带掉——表现是
    /// 「已挂上」却永远不回调。这里隔一会儿看一眼，久无消息就重挂。重挂会让
    /// 同一份消息到好几遍，事件通道里按 id 去重；连着重挂仍没消息就把间隔翻倍，
    /// 免得整夜没人说话时把监听堆起来。
    pub async fn keep_messages(&self) {
        let mut quiet = QUIET;
        let mut attached = tokio::time::Instant::now();
        loop {
            tokio::time::sleep(quiet).await;
            // 这期间来过消息，说明监听是活的，间隔回到基准
            if self.driver.idle_ms() < quiet.as_millis() as u64 {
                quiet = QUIET;
                continue;
            }
            if attached.elapsed() < quiet {
                continue;
            }
            if self.driver.listen_messages().await.is_ok() {
                attached = tokio::time::Instant::now();
                tracing::info!(
                    quiet_ms = quiet.as_millis() as u64,
                    "久无消息，重挂了消息监听"
                );
                // 会话重建会连别的服务一起带掉，顺手补挂
                self.attach_side().await;
                quiet = (quiet * 2).min(MAX_QUIET);
            }
        }
    }
}
