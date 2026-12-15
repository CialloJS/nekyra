use std::sync::Arc;
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use nekyra_core::{
    Contact, ContactId, Element, Error, ForwardNode, QqntApi, Result, Scene, Sender, int, text,
};

use crate::convert::{self, Format, parse_forward, parse_message};

/// 客户端还没就绪时最多等多久。
///
/// 平时登录几秒就完，但客户端被重新拉起时要走完整启动流程，实测能到近 20 秒；
/// 给足余量，又不能长到把调用方拖进超时（Yunzai 的请求超时是 60 秒）。
const READY_WAIT: Duration = Duration::from_secs(30);

/// 等就绪时多久重问一次。
const READY_STEP: Duration = Duration::from_millis(300);

/// 支持的动作清单：名字 + 一句中文说明。
///
/// 这张表只给调试台做提示用，真正的分发仍是 `dispatch` 里的 match。
/// 两边对不上不影响运行，最多是调试台里少一个提示项。
pub const ACTIONS: &[(&str, &str)] = &[
    ("send_private_msg", "发送私聊消息"),
    ("send_group_msg", "发送群消息"),
    ("send_msg", "按消息类型自动发送"),
    ("send_group_forward_msg", "发送群合并转发"),
    ("send_private_forward_msg", "发送私聊合并转发"),
    ("get_msg", "获取单条消息"),
    ("get_forward_msg", "获取合并转发内容"),
    ("get_group_msg_history", "获取群历史消息"),
    ("get_friend_msg_history", "获取私聊历史消息"),
    ("get_login_info", "获取登录号信息"),
    ("get_friend_list", "获取好友列表"),
    ("get_group_list", "获取群列表"),
    ("get_stranger_info", "获取陌生人信息"),
    ("get_group_info", "获取群信息"),
    ("get_group_member_list", "获取群成员列表"),
    ("get_group_member_info", "获取群成员信息"),
    ("set_group_ban", "群单人禁言"),
    ("set_group_whole_ban", "群全员禁言"),
    ("set_group_kick", "群踢人"),
    ("set_group_card", "设置群名片"),
    ("set_group_name", "设置群名"),
    ("set_group_leave", "退群"),
    ("delete_msg", "撤回消息"),
    ("set_msg_emoji_like", "给消息贴表情回应"),
    ("send_like", "资料卡点赞"),
    ("send_poke", "戳一戳"),
    ("group_poke", "群戳一戳"),
    ("friend_poke", "好友戳一戳"),
    ("set_friend_add_request", "处理好友请求"),
    ("set_group_add_request", "处理群请求"),
    ("can_send_image", "能否发送图片"),
    ("can_send_record", "能否发送语音"),
    ("get_status", "获取运行状态"),
    ("get_version_info", "获取版本信息"),
    // 扩展：对齐 NapCat（go-cqhttp 系扩展 API）
    ("set_qq_profile", "修改资料"),
    ("set_qq_avatar", "修改头像"),
    ("_set_model_show", "设置在线机型（非标准）"),
    ("get_online_clients", "在线客户端列表"),
    ("delete_friend", "删除好友"),
    ("set_group_admin", "设/取消管理员"),
    ("set_group_portrait", "改群头像"),
    ("set_group_special_title", "设专属头衔"),
    ("send_group_sign", "群签到"),
    ("get_group_honor_info", "群荣誉信息"),
    ("get_essence_msg_list", "精华消息列表"),
    ("set_essence_msg", "设精华"),
    ("delete_essence_msg", "移除精华"),
    ("download_file", "下载文件"),
    ("upload_private_file", "发私聊文件"),
    ("get_private_file_url", "获取私聊文件 URL"),
    ("upload_group_file", "发群文件"),
    ("delete_group_file", "删群文件"),
    ("create_group_file_folder", "建群文件夹"),
    ("get_group_file_system_info", "文件系统容量"),
    ("get_group_files_by_folder", "按文件夹取文件"),
    ("get_group_root_files", "根目录文件"),
    ("get_group_file_url", "获取群文件 URL"),
    ("get_guild_list", "频道列表"),
    ("get_guild_meta_by_guest", "频道元信息"),
    ("get_guild_channel_list", "子频道列表"),
    ("get_guild_member_list", "频道成员列表"),
    ("get_guild_member_profile", "频道成员资料"),
    ("get_guild_service_profile", "频道系统资料"),
    ("get_cookies", "获取指定域名 Cookie"),
    ("get_csrf_token", "获取 bkn"),
    ("send_guild_channel_msg", "发送频道消息"),
];

