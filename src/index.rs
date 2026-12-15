//! Nekyra 入口。
//!
//! 只有一条路：启动 → 接管 → 登录 → 收事件。没有子命令，每一步都由
//! 客户端的状态推进，配置只决定「自动登录」还是「扫码」。

mod login;

use std::sync::Arc;

use nekyra_config::{Config, LogConfig};
use nekyra_core::{Bus, QqntApi};
use nekyra_onebot::Router;
use nekyra_qqnt::Qqnt;
use nekyra_server::App;

#[tokio::main]
async fn main() {
    // 配置文件位置与「网页上保存配置」用同一套规则；文件不存在会按内置模板生成
    let path = nekyra_config::config_path();
    let config = match Config::load(&path) {
        Ok(config) => config,
        Err(err) => {
            eprintln!("{err}");
            std::process::exit(1);
        }
    };
    init_log(&config.log);

    if let Err(err) = run(config).await {
        tracing::error!(error = %err, "启动失败");
        std::process::exit(1);
    }
}

async fn run(config: Config) -> nekyra_core::Result<()> {
    // 一、接管：把桥放进客户端目录，等它连回来
    let qqnt = Qqnt::connect(&config.qqnt).await?;

    // 二、事件通道与 OneBot 端点先立起来：登录、登出反复几轮也不用重绑端口
    let bus = Bus::new(2048);
    qqnt.forward_events(bus.clone());

    // 桥的连接状态交给心跳播报：连了又断不刷屏，久连不上才告警一次
    let beat = qqnt.channel.clone();
    tokio::spawn(async move { beat.heartbeat().await });

    let api: Arc<dyn QqntApi> = qqnt.driver.clone();
    // 上报形态由配置决定：数组给结构化字段，CQ 码给只认字符串的老下游
    let format = nekyra_onebot::convert::Format::parse(&config.onebot.post_format);
    let router = Arc::new(Router::new(api.clone(), format));

    // 端点共享状态：网页控制台的调试台与节点热更都要拿到同一份。
    // 在线状态一并交过去：客户端一退出就断下游连接，客户端刚拉起还没登好时
    // 也不放连接进来，免得下游的初始化请求全卡到超时
    let app = Arc::new(App::new(router.clone(), bus.clone(), qqnt.online()));

    // 网页控制台：和登录流程共用一份 Hub，浏览器那侧才有二维码与账号
    let hub = nekyra_webui::Hub::new();
    if config.webui.enabled {
        // 节点配置页要改配置并写回文件，所以给可写的整份配置
        let webui_config = Arc::new(std::sync::RwLock::new(config.clone()));
        let webui_hub = hub.clone();
        let webui_api = api.clone();
        // 事件总线后面会交给 OneBot，这里先取一份订阅
        let webui_bus = bus.clone();
        let webui_onebot = Some(app.clone());
        tokio::spawn(async move {
            if let Err(err) =
                nekyra_webui::serve(webui_config, webui_hub, webui_api, webui_bus, webui_onebot)
                    .await
            {
                tracing::error!(error = %err, "WebUI 退出");
            }
        });
    }

    // 事件监听常驻：`get_status` 的消息计数要随时更新，逐条日志按配置开关
    watch_events(bus.clone(), router.clone(), config.onebot.log_events);

    let onebot = config.onebot.clone();
    tokio::spawn(async move {
        if let Err(err) = nekyra_server::serve(&onebot, app).await {
            tracing::error!(error = %err, "OneBot 端点退出");
        }
    });

    // 三、登录 → 挂监听 → 等登出，一直转下去：客户端退回登录页，我们也跟着退
    loop {
        let account = login::wait(&qqnt, &config.qqnt, &hub).await?;
        // 人重新登进来了：撤掉「刚退出登录」的标记，会话巡检恢复正常
        qqnt.driver.clear_logout();
        router.set_self_id(account.uin);
        qqnt.attach_messages().await?;
        // 退出登录时关掉的自动登录，等会话真正就绪后再恢复：刚轮询到在线时会话还没初始化，
        // 那会儿去改设置只会报「还没就绪」
        qqnt.driver.restore_auto_login().await;
        // 会话建好了、监听也挂上了：这时才把下游连接放进来
        qqnt.set_ready(true);

        // 监听已经挂上了，回填期间来的消息一条都不会漏：回填出来的历史走
        // `Event::History`，不会被当成新消息报给下游，网页那边按 id 去重后
        // 与实时消息按时间插到一起。
        //
        // 回填扔到后台跑：会话服务可能还要几十秒才同步完，期间得照常盯着退出登录，
        // 不能把巡检卡在这儿。
        let backfill = {
            let qqnt = qqnt.clone();
            let bus = bus.clone();
            tokio::spawn(async move { qqnt.backfill(bus).await })
        };

        // 监听可能被内核登录收尾时的会话重建带掉，登录期间一直有人盯着补挂
        let watcher = qqnt.clone();
        let keeper = tokio::spawn(async move { watcher.keep_messages().await });

        login::watch_out(&qqnt, &hub).await?;
        qqnt.set_ready(false);
        backfill.abort();
        keeper.abort();
        router.set_self_id(0);
        tracing::warn!("客户端已退出登录，回到登录页");
    }
}

/// 把事件流抄一份到日志：每条一行，人扫一眼就知道发生了什么。
///
/// 同时给 `get_status` 的 `stat.recv_msg_cnt` 计数：自己发的不算「收到」，
/// 发出去时已经记在 `sent_msg_cnt` 里了。
fn watch_events(bus: Bus, router: Arc<Router>, log: bool) {
    tokio::spawn(async move {
        let mut events = bus.subscribe();
        loop {
            match events.recv().await {
                Ok(event) => {
                    if let nekyra_core::Event::Message(message) = &*event {
                        let self_id = router.self_id();
                        if self_id == 0 || message.sender.uin != self_id {
                            router.count_recv();
                        }
                    }
                    // 回填与快照只是补显示，不是「发生了一件事」，不占日志行
                    if !log
                        || matches!(
                            *event,
                            nekyra_core::Event::History(_) | nekyra_core::Event::Recent(_)
                        )
                    {
                        continue;
                    }
                    tracing::info!(target: "nekyra::event", "{}", nekyra_onebot::describe::event(&event, router.self_id()))
                }
                // 推得太快丢了中间几条：接着收
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
            }
        }
    });
}

fn init_log(cfg: &LogConfig) {
    let filter = tracing_subscriber::EnvFilter::try_new(&cfg.level)
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));

    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_ansi(cfg.color)
        .with_target(true)
        // 换一个 writer：终端照旧打一份，另外留一份进内存，给控制台的「日志」页翻
        .with_writer(nekyra_webui::log_writer())
        .init();
}
