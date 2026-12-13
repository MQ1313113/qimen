//! Redis 监控：INFO 概览和慢日志。
//!
//! 都是「按节点」取的：单机一个节点；哨兵是当前主节点；集群是每个主节点各取一份（某个节点取不到时只影响它自己那一行）。

use redis::{cmd, Value};
use serde::Serialize;
use tauri::State;

use super::{with_conn, RedisManager};
use crate::error::{AppError, AppResult};

#[derive(Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct InfoSection {
    /// Server / Clients / Memory / Stats / Replication / Keyspace …
    pub name: String,
    /// (指标名, 值)，保持服务器返回的顺序
    pub items: Vec<(String, String)>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NodeInfo {
    pub node: String,
    /// 这个节点没取到时的原因（其余节点照常返回）
    pub error: Option<String>,
    pub sections: Vec<InfoSection>,
}

/// 一个库里有多少个键
#[derive(Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct DbKeys {
    pub db: i64,
    pub keys: u64,
}

#[derive(Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SlowEntry {
    pub node: String,
    pub id: i64,
    /// 发生时间（Unix 秒）
    pub time: i64,
    /// 执行耗时（微秒）；不含排队和网络时间
    pub micros: i64,
    pub command: String,
    /// 客户端地址（Redis 4.0+）
    pub client: Option<String>,
    pub client_name: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SlowLog {
    /// 新的在前
    pub entries: Vec<SlowEntry>,
    /// 服务器上现存的慢日志条数（各节点之和）
    pub total: Option<i64>,
    /// 超过多少微秒才记录；负数 = 慢日志已关闭；`None` = 读不到（云服务常常禁用 CONFIG）
    pub threshold_micros: Option<i64>,
    /// 没取到的节点和原因
    pub errors: Vec<String>,
}

fn text(v: &Value) -> String {
    match v {
        Value::BulkString(b) => String::from_utf8_lossy(b).into_owned(),
        Value::SimpleString(s) => s.clone(),
        Value::VerbatimString { text, .. } => text.clone(),
        Value::Int(n) => n.to_string(),
        _ => String::new(),
    }
}

/// `INFO keyspace` 的文本 →（库号, 键数）。一行形如 `db0:keys=7,expires=1,avg_ttl=0`，别的行不管
pub fn parse_keyspace(raw: &str) -> Vec<(i64, u64)> {
    raw.lines()
        .filter_map(|line| {
            let (name, rest) = line.trim().split_once(':')?;
            let db = name.strip_prefix("db")?.parse::<i64>().ok()?;
            let keys = rest.split(',').find_map(|kv| kv.trim().strip_prefix("keys="))?.parse::<u64>().ok()?;
            Some((db, keys))
        })
        .collect()
}

/// `INFO` 的文本 → 分节的键值对
pub fn parse_info(raw: &str) -> Vec<InfoSection> {
    let mut out: Vec<InfoSection> = Vec::new();
    for line in raw.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(name) = line.strip_prefix('#') {
            out.push(InfoSection { name: name.trim().to_string(), items: Vec::new() });
        } else if let Some((k, v)) = line.split_once(':') {
            if out.is_empty() {
                out.push(InfoSection { name: String::new(), items: Vec::new() });
            }
            out.last_mut().expect("上面保证了非空").items.push((k.to_string(), v.to_string()));
        }
    }
    out.retain(|s| !s.items.is_empty());
    out
}

/// 命令参数按「能原样粘回命令行」的方式显示：有空白、引号或为空时加双引号
fn quote_arg(a: &str) -> String {
    if !a.is_empty() && !a.chars().any(|c| c.is_whitespace() || c == '"' || c == '\'' || c == '\\' || c.is_control()) {
        return a.to_string();
    }
    let mut s = String::with_capacity(a.len() + 2);
    s.push('"');
    for c in a.chars() {
        match c {
            '"' => s.push_str("\\\""),
            '\\' => s.push_str("\\\\"),
            '\n' => s.push_str("\\n"),
            '\r' => s.push_str("\\r"),
            '\t' => s.push_str("\\t"),
            c => s.push(c),
        }
    }
    s.push('"');
    s
}

/// 一条 `SLOWLOG GET` 的记录：[编号, 时间, 耗时, [参数…], 客户端地址?, 客户端名?]
fn parse_slow(node: &str, v: &Value) -> Option<SlowEntry> {
    let Value::Array(f) = v else { return None };
    let int = |i: usize| match f.get(i) {
        Some(Value::Int(n)) => Some(*n),
        _ => None,
    };
    let args: Vec<String> = match f.get(3) {
        Some(Value::Array(a)) => a.iter().map(|x| quote_arg(&text(x))).collect(),
        _ => Vec::new(),
    };
    let opt = |i: usize| f.get(i).map(text).filter(|s| !s.is_empty());
    Some(SlowEntry { node: node.to_string(), id: int(0)?, time: int(1)?, micros: int(2)?, command: args.join(" "), client: opt(4), client_name: opt(5) })
}

