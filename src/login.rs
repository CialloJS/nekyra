//! 登录阶段：把客户端推进到「有账号在线」为止。
//!
//! 第一件事是问会话「现在是谁在线」——登录列表只在登录页有意义，客户端已经
//! 进主界面时那份列表是空的，拿列表判断会把在线误判成未登录。
//!
//! 在线时怎么处理：直接接管，不看配置——扫码只负责「把人登进来」，人已经在
//! 里面了再退出重扫既多余又打断使用。没在线时才看配置：开着 `auto_login`
//! 先用登录列表快速登录，不成就扫码；关着直接扫码。
//!
//! 登进来之后由 `watch_out` 继续盯着：客户端一退回登录页，这里就交还控制权，
//! 上层重新走一遍登录。

use std::time::Duration;

use nekyra_config::QqntConfig;
use nekyra_core::{Account, Error, Result, int};
use nekyra_qqnt::{AccountEntry, Qqnt};
use nekyra_webui::Hub;
use serde_json::Value;
use tokio::sync::broadcast;

/// 客户端推回来的登录类回调名。
const QR: &str = "onQRCodeGetPicture";
const OK: &str = "onLoginSucceed";
const FAILED: &str = "onLoginFailed";

/// 没等到客户端推图时，隔多久补要一张。
const GRACE: Duration = Duration::from_secs(6);

/// 一直等到有账号在线。
///
/// `hub` 是网页那侧的状态：二维码、阶段、账号都写进去，浏览器跟着推。
pub async fn wait(qqnt: &Qqnt, cfg: &QqntConfig, hub: &Hub) -> Result<Account> {
    // 上一轮退出登录把客户端请退了，这里先确保它在跑：桥不通就推不出二维码
    qqnt.ensure_client(cfg).await?;
    // 上一轮退出登录的标记到这里就该作废：它只是为了让会话巡检立刻收工，
    // 留着会让 current() 一直返回「没人在线」，扫码成功了也认不出来。
    qqnt.driver.clear_logout();
    let mut events = qqnt.channel.events();
    hub.set_phase("waiting", "正在连接客户端…");
    qqnt.watch_login().await?;

    let accounts = qqnt.driver.accounts().await.unwrap_or_default();
    show_accounts(&accounts);

    // 客户端已经登着了就直接接管：不退出、不重扫
    if let Some(account) = online(qqnt, &accounts).await {
        tracing::info!(uin = account.uin, nickname = %account.nickname, "客户端已登录，直接接管");
        hub.set_account(account.clone());
        return Ok(account);
    }

    // 刚退出登录的那一轮不自动登：用户点了退出就是想自己扫码
    let skip_auto = qqnt.driver.take_skip_auto();
    if cfg.auto_login && !skip_auto {
        match pick(&accounts) {
            Some(entry) => {
                tracing::info!(uin = entry.uin, nickname = %entry.nickname, "按配置自动登录");
                if let Err(err) = qqnt.driver.quick_login(entry).await {
                    tracing::warn!(%err, "自动登录没成功，改用扫码");
                }
            }
            None => tracing::info!("登录列表里没有可用账号，改用扫码"),
        }
    }

    // 客户端登录页自己会推一张。这里不能抢跑：登录服务还没就绪时要码，
    // 它返回「已受理」却不再推图，连客户端自己的那份也被吞掉，二维码就永远不来了。
    // 所以先等客户端推，没推再隔几秒补一次。

    // 二维码有寿命，过期就换一张；没收到图片前这个时刻只是「该补要一张」的闹钟
    let mut refresh = tokio::time::Instant::now() + GRACE;
    // 客户端登录页自己会推一张，我们又主动要一张，同一张图会来两次
    let mut shown: Option<String> = None;

    loop {
        tokio::select! {
            received = events.recv() => {
                let payload = match received {
                    Ok(payload) => payload,
                    // 丢了中间几条不影响判断，接着等
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => {
                        return Err(Error::Qqnt("客户端桥已断开".into()))
                    }
                };
                match name_of(&payload) {
                    QR => {
                        // 先看会话：登录服务在被主动要码时也会回一张图，人其实
                        // 已经登在主界面，这时把二维码摆出来只会让人以为要重登
                        if let Some(account) = online(qqnt, &accounts).await {
                            tracing::info!(uin = account.uin, nickname = %account.nickname, "客户端已登录，直接接管");
                            hub.set_account(account.clone());
                            return Ok(account);
                        }
                        let (until, fresh) = show_qr(&payload, &mut shown);
                        // 同一张图会推两次：只在换了新图时更新网页那侧
                        if let Some((url, expire_at)) = fresh {
                            hub.set_qr(url, expire_at);
                        }
                        refresh = until;
                    }
                    OK => {
                        tracing::info!(raw = %payload, "收到登录成功回调");
                        match confirm(qqnt, &payload, &accounts).await {
                            Some(account) => {
                                tracing::info!(uin = account.uin, nickname = %account.nickname, "登录成功");
                                hub.set_account(account.clone());
                                return Ok(account);
                            }
                            // 回调说登进来了，可会话和列表都问不出来：不能当成登录成功
                            None => tracing::warn!("登录回调到了，但问不出在线账号"),
                        }
                    }
                    FAILED => {
                        tracing::warn!(raw = %payload, "登录失败");
                        hub.set_phase("waiting", "登录失败，请重新扫码");
                    }
                    _ => {}
                }
            }
            _ = tokio::time::sleep_until(refresh) => {
                if shown.is_none() {
                    // 还没等到客户端的图：这时登录服务多半已就绪，补一张自己的
                    if let Err(err) = qqnt.driver.request_qr().await {
                        tracing::warn!(%err, "请求二维码失败，等客户端自己推");
                    }
                    refresh = tokio::time::Instant::now() + GRACE;
                } else {
                    tracing::info!("二维码已过期，换一张");
                    // 旧码已经废了：先让网页显示「正在刷新」，别让用户对着失效的码扫
                    hub.set_phase("waiting", "二维码已过期，正在换一张…");
                    if let Err(err) = qqnt.driver.request_qr().await {
                        tracing::warn!(%err, "重新请求二维码失败");
                    }
                    // 新图没到之前别在这里空转
                    refresh = tokio::time::Instant::now() + Duration::from_secs(30);
                }
            }
            // 事件是主路，这里只是保险：万一某版客户端不推登录回调，
            // 低频问一次会话也能发现账号已经在线
            _ = tokio::time::sleep(Duration::from_secs(2)) => {
                if let Some(account) = online(qqnt, &accounts).await {
                    tracing::info!(uin = account.uin, nickname = %account.nickname, "轮询到账号已在线");
                    hub.set_account(account.clone());
                    return Ok(account);
                }
            }
        }
    }
}

