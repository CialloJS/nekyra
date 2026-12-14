use thiserror::Error;

#[derive(Debug, Error)]
pub enum Error {
    #[error("配置错误: {0}")]
    Config(String),
    #[error("接管失败: {0}")]
    Qqnt(String),
    #[error("协议错误: {0}")]
    Protocol(String),
    /// 客户端还没就绪（还在登录、会话尚未初始化）：过一会儿再问就好。
    #[error("还没就绪: {0}")]
    NotReady(String),
    #[error("接口不支持: {0}")]
    Unsupported(String),
    #[error("IO 错误: {0}")]
    Io(#[from] std::io::Error),
    #[error("序列化错误: {0}")]
    Json(#[from] serde_json::Error),
}

pub type Result<T, E = Error> = std::result::Result<T, E>;