/// OneBot 动作分发。所有动作最终都落到 `QqntApi` 上，
/// 未建模的动作通过 `raw` 透传，便于逐步补齐而不改结构。
pub struct Router {
    api: Arc<dyn QqntApi>,
    self_id: Arc<AtomicI64>,
    /// 上报体里 `message` 的形态：数组还是 CQ 码字符串
    format: Format,
    /// 启动时刻（unix 秒）：`get_status` 的 `stat.start_time`
    start_time: i64,
    /// 已发出的消息条数
    sent: AtomicU64,
    /// 已收到的消息条数
    recv: AtomicU64,
}

impl Router {
    pub fn new(api: Arc<dyn QqntApi>, format: Format) -> Self {
        Self {
            api,
            self_id: Arc::new(AtomicI64::new(0)),
            format,
            start_time: unix_now(),
            sent: AtomicU64::new(0),
            recv: AtomicU64::new(0),
        }
    }

    pub fn set_self_id(&self, uin: i64) {
        self.self_id.store(uin, Ordering::Relaxed);
    }

    pub fn self_id(&self) -> i64 {
        self.self_id.load(Ordering::Relaxed)
    }

    /// 上报形态。配置项 `onebot.post_format` 决定。
    pub fn format(&self) -> Format {
        self.format
    }

    /// 发出一条消息后记一笔。
    pub fn count_sent(&self) {
        self.sent.fetch_add(1, Ordering::Relaxed);
    }

    /// 收到一条消息后记一笔。
    pub fn count_recv(&self) {
        self.recv.fetch_add(1, Ordering::Relaxed);
    }

    pub async fn handle(&self, request: &Value) -> Value {
        let action = request
            .get("action")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let params = request.get("params").cloned().unwrap_or(Value::Null);
        let echo = request.get("echo").cloned().unwrap_or(Value::Null);

        tracing::debug!(action = %action, "收到动作");

        match self.settle(&action, &params).await {
            Ok(data) => json!({ "status": "ok", "retcode": 0, "data": data, "echo": echo }),
            Err(err) => {
                tracing::debug!(action = %action, error = %err, "动作失败");
                json!({
                    "status": "failed",
                    "retcode": 1400,
                    "data": Value::Null,
                    "message": err.to_string(),
                    "echo": echo,
                })
            }
        }
    }

    /// 执行动作；客户端还在登录就等一会儿再试。
    ///
    /// 启动时 OneBot 的请求常比登录完成更早到（Yunzai 一连上就问好友与群列表），
    /// 那会儿会话还没初始化，桥只会回「还没就绪」。这不是请求错了，只是还没到时候：
    /// 等登录完成，同样的请求就是好的，别把启动那一瞬间的空窗报成失败。
    async fn settle(&self, action: &str, params: &Value) -> Result<Value> {
        let deadline = Instant::now() + READY_WAIT;
        loop {
            match self.dispatch(action, params).await {
                Err(Error::NotReady(reason)) if Instant::now() < deadline => {
                    tracing::debug!(action = %action, reason = %reason, "客户端还没就绪，等一会儿再试");
                    tokio::time::sleep(READY_STEP).await;
                }
                other => return other,
            }
        }
    }