/// `CONFIG GET x` 的回复里取值：RESP2 是 [名, 值]，RESP3 是映射
fn config_value(v: &Value) -> Option<String> {
    match v {
        Value::Array(items) if items.len() >= 2 => Some(text(&items[1])),
        Value::Map(pairs) => pairs.first().map(|(_, v)| text(v)),
        _ => None,
    }
}

impl RedisManager {
    /// 每个数据节点的 `INFO`
    pub async fn info(&self, conn_id: String) -> AppResult<Vec<NodeInfo>> {
        with_conn(self, &conn_id, |c| {
            Box::pin(async move {
                let q = cmd("INFO");
                let nodes = c.on_each_node(&q).await;
                Ok(nodes
                    .into_iter()
                    .map(|(node, r)| match r {
                        Ok(v) => NodeInfo { node, error: None, sections: parse_info(&text(&v)) },
                        Err(e) => NodeInfo { node, error: Some(e.to_string()), sections: Vec::new() },
                    })
                    .collect())
            })
        })
        .await
    }

    /// 每个库里各有多少个键（`INFO keyspace`；空库不在里面；集群把各主节点的加起来）。界面上的库下拉框和键数用。
    /// 有一个节点问不出来就整个报错，不给一个少算了的数
    pub async fn keyspace(&self, conn_id: String) -> AppResult<Vec<DbKeys>> {
        with_conn(self, &conn_id, |c| {
            Box::pin(async move {
                let mut q = cmd("INFO");
                q.arg("keyspace");
                let mut sum = std::collections::BTreeMap::<i64, u64>::new();
                for (_, r) in c.on_each_node(&q).await {
                    for (db, keys) in parse_keyspace(&text(&r?)) {
                        *sum.entry(db).or_default() += keys;
                    }
                }
                Ok(sum.into_iter().map(|(db, keys)| DbKeys { db, keys }).collect())
            })
        })
        .await
    }

    /// 各节点最近的慢日志（每个节点最多 `count` 条），合并后新的在前
    pub async fn slowlog(&self, conn_id: String, count: u32) -> AppResult<SlowLog> {
        let count = count.clamp(1, 1000);
        with_conn(self, &conn_id, move |c| {
            Box::pin(async move {
                let mut get = cmd("SLOWLOG");
                get.arg("GET").arg(count);
                let mut entries = Vec::new();
                let mut errors = Vec::new();
                for (node, r) in c.on_each_node(&get).await {
                    match r {
                        Ok(Value::Array(items)) => entries.extend(items.iter().filter_map(|v| parse_slow(&node, v))),
                        Ok(_) => errors.push(format!("{node}：SLOWLOG 返回了意外的结果")),
                        Err(e) => errors.push(format!("{node}：{e}")),
                    }
                }
                entries.sort_by(|a, b| b.time.cmp(&a.time).then(b.id.cmp(&a.id)));

                let mut len = cmd("SLOWLOG");
                len.arg("LEN");
                let lens: Vec<i64> = c.on_each_node(&len).await.into_iter().filter_map(|(_, r)| match r {
                    Ok(Value::Int(n)) => Some(n),
                    _ => None,
                })
                .collect();
                let total = if lens.is_empty() { None } else { Some(lens.iter().sum()) };

                let mut cfg = cmd("CONFIG");
                cfg.arg("GET").arg("slowlog-log-slower-than");
                let threshold_micros = c.on_each_node(&cfg).await.into_iter().find_map(|(_, r)| r.ok().and_then(|v| config_value(&v)).and_then(|s| s.trim().parse::<i64>().ok()));

                Ok(SlowLog { entries, total, threshold_micros, errors })
            })
        })
        .await
    }

    /// 清空所有节点的慢日志。生产连接需 `confirmed`。
    pub async fn slowlog_reset(&self, conn_id: String, confirmed: bool) -> AppResult<()> {
        if !confirmed && self.is_protected(&conn_id)? {
            return Err(AppError::NeedsConfirm("生产环境清空慢日志需要确认".into()));
        }
        with_conn(self, &conn_id, |c| {
            Box::pin(async move {
                let mut reset = cmd("SLOWLOG");
                reset.arg("RESET");
                let failed: Vec<String> = c.on_each_node(&reset).await.into_iter().filter_map(|(node, r)| r.err().map(|e| format!("{node}：{e}"))).collect();
                if failed.is_empty() { Ok(()) } else { Err(AppError::Redis(format!("有节点没有清空成功：{}", failed.join("；")))) }
            })
        })
        .await
    }
}

#[tauri::command]
pub async fn redis_info(mgr: State<'_, RedisManager>, conn_id: String) -> AppResult<Vec<NodeInfo>> {
    mgr.info(conn_id).await
}

#[tauri::command]
pub async fn redis_keyspace(mgr: State<'_, RedisManager>, conn_id: String) -> AppResult<Vec<DbKeys>> {
    mgr.keyspace(conn_id).await
}

