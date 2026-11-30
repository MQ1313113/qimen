//! 日志：按天滚动写入应用日志目录（保留 14 天），开发模式同时输出到终端。
//! 约定：任何日志都不得包含密码、私钥；连接串必须先经 [`redact_url`] 处理。

use std::path::Path;
use std::sync::OnceLock;

use tracing_appender::non_blocking::WorkerGuard;
use tracing_appender::rolling::{Builder, Rotation};
use tracing_subscriber::EnvFilter;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

static GUARD: OnceLock<WorkerGuard> = OnceLock::new();

pub fn init(log_dir: &Path) {
    let filter = EnvFilter::try_from_env("QIMEN_LOG").unwrap_or_else(|_| EnvFilter::new("info"));
    let _ = std::fs::create_dir_all(log_dir);

    let file_layer = Builder::new()
        .rotation(Rotation::DAILY)
        .filename_prefix("qimen")
        .filename_suffix("log")
        .max_log_files(14)
        .build(log_dir)
        .ok()
        .map(|appender| {
            let (writer, guard) = tracing_appender::non_blocking(appender);
            let _ = GUARD.set(guard);
            tracing_subscriber::fmt::layer().with_writer(writer).with_ansi(false)
        });

    let stderr_layer = cfg!(debug_assertions).then(|| tracing_subscriber::fmt::layer().with_writer(std::io::stderr));

    let _ = tracing_subscriber::registry().with(filter).with(file_layer).with(stderr_layer).try_init();

    // panic 只记录日志并结束出错的那个任务/线程，不影响其他连接
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        tracing::error!(target: "panic", "{info}");
        default_hook(info);
    }));
}

/// 隐藏连接串中的密码：`mysql://root:pwd@host/db` → `mysql://root:***@host/db`
#[allow(dead_code)] // M1 起各连接模块使用
pub fn redact_url(url: &str) -> String {
    let Some(scheme_end) = url.find("://").map(|i| i + 3) else { return url.to_string() };
    let rest = &url[scheme_end..];
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    let Some(at) = authority.rfind('@') else { return url.to_string() };
    let userinfo = &authority[..at];
    let Some(colon) = userinfo.find(':') else { return url.to_string() };
    format!("{}{}:***{}", &url[..scheme_end], &userinfo[..colon], &rest[at..])
}

#[cfg(test)]
mod tests {
    use super::redact_url;

    #[test]
    fn redacts_password() {
        assert_eq!(redact_url("mysql://root:p@ss@10.0.0.1:3306/db"), "mysql://root:***@10.0.0.1:3306/db");
        assert_eq!(redact_url("redis://:secret@host:6379/0"), "redis://:***@host:6379/0");
        assert_eq!(redact_url("postgres://user@host/db"), "postgres://user@host/db");
        assert_eq!(redact_url("host:22"), "host:22");
    }
}
