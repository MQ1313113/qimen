use serde::{Deserialize, Serialize};

use crate::error::AppError;

/// 连接类型。字符串形式（snake_case）同时用于 SQLite 存储和前端 IPC。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectionKind {
    Ssh,
    Redis,
    Mysql,
    Postgres,
    Sqlite,
    SqlServer,
    Kingbase,
    ClickHouse,
    MongoDb,
    Oracle,
    Dameng,
    CustomJdbc,
}

/// 环境标记：决定连接树颜色和生产环境的危险操作确认。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Env {
    Local,
    Test,
    Prod,
}

/// 数据库驱动模式：内置纯 Rust 驱动，或经由 JDBC 桥使用官方驱动。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DriverMode {
    Native,
    Jdbc,
}

/// 加密存储的敏感字段。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SecretField {
    Password,
    PrivateKey,
    Passphrase,
}

macro_rules! str_enum {
    ($t:ty { $($v:ident => $s:literal),+ $(,)? }) => {
        impl $t {
            pub fn as_str(self) -> &'static str {
                match self { $(Self::$v => $s),+ }
            }
        }
        impl std::str::FromStr for $t {
            type Err = AppError;
            fn from_str(s: &str) -> Result<Self, AppError> {
                match s {
                    $($s => Ok(Self::$v),)+
                    other => Err(AppError::Invalid(format!(concat!(stringify!($t), " 取值无效：{}"), other))),
                }
            }
        }
    };
}

str_enum!(ConnectionKind {
    Ssh => "ssh",
    Redis => "redis",
    Mysql => "mysql",
    Postgres => "postgres",
    Sqlite => "sqlite",
    SqlServer => "sql_server",
    Kingbase => "kingbase",
    ClickHouse => "click_house",
    MongoDb => "mongo_db",
    Oracle => "oracle",
    Dameng => "dameng",
    CustomJdbc => "custom_jdbc",
});

str_enum!(Env { Local => "local", Test => "test", Prod => "prod" });
str_enum!(DriverMode { Native => "native", Jdbc => "jdbc" });
str_enum!(SecretField { Password => "password", PrivateKey => "private_key", Passphrase => "passphrase" });

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Group {
    pub id: String,
    pub parent_id: Option<String>,
    pub name: String,
    pub sort: i64,
}

/// 连接配置（不含任何明文凭据）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Connection {
    pub id: String,
    pub group_id: Option<String>,
    pub kind: ConnectionKind,
    pub name: String,
    pub host: String,
    pub port: Option<u16>,
    pub username: String,
    pub env: Env,
    pub driver_mode: DriverMode,
    /// 经由哪个 SSH 连接建立隧道（SSH 连接自身则表示跳板机）。
    pub tunnel_id: Option<String>,
    /// 各类型专有选项（认证方式、默认库、编码、TLS 等），结构由前端按类型定义。
    pub options: serde_json::Value,
    pub sort: i64,
    pub created_at: i64,
    pub updated_at: i64,
    /// 已保存的敏感字段（只告诉前端"有没有"，不回传内容）。
    pub saved_secrets: Vec<SecretField>,
    /// 是「部署服务器」时属于哪个项目（在部署页面里按项目配置，只给那个项目的部署用；不在连接树里出现）
    #[serde(default)]
    pub deploy_project: Option<String>,
}

/// 新建 / 更新连接时前端提交的数据。
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectionInput {
    pub group_id: Option<String>,
    pub kind: ConnectionKind,
    pub name: String,
    #[serde(default)]
    pub host: String,
    pub port: Option<u16>,
    #[serde(default)]
    pub username: String,
    pub env: Env,
    pub driver_mode: DriverMode,
    pub tunnel_id: Option<String>,
    #[serde(default = "empty_object")]
    pub options: serde_json::Value,
    /// 部署服务器绑定的项目名（None = 普通连接）
    #[serde(default)]
    pub deploy_project: Option<String>,
}

fn empty_object() -> serde_json::Value {
    serde_json::Value::Object(Default::default())
}

impl ConnectionInput {
    pub fn validate(&self) -> Result<(), AppError> {
        if self.name.trim().is_empty() {
            return Err(AppError::Invalid("连接名称不能为空".into()));
        }
        let needs_host = !matches!(self.kind, ConnectionKind::Sqlite | ConnectionKind::CustomJdbc);
        if needs_host && self.host.trim().is_empty() {
            return Err(AppError::Invalid("主机地址不能为空".into()));
        }
        if self.port == Some(0) {
            return Err(AppError::Invalid("端口必须在 1–65535 之间".into()));
        }
        if !self.options.is_object() {
            return Err(AppError::Invalid("options 必须是对象".into()));
        }
        if self.deploy_project.as_ref().is_some_and(|p| p.trim().is_empty()) {
            return Err(AppError::Invalid("部署服务器的项目不能为空".into()));
        }
        if self.deploy_project.is_some() && self.kind != ConnectionKind::Ssh {
            return Err(AppError::Invalid("部署服务器只能是 SSH 连接".into()));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Tree {
    pub groups: Vec<Group>,
    pub connections: Vec<Connection>,
}
