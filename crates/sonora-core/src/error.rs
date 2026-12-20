//! 统一错误类型：所有 Tauri 命令返回 `Result<T, AppError>`，序列化为字符串消息。
use serde::Serialize;

#[derive(Debug, Serialize)]
#[serde(tag = "kind", content = "message")]
pub enum AppError {
    Io(String),
    Db(String),
    Decode(String),
    NotFound(String),
    Invalid(String),
    Other(String),
}

impl std::fmt::Display for AppError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AppError::Io(m)
            | AppError::Db(m)
            | AppError::Decode(m)
            | AppError::NotFound(m)
            | AppError::Invalid(m)
            | AppError::Other(m) => write!(f, "{m}"),
        }
    }
}

impl std::error::Error for AppError {}

impl From<std::io::Error> for AppError {
    fn from(e: std::io::Error) -> Self {
        AppError::Io(e.to_string())
    }
}

impl From<String> for AppError {
    fn from(e: String) -> Self {
        AppError::Other(e)
    }
}

pub type AppResult<T> = Result<T, AppError>;