    async fn dispatch(&self, action: &str, params: &Value) -> Result<Value> {
        match action {
            // 一、发消息：普通与合并转发
            "send_private_msg" => self.send(Scene::Private, params).await,
            "send_group_msg" => self.send(Scene::Group, params).await,
            "send_msg" => self.send_auto(params).await,
            "send_group_forward_msg" => self.send_forward(Scene::Group, params).await,
            "send_private_forward_msg" => self.send_forward(Scene::Private, params).await,

            // 二、取消息
            "get_msg" => {
                let message_id = param_str(params, "message_id")?;
                let message = self
                    .api
                    .message(&message_id)
                    .await?
                    .ok_or_else(|| Error::Protocol(format!("消息不存在: {message_id}")))?;
                Ok(convert::message_json(&message, self.self_id(), self.format))
            }
            "get_forward_msg" => {
                let id = param_str(params, "id")?;
                let nodes = self.api.forward_nodes(&id).await?;
                Ok(json!({ "messages": nodes.iter().map(node_json).collect::<Vec<_>>() }))
            }
            "get_group_msg_history" => self.history(Scene::Group, params).await,
            "get_friend_msg_history" => self.history(Scene::Private, params).await,

            // 三、账号与名单
            "get_login_info" => {
                let account = self.api.login_info().await?;
                Ok(json!({ "user_id": account.uin, "nickname": account.nickname }))
            }
            "get_friend_list" => Ok(friends(&self.api.friend_list().await?)),
            "get_group_list" => Ok(groups(&self.api.group_list().await?)),
            "get_stranger_info" => {
                let user = param_int(params, "user_id")?;
                Ok(stranger_json(user, &self.api.stranger(user).await?))
            }

            // 四、群信息与群成员
            "get_group_info" => {
                let group = param_int(params, "group_id")?;
                Ok(group_json(&self.api.group_detail(group).await?))
            }
            "get_group_member_list" => {
                let group = param_int(params, "group_id")?;
                let list = self.api.group_members(group).await?;
                Ok(Value::Array(list.iter().map(sender_json).collect()))
            }
            "get_group_member_info" => {
                let group = param_int(params, "group_id")?;
                let user = param_int(params, "user_id")?;
                Ok(sender_json(&self.api.member_info(group, user).await?))
            }

            // 五、群管理
            "set_group_ban" => {
                let group = param_int(params, "group_id")?;
                let user = param_int(params, "user_id")?;
                // 规范默认 30 分钟，0 是解除
                let duration = int(params.get("duration"))
                    .unwrap_or(1800)
                    .clamp(0, u32::MAX as i64) as u32;
                self.api.set_group_ban(group, user, duration).await?;
                Ok(Value::Null)
            }
            "set_group_whole_ban" => {
                let group = param_int(params, "group_id")?;
                let enable = params
                    .get("enable")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                self.api.set_group_whole_ban(group, enable).await?;
                Ok(Value::Null)
            }
            "set_group_kick" => {
                let group = param_int(params, "group_id")?;
                let user = param_int(params, "user_id")?;
                let reject = params
                    .get("reject_add_request")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                self.api.set_group_kick(group, user, reject).await?;
                Ok(Value::Null)
            }
            "set_group_card" => {
                let group = param_int(params, "group_id")?;
                let user = param_int(params, "user_id")?;
                let card = text(params.get("card"));
                self.api.set_group_card(group, user, &card).await?;
                Ok(Value::Null)
            }
            "set_group_name" => {
                let group = param_int(params, "group_id")?;
                let name = param_str(params, "group_name")?;
                self.api.set_group_name(group, &name).await?;
                Ok(Value::Null)
            }
            "set_group_leave" => {
                let group = param_int(params, "group_id")?;
                let dismiss = params
                    .get("is_dismiss")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                self.api.leave_group(group, dismiss).await?;
                Ok(Value::Null)
            }

            // 六、消息与账号的杂项
            "delete_msg" => {
                let message_id = param_str(params, "message_id")?;
                self.api.recall(&message_id).await?;
                Ok(Value::Null)
            }
            "set_msg_emoji_like" => {
                let message_id = param_str(params, "message_id")?;
                let emoji_id = param_str(params, "emoji_id")?;
                let set = params.get("set").and_then(Value::as_bool).unwrap_or(true);
                self.api.set_emoji_like(&message_id, &emoji_id, set).await?;
                Ok(Value::Null)
            }
            "send_like" => {
                let user = param_int(params, "user_id")?;
                let count = int(params.get("times")).unwrap_or(10).clamp(1, 20) as u32;
                self.api.send_like(user, count).await?;
                Ok(Value::Null)
            }
            "send_poke" | "group_poke" | "friend_poke" => self.poke(params).await,
            "set_friend_add_request" => {
                let flag = param_str(params, "flag")?;
                let accept = params
                    .get("approve")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                let remark = text(params.get("remark"));
                self.api
                    .answer_friend_request(&flag, accept, &remark)
                    .await?;
                Ok(Value::Null)
            }
            "set_group_add_request" => {
                let flag = param_str(params, "flag")?;
                let approve = params
                    .get("approve")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                let reason = text(params.get("reason"));
                self.api
                    .answer_group_request(&flag, approve, &reason)
                    .await?;
                Ok(Value::Null)
            }

            // 七、能力自检：两类媒体都能发
            "can_send_image" | "can_send_record" => Ok(json!({ "yes": true })),

            "get_status" => Ok(json!({
                "online": true,
                "good": true,
                // go-cqhttp 的扩展字段：下游（Yunzai 等）从 stat 里读运行统计
                "stat": {
                    "start_time": self.start_time,
                    "sent_msg_cnt": self.sent.load(Ordering::Relaxed),
                    "recv_msg_cnt": self.recv.load(Ordering::Relaxed),
                },
            })),
            "get_version_info" => Ok(json!({
                "app_name": "nekyra",
                "app_version": env!("CARGO_PKG_VERSION"),
                "protocol_version": "v11",
            })),

            // 八、扩展能力（对齐 NapCat / go-cqhttp）
            "set_qq_profile" => {
                let nickname = text(params.get("nickname"));
                let personal_note = text(
                    params
                        .get("personal_note")
                        .or_else(|| params.get("long_nick")),
                );
                // 性别：接受 "male"/"female" 或 0/1/2，统一成字符串交给实现侧
                let sex = match params.get("sex") {
                    Some(Value::String(value)) => value.clone(),
                    Some(Value::Number(value)) => value.to_string(),
                    _ => String::new(),
                };
                self.api
                    .set_profile(&nickname, &personal_note, &sex)
                    .await?;
                Ok(Value::Null)
            }
            "set_qq_avatar" => {
                let file = param_str(params, "file")?;
                self.api.set_avatar(&file).await?;
                Ok(Value::Null)
            }
            // NapCat 里这几个本来就是空实现，给 null 即可
            "_set_model_show" | "send_group_sign" | "get_guild_list"
            | "get_guild_service_profile" => Ok(Value::Null),

            "get_online_clients" => Ok(self.api.online_clients().await?),

            "delete_friend" => {
                let user = param_int(params, "user_id")?;
                self.api.delete_friend(user).await?;
                Ok(Value::Null)
            }

            "set_group_admin" => {
                let group = param_int(params, "group_id")?;
                let user = param_int(params, "user_id")?;
                let enable = params
                    .get("enable")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                self.api.set_group_admin(group, user, enable).await?;
                Ok(Value::Null)
            }
            "set_group_portrait" => {
                let group = param_int(params, "group_id")?;
                let file = param_str(params, "file")?;
                self.api.set_group_portrait(group, &file).await?;
                Ok(Value::Null)
            }

            "get_essence_msg_list" => {
                let group = param_int(params, "group_id")?;
                let list = self.api.essence_list(group).await?;
                Ok(Value::Array(
                    list.iter()
                        .map(|(message, random)| {
                            json!({
                                "msg_seq": message.seq,
                                "msg_random": random,
                                "sender_id": message.sender.uin,
                                "sender_nick": message.sender.nickname,
                                "operator_id": 0,
                                "operator_nick": "",
                                "message_id": message.id,
                                "operator_time": 0,
                                "content": convert::segments(&message.elements),
                            })
                        })
                        .collect(),
                ))
            }
            "set_essence_msg" => {
                let message_id = param_str(params, "message_id")?;
                self.api.set_essence(&message_id).await?;
                Ok(Value::Null)
            }
            "delete_essence_msg" => {
                let message_id = param_str(params, "message_id")?;
                self.api.delete_essence(&message_id).await?;
                Ok(Value::Null)
            }

            "download_file" => {
                let url = param_str(params, "url")?;
                let name = text(params.get("name").or_else(|| params.get("file")));
                let path = self.api.download_file(&url, &name).await?;
                Ok(json!({ "file": path }))
            }
            "upload_private_file" | "upload_group_file" => {
                let scene = if action == "upload_group_file" {
                    Scene::Group
                } else {
                    Scene::Private
                };
                let peer = match scene {
                    Scene::Private => param_int(params, "user_id")?,
                    Scene::Group => param_int(params, "group_id")?,
                };
                let file = param_str(params, "file")?;
                let mut name = text(params.get("name"));
                if name.is_empty() {
                    // 没给名字就取路径最后一段，至少让客户端有文件名可用
                    name = file
                        .rsplit(['/', '\\'])
                        .next()
                        .unwrap_or_default()
                        .to_string();
                }
                // 群文件可以放进指定文件夹：NapCat 的 folder 与 folder_id 是同一个东西，
                // `/` 表示根目录；私聊没有文件夹的概念，给了也忽略
                let folder = match scene {
                    Scene::Group => {
                        let folder = text(params.get("folder").or_else(|| params.get("folder_id")));
                        Some(folder)
                            .filter(|folder| !folder.is_empty() && folder != "/")
                    }
                    Scene::Private => None,
                };
                let element = Element::File {
                    name,
                    url: Some(file),
                    size: None,
                    folder,
                };
                let message_id = self.api.send(ContactId { scene, peer }, vec![element]).await?;
                self.count_sent();
                Ok(json!({ "file_id": Value::Null, "message_id": message_id }))
            }
            "get_private_file_url" | "get_group_file_url" => Err(Error::Protocol(
                "取不到文件直链：NapCat 走 OIDB 包，内核桥没有这条通路".to_string(),
            )),

            "delete_group_file" => {
                let group = param_int(params, "group_id")?;
                let file_id = param_str(params, "file_id")?;
                self.api.delete_group_file(group, &file_id).await?;
                Ok(Value::Null)
            }
            "create_group_file_folder" => {
                let group = param_int(params, "group_id")?;
                let name = param_str(params, "name")?;
                Ok(self.api.create_group_folder(group, &name).await?)
            }
            "get_group_file_system_info" => {
                let group = param_int(params, "group_id")?;
                Ok(self.api.group_file_system(group).await?)
            }
            "get_group_files_by_folder" => {
                let group = param_int(params, "group_id")?;
                let folder = text(params.get("folder_id").or_else(|| params.get("folder")));
                let count = int(params.get("file_count")).unwrap_or(50).clamp(1, 500) as u32;
                Ok(self.api.group_files(group, &folder, count).await?)
            }
            "get_group_root_files" => {
                let group = param_int(params, "group_id")?;
                let count = int(params.get("file_count")).unwrap_or(50).clamp(1, 500) as u32;
                Ok(self.api.group_root_files(group, count).await?)
            }

            // 客户端当前版本没有这些内核接口，NapCat 也未实现
            "set_group_special_title" => Err(Error::Protocol(
                "set_group_special_title: 当前客户端版本没有设置专属头衔的内核接口，NapCat 也未实现"
                    .to_string(),
            )),
            "get_group_honor_info" => Err(Error::Protocol(
                "get_group_honor_info: 群荣誉需要 Web 凭据走 HTTP，内核桥没有这条通路".to_string(),
            )),
            "send_guild_channel_msg" => Err(Error::Protocol(
                "send_guild_channel_msg: 频道消息的内核接口不可达，NapCat 当前源码也未实现".to_string(),
            )),
            "get_guild_meta_by_guest" | "get_guild_channel_list" | "get_guild_member_list"
            | "get_guild_member_profile" => Err(Error::Protocol(format!(
                "{action}: 频道接口的内核方法不可达，NapCat 当前源码也未实现"
            ))),

            "get_cookies" => {
                let domain = param_str(params, "domain")?;
                Ok(self.api.cookies(&domain).await?)
            }
            "get_csrf_token" => {
                let domain = text(params.get("domain"));
                let token = self.api.csrf_token(&domain).await?;
                Ok(json!({ "token": token }))
            }

            other => self.api.raw(other, params.clone()).await,
        }
    }

