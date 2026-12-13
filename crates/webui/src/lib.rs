//! 网页控制台（WebUI）。
//!
//! 一块是给浏览器看的数据：登录状态、最近消息、联系人；另一块是实时推送：
//! 事件总线上有什么，浏览器就跟着看到什么。前端是独立的 React 工程，
//! 构建产物在 `webui/dist`，编译时嵌进二进制，部署只丢一个文件。
//!
//! 这里只做「搬」与「存」，不解释协议：事件已经在 `nekyra-core` 里归一过了。

pub mod assets;
pub mod console;
pub mod dto;
pub mod host;
pub mod hub;
pub mod logbuf;
pub mod routes;
pub mod serve;

pub use hub::{ChatMessage, ChatSummary, Hub, LoginSnapshot, UiEvent};
pub use logbuf::writer as log_writer;
pub use serve::serve;
