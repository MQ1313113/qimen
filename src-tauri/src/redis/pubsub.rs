//! Redis 发布 / 订阅。
//!
//! 订阅要占用一条专门的连接（进入订阅状态的连接不能再执行普通命令），所以每个订阅另开一条连接，
//! 用和主会话相同的方式去连（认证、TLS、SSH 隧道）。哨兵连当前主节点；集群连第一个主节点
//! （集群里普通的 PUBLISH 会广播到所有节点，连哪个都收得到）。
//!
//! 消息攒成一批再交给前端（每 100 毫秒一批，每批最多 [`MAX_BATCH`] 条），太快时多出来的丢弃并计数——
//! 界面只是给人看的，宁可如实告诉用户「丢了多少条」，也不能让一个高频频道把界面拖死。
//!
//! 订阅连接断开后**不自动重连**：重连期间的消息已经丢了，悄悄接上会让人以为没丢。断开时告诉前端，由用户重新订阅。

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::StreamExt;
use redis::cmd;
use serde::Serialize;
use serde_json::Value as J;
use tauri::State;
use tokio::sync::oneshot;

use super::{bytes_json, redis_err, with_conn, RedisManager};
use crate::error::{AppError, AppResult};

/// 一批最多多少条
const MAX_BATCH: usize = 500;
const FLUSH_EVERY: Duration = Duration::from_millis(100);
/// 一次最多订阅多少个频道 / 模式
const MAX_TARGETS: usize = 200;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PubSubMsg {
    pub channel: String,
    /// 按模式订阅收到的：是哪个模式匹配上的
    pub pattern: Option<String>,
    /// 文本，或 `{"$binaryHex": …}`
    pub payload: J,
    /// 收到的时间（Unix 毫秒，本机时钟）
    pub time_ms: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PubSubBatch {
    pub sub_id: String,
    pub messages: Vec<PubSubMsg>,
    /// 这一批期间因为来得太快而丢弃的条数
    pub dropped: u64,
    /// 订阅结束的原因（连接断开）；正常进行中为 `None`
    pub closed: Option<String>,
}

pub type PubSubSink = Arc<dyn Fn(PubSubBatch) + Send + Sync>;

pub(super) struct SubHandle {
    conn_id: String,
    token: u64,
    /// 丢弃它（或发送）就会让订阅任务停下
    _cancel: oneshot::Sender<()>,
}

pub(super) type Subs = Arc<Mutex<HashMap<String, SubHandle>>>;

/// 关掉某个连接名下的所有订阅（连接关闭时调用）
pub(super) fn cancel_for_conn(subs: &Subs, conn_id: &str) {
    if let Ok(mut m) = subs.lock() {
        m.retain(|_, h| h.conn_id != conn_id);
    }
}

fn clean(list: Vec<String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for s in list {
        let s = s.trim().to_string();
        if !s.is_empty() && !out.contains(&s) {
            out.push(s);
        }
    }
    out
}

fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

impl RedisManager {
    /// 开始订阅。同一个 `sub_id` 再次订阅会替换掉原来的。消息经 `sink` 一批一批送出
    pub async fn subscribe(&self, conn_id: String, sub_id: String, channels: Vec<String>, patterns: Vec<String>, sink: PubSubSink) -> AppResult<()> {
        let (channels, patterns) = (clean(channels), clean(patterns));
        if channels.is_empty() && patterns.is_empty() {
            return Err(AppError::Invalid("请填写要订阅的频道".into()));
        }
        if channels.len() + patterns.len() > MAX_TARGETS {
            return Err(AppError::Invalid(format!("一次最多订阅 {MAX_TARGETS} 个频道 / 模式")));
        }
        let session = self.get(&conn_id)?;
        let (opener, host, port) = session.conn.lock().await.pubsub_target()?;
        let (mut ps, lease) = opener.pubsub(&host, port).await?;
        for c in &channels {
            ps.subscribe(c).await.map_err(redis_err)?;
        }
        for p in &patterns {
            ps.psubscribe(p).await.map_err(redis_err)?;
        }

        let (tx, mut rx) = oneshot::channel::<()>();
        let token = self.next_token();
        {
            let mut m = self.subs.lock().map_err(|_| AppError::Internal("订阅表锁已损坏".into()))?;
            // 同名的旧订阅：换掉（旧任务随着它的发送端被丢弃而停下）
            m.insert(sub_id.clone(), SubHandle { conn_id, token, _cancel: tx });
        }
        let subs = self.subs.clone();
        tokio::spawn(async move {
            // 隧道租约和连接的发送半边都要活到订阅结束
            let _lease = lease;
            let (_sink_half, mut stream) = ps.split();
            let mut buf: Vec<PubSubMsg> = Vec::new();
            let mut dropped = 0u64;
            let mut tick = tokio::time::interval(FLUSH_EVERY);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            let closed = loop {
                tokio::select! {
                    // 被取消，或句柄已被移除
                    _ = &mut rx => break None,
                    m = stream.next() => match m {
                        Some(msg) => {
                            if buf.len() < MAX_BATCH {
                                buf.push(PubSubMsg {
                                    channel: msg.get_channel_name().to_string(),
                                    pattern: if msg.from_pattern() { msg.get_pattern::<String>().ok() } else { None },
                                    payload: bytes_json(msg.get_payload_bytes()),
                                    time_ms: now_ms(),
                                });
                            } else {
                                dropped += 1;
                            }
                        }
                        None => break Some("订阅连接已断开（期间的消息收不到了），需要的话请重新订阅".to_string()),
                    },
                    _ = tick.tick() => {
                        if !buf.is_empty() || dropped > 0 {
                            sink(PubSubBatch { sub_id: sub_id.clone(), messages: std::mem::take(&mut buf), dropped: std::mem::take(&mut dropped), closed: None });
                        }
                    }
                }
            };
            if closed.is_some() {
                // 自己断开的：从表里拿掉（只拿掉自己这一个，不碰同名的新订阅）
                if let Ok(mut m) = subs.lock()
                    && m.get(&sub_id).is_some_and(|h| h.token == token)
                {
                    m.remove(&sub_id);
                }
                sink(PubSubBatch { sub_id, messages: buf, dropped, closed });
            }
        });
        Ok(())
    }

    /// 停止订阅；本来就没有（已经断开或停过）时返回 false
    pub fn unsubscribe(&self, sub_id: &str) -> bool {
        self.subs.lock().ok().and_then(|mut m| m.remove(sub_id)).is_some()
    }

    /// 发布一条消息，返回收到它的订阅者个数（集群里只算接收命令的那个节点上的订阅者）
    pub async fn publish(&self, conn_id: String, channel: String, message: String) -> AppResult<i64> {
        if channel.trim().is_empty() {
            return Err(AppError::Invalid("请填写频道".into()));
        }
        with_conn(self, &conn_id, move |c| Box::pin(async move { cmd("PUBLISH").arg(channel.trim()).arg(&message).query_async::<i64>(c).await.map_err(redis_err) })).await
    }
}

#[tauri::command]
pub async fn redis_subscribe(
    app: tauri::AppHandle,
    mgr: State<'_, RedisManager>,
    conn_id: String,
    sub_id: String,
    channels: Option<Vec<String>>,
    patterns: Option<Vec<String>>,
) -> AppResult<()> {
    use tauri::Emitter;
    let sink: PubSubSink = Arc::new(move |batch| {
        let _ = app.emit("redis://pubsub", batch);
    });
    mgr.subscribe(conn_id, sub_id, channels.unwrap_or_default(), patterns.unwrap_or_default(), sink).await
}

#[tauri::command]
pub async fn redis_unsubscribe(mgr: State<'_, RedisManager>, sub_id: String) -> AppResult<bool> {
    Ok(mgr.unsubscribe(&sub_id))
}

#[tauri::command]
pub async fn redis_publish(mgr: State<'_, RedisManager>, conn_id: String, channel: String, message: String) -> AppResult<i64> {
    mgr.publish(conn_id, channel, message).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleans_targets() {
        assert_eq!(clean(vec![" a ".into(), "".into(), "b".into(), "a".into(), "  ".into()]), ["a", "b"]);
        assert!(clean(vec![]).is_empty());
    }
}