    /// 拉一段会话历史：`count` 条，按时间升序放进 `messages`。
    ///
    /// 形状与 `get_forward_msg` 一致，两边都是「一串消息」，下游不用分两套解。
    /// 给了 `message_seq` 就以那条为界往更早取（往上翻页），没给就取最新一批。
    async fn history(&self, scene: Scene, params: &Value) -> Result<Value> {
        let peer = match scene {
            Scene::Private => param_int(params, "user_id")?,
            Scene::Group => param_int(params, "group_id")?,
        };
        let count = int(params.get("count")).unwrap_or(20).clamp(1, 200) as u32;
        let contact = ContactId { scene, peer };
        // `message_seq` 是可选游标：0 或缺省都当「取最新」
        let seq = int(params.get("message_seq")).unwrap_or(0);
        let list = if seq > 0 {
            self.api.history_by_seq(contact, seq, count).await?
        } else {
            self.api.history(contact, None, count).await?
        };
        Ok(json!({
            "messages": list
                .iter()
                .map(|message| convert::message_json(message, self.self_id(), self.format))
                .collect::<Vec<_>>(),
        }))
    }

    async fn send(&self, scene: Scene, params: &Value) -> Result<Value> {
        let peer = match scene {
            Scene::Private => param_int(params, "user_id")?,
            Scene::Group => param_int(params, "group_id")?,
        };
        let elements = parse_message(params.get("message").unwrap_or(&Value::Null))?;
        let message_id = self.api.send(ContactId { scene, peer }, elements).await?;
        self.count_sent();
        Ok(json!({ "message_id": message_id }))
    }

