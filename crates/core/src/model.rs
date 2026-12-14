use serde::{Deserialize, Serialize};

pub type Uin = i64;

/// 会话场景。私聊与群聊共用一套消息结构，差异只在 peer 语义。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Scene {
    Private,
    Group,
}

impl Scene {
    pub fn as_str(self) -> &'static str {
        match self {
            Scene::Private => "private",
            Scene::Group => "group",
        }
    }
}

/// 会话标识：场景 + 对端。私聊 peer 是好友 uin，群聊 peer 是群号。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ContactId {
    pub scene: Scene,
    pub peer: Uin,
}

impl ContactId {
    pub fn private(uin: Uin) -> Self {
        Self {
            scene: Scene::Private,
            peer: uin,
        }
    }

    pub fn group(code: Uin) -> Self {
        Self {
            scene: Scene::Group,
            peer: code,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Account {
    pub uin: Uin,
    pub nickname: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Sender {
    pub uin: Uin,
    pub nickname: String,
    /// 群名片：与昵称不同时才由内核给出
    #[serde(default)]
    pub card: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Contact {
    pub id: ContactId,
    pub name: String,
    #[serde(default)]
    pub remark: Option<String>,
}

/// 会话列表里的一行：客户端记着的「最近联系过」。
///
/// 网页要的置顶、未读、最后活跃时刻都只在这里有；历史消息另走一遍拉取，
/// 两者靠 `ContactId` 对上。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecentContact {
    pub id: ContactId,
    /// 会话显示名：群名或好友备注。内核没给就是空，由上层再拿联系人补。
    #[serde(default)]
    pub name: String,
    /// 最后一条消息的时刻，与 `Message::timestamp` 同一把尺子（内核 `msgTime`，秒）
    #[serde(default)]
    pub last_time: i64,
    /// 未读数：以客户端为准，比我们自己数的更接近「手机上看过没」
    #[serde(default)]
    pub unread: u32,
    /// 置顶
    #[serde(default)]
    pub top: bool,
    /// 消息免打扰：来了消息不提醒。网页上不显示红点，改显示灰点。
    #[serde(default)]
    pub muted: bool,
    /// 收进群助手：群的「收进群助手且不提醒」。网页上归到「群助手」里，
    /// 同样只显示灰点。
    #[serde(default)]
    pub folded: bool,
    /// 左栏那一行的预览：客户端给的最后一条消息摘要（`msgAbstract`）。
    ///
    /// 中枢里还没这个会话的消息时靠它填，不然那一行是空白的；中枢里已经有
    /// 更新的消息时以中枢为准。
    #[serde(default)]
    pub last_text: String,
}

/// 合并转发里的一条消息节点。
///
/// 两种来源：引用已有消息（只给 `id`），或自定义节点（给发送者与内容）。
/// 后者客户端组装不了——它只会把已存在的消息拼成合并转发——所以发送时
/// 只认引用式节点。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ForwardNode {
    /// 引用已有消息时给消息 id
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub uin: Uin,
    #[serde(default)]
    pub nickname: String,
    #[serde(default)]
    pub elements: Vec<Element>,
}

/// 音乐分享的来源：QQ 音乐 / 网易云 / 虾米 / 自定义。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Music {
    /// `qq` / `163` / `xm` / `custom`
    pub kind: String,
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
    /// 自定义音乐才有：音频直链
    #[serde(default)]
    pub audio: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub content: Option<String>,
    #[serde(default)]
    pub image: Option<String>,
}

/// 消息元素。所有外部协议（OneBot / Milky / 自定义）都先归一到这里。
///
/// 覆盖 OneBot 11 的全部消息段：文本、表情、图片、语音、视频、文件、@、
/// 引用、卡片、骰子/猜拳、商城表情、markdown、音乐、推荐、位置、链接、
/// 合并转发、匿名。协议侧只做「字段搬运」，语义判断留给这里。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Element {
    Text {
        text: String,
    },
    At {
        uin: Uin,
        #[serde(default)]
        name: Option<String>,
    },
    /// @全体成员。与 At 分开：内核里它是 `atType=1`，没有具体对象。
    MentionAll,
    Face {
        id: String,
        /// 大表情（`faceType=2`）
        #[serde(default)]
        big: bool,
    },
    Image {
        #[serde(default)]
        url: Option<String>,
        #[serde(default)]
        file: Option<String>,
        #[serde(default)]
        summary: Option<String>,
        /// 0 普通图片 / 1 表情包
        #[serde(default)]
        sub_type: u8,
        /// 像素宽。调用方给了就用给的，缺了由客户端自己的解码器量出来
        #[serde(default)]
        width: Option<u32>,
        #[serde(default)]
        height: Option<u32>,
    },
    /// 语音（OneBot 的 `record`）。
    Voice {
        #[serde(default)]
        url: Option<String>,
        #[serde(default)]
        file: Option<String>,
        #[serde(default)]
        duration: Option<u32>,
        /// 变声（`magic`）：只是标记，客户端自行决定是否套用
        #[serde(default)]
        magic: bool,
    },
    Video {
        #[serde(default)]
        url: Option<String>,
        #[serde(default)]
        file: Option<String>,
        #[serde(default)]
        summary: Option<String>,
        /// 像素宽。调用方给了就先用；缺了由客户端抽出的视频封面量出来
        #[serde(default)]
        width: Option<u32>,
        #[serde(default)]
        height: Option<u32>,
    },
    File {
        name: String,
        #[serde(default)]
        url: Option<String>,
        #[serde(default)]
        size: Option<u64>,
        /// 群文件所在的文件夹 id。空表示群根目录；私聊文件没有这个概念。
        #[serde(default)]
        folder: Option<String>,
    },
    Reply {
        id: String,
    },
    /// 轻量应用卡片（OneBot 的 `json`）。
    Json {
        data: String,
    },
    /// XML 卡片（OneBot 的 `xml`）。
    Xml {
        data: String,
    },
    /// 戳一戳。客户端没有对应的消息元素，只能单独调接口。
    Poke {
        id: String,
    },
    Dice {
        id: String,
    },
    Rps {
        id: String,
    },
    /// 商城表情（表情包）。
    Mface {
        emoji_id: String,
        #[serde(default)]
        emoji_package_id: String,
        #[serde(default)]
        key: String,
        #[serde(default)]
        summary: Option<String>,
    },
    Markdown {
        content: String,
    },
    Music(Music),
    /// 推荐好友 / 推荐群。
    Contact {
        /// `qq` 或 `group`
        kind: String,
        id: String,
    },
    Location {
        lat: f64,
        lon: f64,
        #[serde(default)]
        title: String,
        #[serde(default)]
        content: String,
    },
    Share {
        url: String,
        #[serde(default)]
        title: String,
        #[serde(default)]
        content: String,
        #[serde(default)]
        image: Option<String>,
    },
    /// 合并转发。
    Forward {
        /// 转发已有合并转发时的资源 id
        #[serde(default)]
        id: Option<String>,
        #[serde(default)]
        nodes: Vec<ForwardNode>,
    },
    /// 匿名发言标记：只影响发送时的匿名开关，本身不是消息内容。
    Anonymous {
        #[serde(default)]
        ignore: bool,
    },
    /// 系统提示（灰条）：撤回、入群、拍一拍这类不是谁说的话。
    ///
    /// 客户端里它是一条居中的灰字，不是气泡。以前这类记录在历史里被整条丢掉，
    /// 时间线就比客户端少一截；留成一种元素，两边条数才对得上。
    Tip {
        text: String,
        /// 列表预览用的短句。
        ///
        /// 戳一戳这类灰条的 `text` 里是号码占位（前端拿它换昵称），会话列表
        /// 没有那层上下文，直接显示会是一串号码；另留一份不带号码的。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        brief: Option<String>,
    },
}

impl Element {
    /// 这一种元素是否携带正文（决定要不要为它落盘媒体文件）。
    pub fn is_media(&self) -> bool {
        matches!(
            self,
            Element::Image { .. }
                | Element::Voice { .. }
                | Element::Video { .. }
                | Element::File { .. }
        )
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Message {
    pub id: String,
    /// 会话内的消息序号（内核的 `msgSeq`）。
    ///
    /// OneBot 的 `message_seq` 就是它，历史翻页的游标靠这个对上；实时推上来的
    /// 记录与从库里拉出来的记录都带，取不到时为 0。
    #[serde(default)]
    pub seq: i64,
    pub contact: ContactId,
    pub sender: Sender,
    pub elements: Vec<Element>,
    pub timestamp: i64,
}

impl Message {
    /// 纯文本投影，用于日志与关键词匹配。
    pub fn plain_text(&self) -> String {
        let mut out = String::new();
        for element in &self.elements {
            match element {
                Element::Text { text } => out.push_str(text),
                Element::At { uin, .. } => out.push_str(&format!("@{uin}")),
                Element::MentionAll => out.push_str("@全体成员"),
                Element::Face { .. } | Element::Mface { .. } => out.push_str("[表情]"),
                Element::Image { .. } => out.push_str("[图片]"),
                Element::Voice { .. } => out.push_str("[语音]"),
                Element::Video { .. } => out.push_str("[视频]"),
                Element::File { name, .. } => out.push_str(&format!("[文件:{name}]")),
                Element::Poke { .. } => out.push_str("[戳一戳]"),
                Element::Dice { .. } => out.push_str("[骰子]"),
                Element::Rps { .. } => out.push_str("[猜拳]"),
                Element::Music(_) => out.push_str("[音乐]"),
                Element::Contact { .. } => out.push_str("[推荐]"),
                Element::Location { .. } => out.push_str("[位置]"),
                Element::Share { .. } => out.push_str("[链接]"),
                Element::Forward { .. } => out.push_str("[合并转发]"),
                // markdown 在接收侧已经去过 mqqapi 链接，剩下的就是给人读的正文
                Element::Markdown { content } => out.push_str(content),
                // 卡片是给客户端渲染的原始数据，读不出人话
                Element::Json { .. } | Element::Xml { .. } => {}
                Element::Reply { .. } | Element::Anonymous { .. } => {}
                // 系统提示本身就是给人看的一句话，原样当正文
                Element::Tip { text, .. } => out.push_str(text),
            }
        }
        out
    }
}