#[tauri::command]
pub async fn redis_slowlog(mgr: State<'_, RedisManager>, conn_id: String, count: Option<u32>) -> AppResult<SlowLog> {
    mgr.slowlog(conn_id, count.unwrap_or(128)).await
}

#[tauri::command]
pub async fn redis_slowlog_reset(mgr: State<'_, RedisManager>, conn_id: String, confirmed: Option<bool>) -> AppResult<()> {
    mgr.slowlog_reset(conn_id, confirmed.unwrap_or(false)).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_info_sections() {
        let raw = "# Server\r\nredis_version:7.2.4\r\nos:Linux 5.10 x86_64\r\n\r\n# Clients\r\nconnected_clients:3\r\n# Empty\r\n\r\n# Keyspace\r\ndb0:keys=12,expires=1,avg_ttl=0\r\ndb3:keys=1,expires=0,avg_ttl=0\r\n";
        let s = parse_info(raw);
        assert_eq!(s.iter().map(|x| x.name.as_str()).collect::<Vec<_>>(), ["Server", "Clients", "Keyspace"], "空的小节不要");
        assert_eq!(s[0].items, [("redis_version".to_string(), "7.2.4".to_string()), ("os".to_string(), "Linux 5.10 x86_64".to_string())]);
        // 值里的冒号保留（只按第一个冒号拆）
        assert_eq!(parse_info("# X\nexecutable:/usr/bin/redis:server\n")[0].items[0].1, "/usr/bin/redis:server");
        assert_eq!(s[2].items[1], ("db3".to_string(), "keys=1,expires=0,avg_ttl=0".to_string()));
        // 没有小节标题的也收下
        assert_eq!(parse_info("a:1\n")[0], InfoSection { name: String::new(), items: vec![("a".into(), "1".into())] });
        assert!(parse_info("").is_empty());
    }

    #[test]
    fn parses_the_keyspace_section() {
        let raw = "# Keyspace\r\ndb0:keys=12,expires=1,avg_ttl=0\r\ndb3:keys=1,expires=0,avg_ttl=0,subexpiry=0\r\n";
        assert_eq!(parse_keyspace(raw), [(0, 12), (3, 1)]);
        // 整份 INFO 里也只认 dbN 那几行；一个库都没有键时是空的
        assert_eq!(parse_keyspace("# Server\r\nredis_version:7.2.4\r\ndbfilename:keys=9\r\n# Keyspace\r\ndb15:expires=0,keys=4\r\n"), [(15, 4)]);
        assert!(parse_keyspace("# Keyspace\r\n").is_empty());
        assert!(parse_keyspace("db0:expires=1\ndbx:keys=1\ndb1:keys=many\n").is_empty());
    }

    #[test]
    fn parses_slowlog_entries() {
        let b = |s: &str| Value::BulkString(s.as_bytes().to_vec());
        let new = Value::Array(vec![Value::Int(14), Value::Int(1_700_000_000), Value::Int(15_230), Value::Array(vec![b("SET"), b("k"), b("a b"), b(""), b("it's \"x\"\n")]), b("10.0.0.5:51234"), b("worker-1")]);
        assert_eq!(
            parse_slow("n1", &new).unwrap(),
            SlowEntry { node: "n1".into(), id: 14, time: 1_700_000_000, micros: 15_230, command: "SET k \"a b\" \"\" \"it's \\\"x\\\"\\n\"".into(), client: Some("10.0.0.5:51234".into()), client_name: Some("worker-1".into()) }
        );
        // 老版本（4.0 之前）没有客户端信息；客户端名为空时当作没有
        let old = Value::Array(vec![Value::Int(1), Value::Int(2), Value::Int(3), Value::Array(vec![b("PING")])]);
        assert_eq!(parse_slow("n", &old).unwrap().client, None);
        let unnamed = Value::Array(vec![Value::Int(1), Value::Int(2), Value::Int(3), Value::Array(vec![b("PING")]), b("1.1.1.1:1"), b("")]);
        assert_eq!((parse_slow("n", &unnamed).unwrap().client.as_deref(), parse_slow("n", &unnamed).unwrap().client_name), (Some("1.1.1.1:1"), None));
        // 格式不对的丢掉
        assert!(parse_slow("n", &Value::Int(1)).is_none());
        assert!(parse_slow("n", &Value::Array(vec![b("x")])).is_none());
    }

    #[test]
    fn reads_config_get_reply() {
        let b = |s: &str| Value::BulkString(s.as_bytes().to_vec());
        assert_eq!(config_value(&Value::Array(vec![b("slowlog-log-slower-than"), b("10000")])).as_deref(), Some("10000"));
        assert_eq!(config_value(&Value::Map(vec![(b("slowlog-log-slower-than"), b("-1"))])).as_deref(), Some("-1"));
        assert_eq!(config_value(&Value::Array(vec![])), None);
    }
}
