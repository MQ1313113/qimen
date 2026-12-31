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

    /// SSH 连接 / 通道错误（已转成中文说明）
    #[error("{0}")]
    Ssh(String),

    /// Redis 协议 / 命令错误（服务器返回的错误原文）
    #[error("{0}")]
    Redis(String),

    /// 数据库服务器返回的 SQL 错误（原文，前端直接展示）
    #[error("{0}")]
    Sql(String),

    #[error("认证失败：{0}")]
    AuthFailed(String),

    #[error("已拒绝服务器的主机指纹，连接已中止")]
    HostKeyRejected,

    #[error("操作超时：{0}")]
    Timeout(String),

    #[error("已取消")]
    Cancelled,

    /// 危险操作需要用户二次确认（前端据 code 弹确认框，确认后带 confirmed=true 重发）
    #[error("{0}")]
    NeedsConfirm(String),

    /// 一件要做一阵子的事（执行部署命令）在真正动手之前就被拒绝了：参数不对、正在做别的……
    /// 什么都还没做。前端据 code 把原因显示在原来的对话框里（填的东西留着），不记成一次失败的执行
    #[error("{0}")]
    NotStarted(String),

    /// 检查 / 下载 / 安装新版本时出的错（话已经是给用户看的中文）
    #[error("{0}")]
    Update(String),

    /// git 命令失败 / 被拒绝（话已经整理成给用户看的中文）
    #[error("{0}")]
    Git(String),

    /// MQ 调试工具：连不上 / 服务器拒绝 / 发送失败（话已经整理成给用户看的中文）
    #[error("{0}")]
    Mq(String),
}

impl AppError {
    pub(crate) fn code(&self) -> &'static str {
        match self {
            AppError::Db(_) => "db",
            AppError::Io(_) => "io",
            AppError::Keyring(_) => "keyring",
            AppError::SecretUnavailable => "secret_unavailable",
            AppError::NotFound(_) => "not_found",
            AppError::Invalid(_) => "invalid",
            AppError::Internal(_) => "internal",
            AppError::Ssh(_) => "ssh",
            AppError::Redis(_) => "redis",
            AppError::Sql(_) => "sql",
            AppError::AuthFailed(_) => "auth_failed",
            AppError::HostKeyRejected => "host_key_rejected",
            AppError::Timeout(_) => "timeout",
            AppError::Cancelled => "cancelled",
            AppError::NeedsConfirm(_) => "needs_confirm",
            AppError::NotStarted(_) => "not_started",
            AppError::Update(_) => "update",
            AppError::Git(_) => "git",
            AppError::Mq(_) => "mq",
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

impl From<russh::Error> for AppError {
    fn from(e: russh::Error) -> Self {
        use russh::Error as E;
        let msg = match &e {
            E::NoCommonAlgo { kind, .. } => {
                format!("无法与服务器协商 {kind:?} 算法（服务器过旧或限制了算法），请把服务器的 sshd 日志发给开发者")
            }
            E::KeepaliveTimeout => "心跳超时，网络可能已中断".into(),
            E::ConnectionTimeout | E::InactivityTimeout => "连接超时".into(),
            E::HUP | E::Disconnect => "服务器已断开连接".into(),
            E::Version => "对方不是 SSH 服务（版本握手失败），请检查端口".into(),
            E::Kex | E::KexInit => "密钥交换失败".into(),
            E::WrongServerSig => "服务器签名校验失败".into(),
            E::DecryptionError | E::PacketAuth => "数据包校验失败，网络或中间设备可能篡改了数据".into(),
            E::ChannelOpenFailure(f) => format!("服务器拒绝打开通道（{f:?}）"),
            E::RequestDenied => "服务器拒绝了该请求".into(),
            E::IO(io) => return io_to_app(io),
            other => format!("SSH 错误：{other}"),
        };
        AppError::Ssh(msg)
    }
}

/// 网络层错误转成用户能看懂的说明
pub fn io_to_app(e: &std::io::Error) -> AppError {
    use std::io::ErrorKind as K;
    let msg = match e.kind() {
        K::ConnectionRefused => "连接被拒绝（端口未开放或被防火墙拦截）".into(),
        K::TimedOut => "连接超时（主机不可达或被防火墙丢包）".into(),
        K::ConnectionReset | K::ConnectionAborted | K::BrokenPipe | K::UnexpectedEof => "连接被对方中断".into(),
        K::HostUnreachable | K::NetworkUnreachable => "网络不可达".into(),
        K::AddrNotAvailable => "地址不可用".into(),
        _ => format!("网络错误：{e}"),
    };
    AppError::Ssh(msg)
}

impl From<russh::keys::Error> for AppError {
    fn from(e: russh::keys::Error) -> Self {
        use russh::keys::Error as E;
        match e {
            E::KeyIsEncrypted => AppError::AuthFailed("私钥已加密，需要口令".into()),
            E::CouldNotReadKey | E::KeyIsCorrupt => {
                AppError::AuthFailed("私钥文件无法解析（格式不支持或口令错误）".into())
            }
            E::UnsupportedKeyType { key_type_string, .. } => {
                AppError::AuthFailed(format!("不支持的私钥类型：{key_type_string}"))
            }
            other => AppError::AuthFailed(format!("私钥错误：{other}")),
        }
    }
}

pub type AppResult<T> = Result<T, AppError>;
