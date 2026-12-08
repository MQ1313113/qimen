//! 连接过程中需要用户参与的交互：确认主机指纹、输入密码 / 私钥口令 / OTP。
//!
//! 后端发出 `ssh://prompt` 事件，前端弹框后调用 `ssh_answer` 回复；3 分钟无回复按取消处理。
//! 测试中用 [`Asker`] 的脚本实现替代界面。

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;
use zeroize::Zeroizing;

use crate::error::{AppError, AppResult};

const ANSWER_TIMEOUT: Duration = Duration::from_secs(180);

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KiPrompt {
    pub text: String,
    /// 是否回显（false 时按密码框处理）
    pub echo: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum Prompt {
    HostKey {
        host: String,
        port: u16,
        algorithm: String,
        fingerprint: String,
        /// unknown / changed / revoked
        status: &'static str,
        old_fingerprint: Option<String>,
    },
    Password {
        host: String,
        username: String,
        /// 上一次输入的密码被拒绝
        retry: bool,
    },
    Passphrase {
        key_path: String,
        retry: bool,
    },
    KeyboardInteractive {
        host: String,
        username: String,
        name: String,
        instructions: String,
        prompts: Vec<KiPrompt>,
    },
    /// 部署：登录的账号不是 root，它的 sudo 要输密码（回答 Text = 密码；remember = 这次运行期间记住，不落盘）
    Sudo {
        host: String,
        username: String,
        /// 上一次输入的密码不对
        retry: bool,
    },
    /// 远端执行了 sz：询问保存目录（回答 Text = 目录路径）
    ZmodemReceive {
        file_name: String,
        size: u64,
        default_dir: String,
    },
    /// 远端执行了 rz：询问要发送的文件（回答 Texts = 本地路径列表）
    ZmodemSend,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum Answer {
    /// 接受主机指纹；save 表示写入 Qimen 的 known_hosts
    Accept {
        save: bool,
    },
    Text {
        value: Zeroizing<String>,
        remember: bool,
    },
    Texts {
        values: Vec<Zeroizing<String>>,
    },
    Cancel,
}

impl std::fmt::Debug for Answer {
    // 不打印用户输入的内容
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Answer::Accept { save } => write!(f, "Accept {{ save: {save} }}"),
            Answer::Text { remember, .. } => write!(f, "Text {{ remember: {remember}, .. }}"),
            Answer::Texts { values } => write!(f, "Texts({} 项)", values.len()),
            Answer::Cancel => write!(f, "Cancel"),
        }
    }
}

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// 向用户提问。`session` 是发起连接的标签/会话 ID，前端据此把弹框放到对应标签上。
pub trait Asker: Send + Sync {
    fn ask(&self, session: &str, prompt: Prompt) -> BoxFuture<'_, AppResult<Answer>>;
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct PromptEvent {
    id: String,
    session_id: String,
    prompt: Prompt,
}

/// 生产实现：经 Tauri 事件转给前端
pub struct UiAsker {
    app: tauri::AppHandle,
    pending: Arc<Mutex<HashMap<String, oneshot::Sender<Answer>>>>,
}

impl UiAsker {
    pub fn new(app: tauri::AppHandle) -> Self {
        Self { app, pending: Default::default() }
    }

    /// 前端回复；找不到对应请求（已超时）时返回 false
    pub fn answer(&self, id: &str, answer: Answer) -> bool {
        let tx = self.pending.lock().ok().and_then(|mut p| p.remove(id));
        tx.map(|tx| tx.send(answer).is_ok()).unwrap_or(false)
    }
}

impl Asker for UiAsker {
    fn ask(&self, session: &str, prompt: Prompt) -> BoxFuture<'_, AppResult<Answer>> {
        use tauri::Emitter;
        let id = uuid::Uuid::new_v4().to_string();
        let (tx, rx) = oneshot::channel();
        if let Ok(mut p) = self.pending.lock() {
            p.insert(id.clone(), tx);
        }
        let event = PromptEvent { id: id.clone(), session_id: session.to_string(), prompt };
        let emitted = self.app.emit("ssh://prompt", event);
        // 会话被中止时这个 future 会被直接丢弃，用守卫保证登记项总能被清理
        let guard = PendingGuard { pending: self.pending.clone(), id };
        Box::pin(async move {
            let _guard = guard;
            emitted.map_err(|e| AppError::Internal(format!("无法显示提示框：{e}")))?;
            let result = tokio::time::timeout(ANSWER_TIMEOUT, rx).await;
            match result {
                Ok(Ok(Answer::Cancel)) | Ok(Err(_)) => Err(AppError::Cancelled),
                Ok(Ok(a)) => Ok(a),
                Err(_) => Err(AppError::Timeout("等待输入超过 3 分钟".into())),
            }
        })
    }
}

struct PendingGuard {
    pending: Arc<Mutex<HashMap<String, oneshot::Sender<Answer>>>>,
    id: String,
}

impl Drop for PendingGuard {
    fn drop(&mut self) {
        if let Ok(mut p) = self.pending.lock() {
            p.remove(&self.id);
        }
    }
}

#[cfg(test)]
pub mod testing {
    use super::*;

    /// 按顺序返回预设答案，并记录收到的提示
    pub struct ScriptedAsker {
        pub answers: Mutex<std::collections::VecDeque<Answer>>,
        pub asked: Mutex<Vec<Prompt>>,
    }

    impl ScriptedAsker {
        pub fn new(answers: Vec<Answer>) -> Self {
            Self { answers: Mutex::new(answers.into()), asked: Default::default() }
        }
    }

    impl Asker for ScriptedAsker {
        fn ask(&self, _session: &str, prompt: Prompt) -> BoxFuture<'_, AppResult<Answer>> {
            self.asked.lock().unwrap().push(prompt);
            let a = self.answers.lock().unwrap().pop_front();
            Box::pin(async move { a.ok_or(AppError::Cancelled) })
        }
    }
}
