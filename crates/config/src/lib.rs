//! 配置全部来自 TOML 文件，不读取环境变量。
//!
//! 结构体同时实现 `Serialize`：网页控制台改完节点要写回同一个文件，
//! 所以「读」和「写」共用一份定义，不会两边漂移。

use nekyra_core::{Error, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Config {
    #[serde(default)]
    pub qqnt: QqntConfig,
    #[serde(default)]
    pub onebot: OneBotConfig,
    #[serde(default)]
    pub webui: WebuiConfig,
    #[serde(default)]
    pub log: LogConfig,
}

/// 网页控制台配置。
///
/// 默认只听回环地址：控制台能直接以账号身份发消息，不该随手暴露到局域网。
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct WebuiConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_host")]
    pub host: String,
    #[serde(default = "default_webui_port")]
    pub port: u16,
    /// 访问口令。留空表示不校验；对外监听时应当填上。
    #[serde(default)]
    pub token: String,
}

impl Default for WebuiConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            host: default_host(),
            port: default_webui_port(),
            token: String::new(),
        }
    }
}

/// 接管层配置：客户端路径 + 私有模块代理 + 本地通道。
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct QqntConfig {
    /// QQNT 主程序路径，留空则自动探测常见安装位置。
    #[serde(default)]
    pub exe: String,
    /// 客户端 app 目录（含 application.asar），留空则按 exe 推断最新版本。
    #[serde(default)]
    pub app_dir: String,
    /// 私有模块代理 DLL 路径，留空则取本程序同目录的 nekyra_proton.dll。
    #[serde(default)]
    pub proxy_dll: String,
    /// 宿主与客户端桥之间的回环通道端口。
    #[serde(default = "default_channel_port")]
    pub channel_port: u16,
    /// 附加启动参数，原样透传给客户端。
    #[serde(default)]
    pub args: Vec<String>,
    /// 等待客户端桥连入的超时时间。
    #[serde(default = "default_timeout")]
    pub ready_timeout_ms: u64,
    /// 启动时是否用已存账号自动登录；关掉就展示二维码等扫码。
    #[serde(default)]
    pub auto_login: bool,
    /// 是否隐藏客户端窗口。默认不隐藏：不建独立桌面、也不封窗，窗口和托盘
    /// 跟用户自己双击打开时一样。设成 true 才建独立桌面把窗口藏起来（仅 Windows），
    /// 桌面建不起来再靠桥封窗兜底。
    #[serde(default)]
    pub silent: bool,
    /// 客户端自己的数据目录。用户自己也开着 QQ，共用 profile 就会互相踩，
    /// 所以默认隔出一份独立的。留空则落在 `%APPDATA%\nekyra\qqnt`。
    #[serde(default)]
    pub data_dir: String,
}

impl Default for QqntConfig {
    fn default() -> Self {
        Self {
            exe: String::new(),
            app_dir: String::new(),
            proxy_dll: String::new(),
            channel_port: default_channel_port(),
            args: Vec::new(),
            ready_timeout_ms: default_timeout(),
            auto_login: false,
            silent: false,
            data_dir: String::new(),
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct OneBotConfig {
    /// 本账号在别的端发出的消息是否也当事件上报。默认不上报：下游会把
    /// 它当成「收到」，自己的机器人回了自己的话，容易自问自答。
    #[serde(default)]
    pub report_self: bool,
    /// 心跳间隔（毫秒），0 表示不发心跳。下游靠它判断连接还活着。
    #[serde(default = "default_heartbeat")]
    pub heartbeat_ms: u64,
    /// 每条事件在宿主日志里留一行人类可读记录。
    #[serde(default = "default_true")]
    pub log_events: bool,
    /// 上报体里 `message` 的形态：`array`（消息段数组）或 `string`（CQ 码）。
    /// `raw_message` 一直是 CQ 码，两个形态都带。
    #[serde(default = "default_post_format")]
    pub post_format: String,
    #[serde(default)]
    pub http: HttpConfig,
    #[serde(default)]
    pub ws: WsConfig,
    #[serde(default)]
    pub reverse_ws: Vec<ReverseWsConfig>,
    /// HTTP 上报：OneBot 当客户端，把事件 POST 到这些地址
    #[serde(default)]
    pub http_post: Vec<HttpPostConfig>,
}

impl Default for OneBotConfig {
    fn default() -> Self {
        Self {
            report_self: false,
            heartbeat_ms: default_heartbeat(),
            log_events: true,
            post_format: default_post_format(),
            http: HttpConfig::default(),
            ws: WsConfig::default(),
            reverse_ws: Vec::new(),
            http_post: Vec::new(),
        }
    }
}

/// HTTP 上报的一个目标：事件按 OneBot 11 的 POST 上报格式推过去。
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
pub struct HttpPostConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub url: String,
    #[serde(default)]
    pub token: String,
    #[serde(default = "default_post_timeout")]
    pub timeout_ms: u64,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct HttpConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_host")]
    pub host: String,
    #[serde(default = "default_http_port")]
    pub port: u16,
    #[serde(default)]
    pub token: String,
}

impl Default for HttpConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            host: default_host(),
            port: default_http_port(),
            token: String::new(),
        }
    }
}