    async fn send_auto(&self, params: &Value) -> Result<Value> {
        let scene = match params.get("message_type").and_then(Value::as_str) {
            Some("group") => Scene::Group,
            Some("private") => Scene::Private,
            _ if params.get("group_id").is_some() => Scene::Group,
            _ => Scene::Private,
        };
        self.send(scene, params).await
    }

    /// 戳一戳：带 `group_id` 就是群戳，否则按私聊戳对方。
    ///
    /// 规范里 `send_poke` 的 `group_id` 是可选的，`group_poke` / `friend_poke`
    /// 只是同一件事的两个别名，所以都收在这里。
    async fn poke(&self, params: &Value) -> Result<Value> {
        let user = param_int(params, "user_id")?;
        let contact = match int(params.get("group_id")) {
            Some(group) if group > 0 => ContactId {
                scene: Scene::Group,
                peer: group,
            },
            _ => ContactId {
                scene: Scene::Private,
                peer: user,
            },
        };
        self.api.poke(contact, user).await?;
        Ok(Value::Null)
    }

    async fn send_forward(&self, scene: Scene, params: &Value) -> Result<Value> {
        let peer = match scene {
            Scene::Private => param_int(params, "user_id")?,
            Scene::Group => param_int(params, "group_id")?,
        };
        // 规范用 `messages`；有的实现只给 `message`，两个都认
        let raw = params
            .get("messages")
            .or_else(|| params.get("message"))
            .cloned()
            .unwrap_or(Value::Null);
        let nodes = parse_forward(&raw)?;
        let message_id = self
            .api
            .send_forward(ContactId { scene, peer }, nodes)
            .await?;
        self.count_sent();
        Ok(json!({ "message_id": message_id, "forward_id": message_id }))
    }
}

