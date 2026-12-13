//! Nekyra 核心：与具体接管方式无关的领域模型、事件与能力契约。

pub mod api;
pub mod bus;
pub mod error;
pub mod event;
pub mod model;
pub mod value;

pub use api::{LoginAccount, QqntApi, RECENT_MAX, RECENT_PAGE};
pub use bus::Bus;
pub use error::{Error, Result};
pub use event::{Event, FileBrief, Notice, Request};
pub use model::{
    Account, Contact, ContactId, Element, ForwardNode, Message, Music, RecentContact, Scene,
    Sender, Uin,
};
pub use value::{flag, int, text, text_or_none};