/// 盯住登录态：客户端退出登录（或被踢下线）就返回，让上层退回登录页。
///
/// 会话说没人在线要连着两轮才认——退出登录的瞬间客户端常会重启主进程，
/// 桥跟着断一下，一次扑空不足以断定人已经走了。桥一直问不通则是客户端没了，
/// 等够久也按掉线处理，免得永远卡在「已登录」上。
pub async fn watch_out(qqnt: &Qqnt, hub: &Hub) -> Result<()> {
    let mut misses = 0;
    let mut errors = 0;
    loop {
        tokio::time::sleep(Duration::from_secs(2)).await;
        match qqnt.driver.current().await {
            Ok(Some(_)) => {
                misses = 0;
                errors = 0;
            }
            Ok(None) => {
                misses += 1;
                errors = 0;
                if misses >= 2 {
                    hub.set_offline("已退出登录，请重新扫码");
                    return Ok(());
                }
            }
            Err(err) => {
                tracing::debug!(%err, "登录态巡检没问通");
                errors += 1;
                if errors >= 30 {
                    tracing::warn!("一直问不通会话，按掉线处理");
                    hub.set_offline("客户端已断开，请重新登录");
                    return Ok(());
                }
            }
        }
    }
}

/// 登录成功的回调只说明「登进来了」，具体是哪个账号还得问会话。
async fn confirm(qqnt: &Qqnt, payload: &Value, accounts: &[AccountEntry]) -> Option<Account> {
    if let Some(account) = online_wait(qqnt, accounts).await {
        return Some(account);
    }
    if let Ok(list) = qqnt.driver.accounts().await {
        if let Some(entry) = list
            .iter()
            .find(|entry| entry.logged_in)
            .or_else(|| list.first())
        {
            if entry.uin != 0 {
                return Some(account_of(entry));
            }
        }
    }
    // 会话和列表都还没刷新出来，就用回调里带的 uin 顶上
    let uin = int(payload.get("data").and_then(|data| data.get("uin")))?;
    Some(Account {
        uin,
        nickname: String::new(),
    })
}