/// 正向 WebSocket 复用 HTTP 端口，这里只控制是否开放。
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct WsConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub token: String,
}

impl Default for WsConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            token: String::new(),
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
pub struct ReverseWsConfig {
    pub url: String,
    #[serde(default)]
    pub token: String,
    #[serde(default = "default_reconnect")]
    pub reconnect_ms: u64,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct LogConfig {
    #[serde(default = "default_level")]
    pub level: String,
    #[serde(default = "default_true")]
    pub color: bool,
}

impl Default for LogConfig {
    fn default() -> Self {
        Self {
            level: default_level(),
            color: true,
        }
    }
}

impl Config {
    pub fn load(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let text = std::fs::read_to_string(path)
            .map_err(|e| Error::Config(format!("读取 {} 失败: {e}", path.display())))?;
        toml::from_str(&text)
            .map_err(|e| Error::Config(format!("解析 {} 失败: {e}", path.display())))
    }

    /// 整份写回文件。
    ///
    /// 先写 `.tmp` 再改名：中途崩了也不会留下半个配置文件，
    /// 大不了还是上一份完整的内容。
    pub fn save(&self, path: impl AsRef<Path>) -> Result<()> {
        let path = path.as_ref();
        let text = toml::to_string_pretty(self)
            .map_err(|e| Error::Config(format!("序列化配置失败: {e}")))?;
        let tmp = path.with_extension("toml.tmp");
        std::fs::write(&tmp, text)
            .map_err(|e| Error::Config(format!("写入 {} 失败: {e}", tmp.display())))?;
        std::fs::rename(&tmp, path)
            .map_err(|e| Error::Config(format!("替换 {} 失败: {e}", path.display())))?;
        Ok(())
    }
}

/// 配置文件在哪：命令行第一个参数，缺省就是工作目录下的 `config.toml`。
///
/// 启动和「网页上保存配置」必须用同一套规则，否则会写到两个地方去。
pub fn config_path() -> PathBuf {
    std::env::args()
        .nth(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("config.toml"))
}

fn default_true() -> bool {
    true
}

fn default_channel_port() -> u16 {
    9228
}

fn default_timeout() -> u64 {
    20_000
}

fn default_host() -> String {
    "127.0.0.1".to_string()
}

fn default_http_port() -> u16 {
    5700
}

fn default_webui_port() -> u16 {
    5701
}

fn default_reconnect() -> u64 {
    3_000
}

/// HTTP 上报的超时：框架那边处理慢的时候别把事件卡死在队列里。
fn default_post_timeout() -> u64 {
    5_000
}

fn default_heartbeat() -> u64 {
    5_000
}

/// 默认上报消息段数组：CQ 码字符串会丢结构化字段（图片子类型、合并转发节点）。
fn default_post_format() -> String {
    "array".to_string()
}

fn default_level() -> String {
    "info".to_string()
}
