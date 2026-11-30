use serde::Serialize;

/// 后端统一错误类型。序列化给前端时为 `{ code, message }`，前端按 code 区分处理、直接展示 message。
#[derive(Debug, thiserror::Error)]
pub enum AppError {
    #[error("数据库错误：{0}")]
    Db(#[from] rusqlite::Error),

    #[error("文件读写错误：{0}")]
    Io(#[from] std::io::Error),

    #[error("系统凭据库不可用：{0}")]
    Keyring(String),

    #[error("加密数据无法解密（主密钥可能已丢失或被替换）")]
    SecretUnavailable,

    #[error("未找到：{0}")]
    NotFound(String),

    #[error("参数无效：{0}")]
    Invalid(String),

    #[error("内部错误：{0}")]
    Internal(String),
}

impl AppError {
    fn code(&self) -> &'static str {
        match self {
            AppError::Db(_) => "db",
            AppError::Io(_) => "io",
            AppError::Keyring(_) => "keyring",
            AppError::SecretUnavailable => "secret_unavailable",
            AppError::NotFound(_) => "not_found",
            AppError::Invalid(_) => "invalid",
            AppError::Internal(_) => "internal",
        }
    }
}

impl Serialize for AppError {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let mut st = s.serialize_struct("AppError", 2)?;
        st.serialize_field("code", self.code())?;
        st.serialize_field("message", &self.to_string())?;
        st.end()
    }
}

impl From<keyring::Error> for AppError {
    fn from(e: keyring::Error) -> Self {
        AppError::Keyring(e.to_string())
    }
}

pub type AppResult<T> = Result<T, AppError>;