/// 轮询等「会话承认已登录」。
///
/// 扫码确认之后，登录回调先到、会话后刷新：只问一次几乎必然扑空，
/// 所以这里小步问到为止，问不到再交给上层走别的判断。
async fn online_wait(qqnt: &Qqnt, accounts: &[AccountEntry]) -> Option<Account> {
    for _ in 0..20 {
        if let Some(account) = online(qqnt, accounts).await {
            return Some(account);
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    None
}

/// 现在在线的账号：会话自己说的算，登录列表只用来补个昵称。
async fn online(qqnt: &Qqnt, accounts: &[AccountEntry]) -> Option<Account> {
    let mut account = qqnt.driver.current().await.ok().flatten()?;
    if account.nickname.is_empty() {
        if let Some(entry) = accounts.iter().find(|entry| entry.uin == account.uin) {
            account.nickname = entry.nickname.clone();
        }
    }
    Some(account)
}

/// 把登录列表里存过的账号摆出来，让用户知道等下会用哪一个。
fn show_accounts(list: &[AccountEntry]) {
    if list.is_empty() {
        // 只陈述事实：要不要扫码由后面的在线判断决定
        tracing::info!("登录列表为空");
        return;
    }
    tracing::info!(count = list.len(), "已存账号");
    for entry in list {
        tracing::info!(
            uin = entry.uin,
            nickname = %entry.nickname,
            current = entry.logged_in,
            auto = entry.auto_login,
            "账号"
        );
    }
}

/// 自动登录挑一个：优先上次在用的，其次标了自动登录的，最后取第一条。
fn pick(list: &[AccountEntry]) -> Option<&AccountEntry> {
    list.iter()
        .find(|entry| entry.logged_in)
        .or_else(|| list.iter().find(|entry| entry.auto_login))
        .or_else(|| list.first())
}

/// 把二维码画到终端，返回（该换下一张的时刻，这次的新二维码）。
///
/// 客户端给的是 PNG 的 base64，但同一份回调里还带着二维码内容本身
/// （`qrcodeUrl`），拿它重新编码比解图片再画干净得多。
/// `shown` 是已经画过的那张，同一张重复推上来就不再刷屏，也不必再更新网页；
/// 此时第二项给 `None`。第二项是 `(内容, 过期时刻)`，交给网页那侧画图。
fn show_qr(
    payload: &Value,
    shown: &mut Option<String>,
) -> (tokio::time::Instant, Option<(String, i64)>) {
    let data = payload.get("data").unwrap_or(payload);
    // 客户端报的寿命是 120 秒，实测约 60 秒就失效：按短的来，宁早换不可死等
    let expire = int(data.get("expireTime")).unwrap_or(120).clamp(1, 60);
    let refresh = tokio::time::Instant::now() + Duration::from_secs(expire as u64);

    let Some(url) = data.get("qrcodeUrl").and_then(Value::as_str) else {
        tracing::warn!("二维码回调里没有内容");
        return (refresh, None);
    };
    if shown.as_deref() == Some(url) {
        return (refresh, None);
    }
    *shown = Some(url.to_owned());

    match qr2term::generate_qr_string(url) {
        Ok(code) => {
            println!();
            println!("{code}");
            println!("请用手机 QQ 扫码登录（{expire} 秒内有效）");
            println!("{url}");
            println!();
        }
        Err(err) => tracing::warn!(%err, url, "二维码画不出来，手动打开链接登录"),
    }
    (refresh, Some((url.to_owned(), expire_at(expire as u64))))
}

/// 若干秒之后的秒级时间戳：网页拿它倒计时。
fn expire_at(seconds: u64) -> i64 {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|since| since.as_secs())
        .unwrap_or(0);
    (now + seconds) as i64
}

fn account_of(entry: &AccountEntry) -> Account {
    Account {
        uin: entry.uin,
        nickname: entry.nickname.clone(),
    }
}

fn name_of(payload: &Value) -> &str {
    payload
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default()
}