/// 好友列表 → OneBot 形态。
fn friends(list: &[Contact]) -> Value {
    Value::Array(
        list.iter()
            .map(|contact| {
                json!({
                    "user_id": contact.id.peer,
                    "nickname": contact.name,
                    "remark": contact.remark.clone().unwrap_or_default(),
                })
            })
            .collect(),
    )
}

/// 群列表 → OneBot 形态。
///
/// 客户端给的名单里没有人数，这里填 0 而不是编一个数：要人数走 `get_group_info`。
fn groups(list: &[Contact]) -> Value {
    Value::Array(
        list.iter()
            .map(|contact| {
                json!({
                    "group_id": contact.id.peer,
                    "group_name": contact.name,
                    "member_count": 0,
                    "max_member_count": 0,
                })
            })
            .collect(),
    )
}

/// 群详情 → OneBot 形态。客户端字段名各版本不同，认几个常见的。
fn group_json(detail: &Value) -> Value {
    let info = detail.get("groupInfo").unwrap_or(detail);
    let name = text(info.get("groupName"));
    let name = if name.is_empty() {
        text(info.get("group_name"))
    } else {
        name
    };
    json!({
        "group_id": int(info.get("groupCode")).or_else(|| int(info.get("group_id"))).unwrap_or(0),
        "group_name": name,
        "member_count": int(info.get("memberCount")).unwrap_or(0),
        "max_member_count": int(info.get("maxMemberCount")).unwrap_or(0),
    })
}

/// 成员/陌生人 → OneBot 形态。
fn sender_json(sender: &Sender) -> Value {
    json!({
        "user_id": sender.uin,
        "nickname": sender.nickname,
        "card": sender.card.clone().unwrap_or_default(),
    })
}

/// 陌生人资料 → OneBot 形态。客户端把资料分成 core/base/ext/vas 几块。
fn stranger_json(user: i64, detail: &Value) -> Value {
    let core = detail.get("coreInfo").unwrap_or(&Value::Null);
    let base = detail.get("baseInfo").unwrap_or(&Value::Null);
    let ext = detail.get("commonExt").unwrap_or(&Value::Null);
    let vas = detail.get("vasInfo").unwrap_or(&Value::Null);
    json!({
        "user_id": user,
        "nickname": text(core.get("nick")),
        "sex": sex_json(int(base.get("sex")).unwrap_or(0)),
        "age": int(base.get("age")).unwrap_or(0),
        "qid": text(base.get("qid")),
        "level": int(ext.get("qqLevel")).unwrap_or(0),
        "remark": text(core.get("remark")),
        "long_nick": text(base.get("longNick")),
        "is_vip": vas.get("svipFlag").and_then(Value::as_bool).unwrap_or(false),
        "vip_level": int(vas.get("vipLevel")).unwrap_or(0),
    })
}

/// 客户端用 1/2 表示性别，OneBot 要字符串。
fn sex_json(sex: i64) -> &'static str {
    match sex {
        1 => "male",
        2 => "female",
        _ => "unknown",
    }
}

/// 合并转发的一个节点 → OneBot 形态。
fn node_json(node: &ForwardNode) -> Value {
    json!({
        "sender": { "user_id": node.uin, "nickname": node.nickname },
        "time": 0,
        "message_type": "node",
        "message_id": node.id.clone().unwrap_or_default(),
        "content": convert::segments(&node.elements),
    })
}

fn param_int(params: &Value, key: &str) -> Result<i64> {
    int(params.get(key)).ok_or_else(|| Error::Protocol(format!("缺少参数 {key}")))
}

/// 当前 unix 秒。
fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

fn param_str(params: &Value, key: &str) -> Result<String> {
    let value = text(params.get(key));
    if value.is_empty() {
        Err(Error::Protocol(format!("缺少参数 {key}")))
    } else {
        Ok(value)
    }
}
