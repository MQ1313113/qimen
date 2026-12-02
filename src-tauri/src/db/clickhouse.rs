//! ClickHouse 驱动：HTTP 接口（8123），`reqwest` + rustls。
//!
//! 用 `FORMAT JSONCompactEachRowWithNamesAndTypes` 流式读取：第一行列名、第二行类型、之后每行一个 JSON 数组。
//! 超过 limit 行就停止读取并丢弃连接，服务端会随之中止查询。
//! 取消：带 `query_id`，`KILL QUERY WHERE query_id = ...`。

use std::sync::Mutex;
use std::time::Instant;

use futures_util::StreamExt;
use reqwest::header::{HeaderMap, HeaderValue};
use serde_json::Value as J;

use super::{BacktickDialect, Column, ColumnInfo, DbSpec, Dialect, IndexInfo, ResultSet, SchemaInfo, TableInfo};
use crate::error::{AppError, AppResult, io_to_app};

static DIALECT: BacktickDialect = BacktickDialect { numeric_prefixes: &["uint", "int", "float", "decimal", "bool"] };

const SYSTEM_SCHEMAS: &[&str] = &["system", "information_schema", "INFORMATION_SCHEMA"];

pub struct ChDriver {
    client: reqwest::Client,
    base: String,
    headers: HeaderMap,
    database: Option<String>,
    /// 正在执行的 query_id（取消用）
    running: Mutex<Option<String>>,
}

fn clean_message(body: &str) -> String {
    // "Code: 60. DB::Exception: Table default.x does not exist. (UNKNOWN_TABLE) (version 24.8.4.13 (official build))"
    let s = body.trim();
    let s = match s.find(" (version ") {
        Some(i) => &s[..i],
        None => s,
    };
    s.replace("DB::Exception: ", "").trim().to_string()
}

fn map_http_error(status: u16, code: Option<u16>, body: &str) -> AppError {
    let msg = clean_message(body);
    match code {
        Some(516) | Some(192) | Some(193) => AppError::AuthFailed(format!("ClickHouse 认证失败：{msg}")),
        Some(394) => AppError::Cancelled,
        Some(81) => AppError::Sql(format!("数据库不存在：{msg}")),
        _ if status == 401 || status == 403 => AppError::AuthFailed(format!("ClickHouse 认证失败：{msg}")),
        _ => AppError::Sql(if msg.is_empty() { format!("HTTP {status}") } else { msg }),
    }
}

fn map_reqwest(e: reqwest::Error) -> AppError {
    if e.is_timeout() {
        return AppError::Timeout("ClickHouse 请求超时".into());
    }
    if e.is_connect() {
        // 尽量给出和其他驱动一致的中文说明
        let m = e.to_string();
        if m.contains("refused") {
            return io_to_app(&std::io::Error::new(std::io::ErrorKind::ConnectionRefused, m));
        }
        if m.contains("dns") || m.contains("resolve") {
            return AppError::Ssh("域名解析失败".into());
        }
        return AppError::Ssh(format!("无法连接 ClickHouse：{m}"));
    }
    AppError::Ssh(format!("ClickHouse 网络错误：{e}"))
}

impl ChDriver {
    pub async fn connect(spec: &DbSpec, host: &str, port: u16) -> AppResult<Self> {
        let https = matches!(spec.tls.as_str(), "require" | "verify") || port == 8443;
        let mut b = reqwest::Client::builder()
            .connect_timeout(std::time::Duration::from_secs(15))
            .tcp_keepalive(std::time::Duration::from_secs(30))
            .pool_max_idle_per_host(4)
            .gzip(true);
        if spec.tls == "require" {
            b = b.danger_accept_invalid_certs(true);
        }
        let client = b.build().map_err(map_reqwest)?;
        let base = format!("{}://{host}:{port}/", if https { "https" } else { "http" });
        let mut headers = HeaderMap::new();
        let user = if spec.username.trim().is_empty() { "default" } else { spec.username.trim() };
        headers.insert("X-ClickHouse-User", HeaderValue::from_str(user).map_err(|_| AppError::Invalid("用户名含非法字符".into()))?);
        if let Some(p) = spec.password.as_deref() {
            headers.insert("X-ClickHouse-Key", HeaderValue::from_str(p).map_err(|_| AppError::Invalid("密码含非法字符".into()))?);
        }
        let me = Self { client, base, headers, database: spec.database.clone(), running: Mutex::new(None) };
        // 握手：验证地址、认证
        me.scalar("SELECT 1", None).await?;
        Ok(me)
    }

    pub fn dialect(&self) -> &dyn Dialect {
        &DIALECT
    }

    fn url(&self, database: Option<&str>, query_id: Option<&str>, params: &[(&str, &str)]) -> String {
        let mut u = reqwest::Url::parse(&self.base).expect("base url");
        {
            let mut q = u.query_pairs_mut();
            q.append_pair("default_format", "JSONCompactEachRowWithNamesAndTypes");
            // 64 位整数按字符串返回，避免 JS 精度丢失
            q.append_pair("output_format_json_quote_64bit_integers", "1");
            q.append_pair("output_format_json_quote_denormals", "1");
            if let Some(d) = database.or(self.database.as_deref()).filter(|d| !d.is_empty()) {
                q.append_pair("database", d);
            }
            if let Some(id) = query_id {
                q.append_pair("query_id", id);
            }
            for (k, v) in params {
                q.append_pair(&format!("param_{k}"), v);
            }
        }
        u.to_string()
    }

    /// 执行并把全部结果读完（元数据 / 小查询用）
    async fn fetch(&self, sql: &str, database: Option<&str>, params: &[(&str, &str)]) -> AppResult<ResultSet> {
        self.run(sql, database, params, usize::MAX).await
    }

    async fn scalar(&self, sql: &str, database: Option<&str>) -> AppResult<Option<J>> {
        let r = self.fetch(sql, database, &[]).await?;
        Ok(r.rows.into_iter().next().and_then(|row| row.into_iter().next()))
    }

    /// 核心执行：流式读取，最多 `limit` 行
    async fn run(&self, sql: &str, database: Option<&str>, params: &[(&str, &str)], limit: usize) -> AppResult<ResultSet> {
        let query_id = uuid::Uuid::new_v4().to_string();
        if let Ok(mut r) = self.running.lock() {
            *r = Some(query_id.clone());
        }
        let started = Instant::now();
        let resp = self
            .client
            .post(self.url(database, Some(&query_id), params))
            .headers(self.headers.clone())
            .body(sql.to_string())
            .send()
            .await
            .map_err(map_reqwest)?;
        let status = resp.status().as_u16();
        let ch_code: Option<u16> = resp.headers().get("X-ClickHouse-Exception-Code").and_then(|v| v.to_str().ok()).and_then(|s| s.parse().ok());
        let summary: Option<J> = resp.headers().get("X-ClickHouse-Summary").and_then(|v| v.to_str().ok()).and_then(|s| serde_json::from_str(s).ok());
        if status >= 400 || ch_code.is_some() {
            let body = resp.text().await.unwrap_or_default();
            self.clear_running(&query_id);
            return Err(map_http_error(status, ch_code, &body));
        }

        let mut stream = resp.bytes_stream();
        let mut buf: Vec<u8> = Vec::new();
        let mut names: Option<Vec<String>> = None;
        let mut types: Option<Vec<String>> = None;
        let mut rows: Vec<Vec<J>> = Vec::new();
        let mut truncated = false;
        let mut error: Option<AppError> = None;
        'outer: while let Some(chunk) = stream.next().await {
            let chunk = match chunk {
                Ok(c) => c,
                Err(e) => {
                    error = Some(map_reqwest(e));
                    break;
                }
            };
            buf.extend_from_slice(&chunk);
            while let Some(pos) = buf.iter().position(|&b| b == b'\n') {
                let line: Vec<u8> = buf.drain(..=pos).collect();
                let line = &line[..line.len() - 1];
                if line.is_empty() {
                    continue;
                }
                let parsed: Result<J, _> = serde_json::from_slice(line);
                let v = match parsed {
                    Ok(v) => v,
                    Err(_) => {
                        // 中途异常：服务端会在正文里追加一行 "Code: NNN. DB::Exception: ..."
                        let text = String::from_utf8_lossy(line).into_owned();
                        error = Some(if text.contains("Code: 394") { AppError::Cancelled } else { AppError::Sql(clean_message(&text)) });
                        break 'outer;
                    }
                };
                let arr = match v {
                    J::Array(a) => a,
                    _ => continue,
                };
                if names.is_none() {
                    names = Some(arr.into_iter().map(|x| x.as_str().unwrap_or_default().to_string()).collect());
                } else if types.is_none() {
                    types = Some(arr.into_iter().map(|x| x.as_str().unwrap_or_default().to_string()).collect());
                } else {
                    if rows.len() >= limit {
                        truncated = true;
                        break 'outer;
                    }
                    rows.push(arr);
                }
            }
        }
        drop(stream);
        self.clear_running(&query_id);
        if let Some(e) = error {
            return Err(e);
        }
        let columns: Vec<Column> = match (&names, &types) {
            (Some(n), Some(t)) => n
                .iter()
                .zip(t.iter())
                .map(|(name, ty)| Column { name: name.clone(), type_name: ty.clone(), numeric: DIALECT.is_numeric_type(ty) })
                .collect(),
            _ => Vec::new(),
        };
        let affected = if columns.is_empty() {
            summary
                .as_ref()
                .and_then(|s| s.get("written_rows"))
                .and_then(|w| w.as_str().and_then(|x| x.parse::<u64>().ok()).or_else(|| w.as_u64()))
                .or(Some(0))
        } else {
            None
        };
        Ok(ResultSet {
            statement: sql.to_string(),
            columns,
            rows,
            truncated,
            affected,
            elapsed_ms: started.elapsed().as_millis() as u64,
            error: None,
        })
    }

    fn clear_running(&self, id: &str) {
        if let Ok(mut r) = self.running.lock()
            && r.as_deref() == Some(id)
        {
            *r = None;
        }
    }

    pub async fn ping(&self) -> AppResult<(String, String, Option<String>)> {
        let v = self.scalar("SELECT version()", None).await?.and_then(|x| x.as_str().map(str::to_string)).unwrap_or_default();
        let db = self.scalar("SELECT currentDatabase()", None).await?.and_then(|x| x.as_str().map(str::to_string));
        Ok(("ClickHouse".into(), v, db))
    }

    pub async fn schemas(&self) -> AppResult<Vec<SchemaInfo>> {
        let r = self.fetch("SELECT name FROM system.databases ORDER BY name", None, &[]).await?;
        Ok(r.rows
            .into_iter()
            .filter_map(|row| row.into_iter().next().and_then(|v| v.as_str().map(str::to_string)))
            .map(|name| SchemaInfo { is_system: SYSTEM_SCHEMAS.contains(&name.as_str()), name })
            .collect())
    }

    pub async fn tables(&self, schema: &str) -> AppResult<Vec<TableInfo>> {
        let r = self
            .fetch(
                "SELECT name, engine, total_rows, total_bytes, comment FROM system.tables WHERE database = {db:String} ORDER BY name",
                None,
                &[("db", schema)],
            )
            .await?;
        Ok(r.rows
            .into_iter()
            .map(|row| {
                let s = |i: usize| row.get(i).and_then(|v| v.as_str()).map(str::to_string);
                let n = |i: usize| row.get(i).and_then(|v| v.as_u64().or_else(|| v.as_str().and_then(|x| x.parse().ok())));
                let engine = s(1).unwrap_or_default();
                TableInfo {
                    name: s(0).unwrap_or_default(),
                    kind: if engine.contains("View") { "view".into() } else { "table".into() },
                    rows: n(2),
                    size_bytes: n(3),
                    engine: Some(engine).filter(|e| !e.is_empty()),
                    comment: s(4).filter(|c| !c.is_empty()),
                }
            })
            .collect())
    }

    pub async fn columns(&self, schema: &str, table: &str) -> AppResult<Vec<ColumnInfo>> {
        let r = self
            .fetch(
                "SELECT name, type, default_kind, default_expression, comment, is_in_primary_key, is_in_sorting_key \
                 FROM system.columns WHERE database = {db:String} AND table = {t:String} ORDER BY position",
                None,
                &[("db", schema), ("t", table)],
            )
            .await?;
        Ok(r.rows
            .into_iter()
            .map(|row| {
                let s = |i: usize| row.get(i).and_then(|v| v.as_str()).map(str::to_string);
                let b = |i: usize| row.get(i).map(|v| v.as_u64() == Some(1) || v.as_bool() == Some(true) || v.as_str() == Some("1")).unwrap_or(false);
                let ty = s(1).unwrap_or_default();
                let default_kind = s(2).unwrap_or_default();
                let default_expr = s(3).unwrap_or_default();
                ColumnInfo {
                    name: s(0).unwrap_or_default(),
                    nullable: ty.starts_with("Nullable("),
                    type_name: ty,
                    default: if default_expr.is_empty() { None } else { Some(format!("{default_kind} {default_expr}").trim().to_string()) },
                    key: if b(5) { Some("PK".into()) } else if b(6) { Some("SORT".into()) } else { None },
                    extra: None,
                    comment: s(4).filter(|c| !c.is_empty()),
                }
            })
            .collect())
    }

    pub async fn indexes(&self, schema: &str, table: &str) -> AppResult<Vec<IndexInfo>> {
        let mut out = Vec::new();
        // 主键 / 排序键
        let r = self
            .fetch(
                "SELECT primary_key, sorting_key, partition_key FROM system.tables WHERE database = {db:String} AND name = {t:String}",
                None,
                &[("db", schema), ("t", table)],
            )
            .await?;
        if let Some(row) = r.rows.first() {
            let s = |i: usize| row.get(i).and_then(|v| v.as_str()).unwrap_or("").to_string();
            let split = |x: String| x.split(',').map(|c| c.trim().to_string()).filter(|c| !c.is_empty()).collect::<Vec<_>>();
            let pk = split(s(0));
            if !pk.is_empty() {
                out.push(IndexInfo { name: "PRIMARY KEY".into(), columns: pk, unique: false, kind: "primary".into() });
            }
            let sk = split(s(1));
            if !sk.is_empty() {
                out.push(IndexInfo { name: "ORDER BY".into(), columns: sk, unique: false, kind: "sorting".into() });
            }
            let pk2 = split(s(2));
            if !pk2.is_empty() {
                out.push(IndexInfo { name: "PARTITION BY".into(), columns: pk2, unique: false, kind: "partition".into() });
            }
        }
        // 跳数索引（老版本没有这张表，忽略错误）
        if let Ok(r) = self
            .fetch(
                "SELECT name, type, expr FROM system.data_skipping_indices WHERE database = {db:String} AND table = {t:String}",
                None,
                &[("db", schema), ("t", table)],
            )
            .await
        {
            for row in r.rows {
                let s = |i: usize| row.get(i).and_then(|v| v.as_str()).unwrap_or("").to_string();
                out.push(IndexInfo { name: s(0), columns: vec![s(2)], unique: false, kind: format!("skip:{}", s(1)) });
            }
        }
        Ok(out)
    }

    pub async fn ddl(&self, schema: &str, table: &str) -> AppResult<String> {
        let r = self.fetch(&format!("SHOW CREATE TABLE {}", DIALECT.qualified(schema, table)), None, &[]).await?;
        Ok(r.rows.first().and_then(|row| row.first()).and_then(|v| v.as_str()).unwrap_or_default().to_string())
    }

    pub async fn execute(&self, sql: &str, schema: Option<&str>, limit: usize) -> AppResult<ResultSet> {
        self.run(sql, schema, &[], limit).await
    }

    pub async fn cancel(&self) -> AppResult<bool> {
        let id = self.running.lock().ok().and_then(|r| r.clone());
        let Some(id) = id else { return Ok(false) };
        // KILL 用独立请求，不带 query_id
        let resp = self
            .client
            .post(self.url(None, None, &[("qid", &id)]))
            .headers(self.headers.clone())
            .body("KILL QUERY WHERE query_id = {qid:String} ASYNC")
            .send()
            .await
            .map_err(map_reqwest)?;
        Ok(resp.status().is_success())
    }

    pub async fn close(self) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleans_exception_messages() {
        assert_eq!(
            clean_message("Code: 60. DB::Exception: Table default.x does not exist. (UNKNOWN_TABLE) (version 24.8.4.13 (official build))\n"),
            "Code: 60. Table default.x does not exist. (UNKNOWN_TABLE)"
        );
        assert!(matches!(map_http_error(403, Some(516), "Code: 516. DB::Exception: default: Authentication failed"), AppError::AuthFailed(_)));
        assert!(matches!(map_http_error(404, Some(81), "Code: 81. DB::Exception: Database nope does not exist"), AppError::Sql(m) if m.contains("数据库不存在")));
    }

    #[test]
    fn numeric_types() {
        assert!(DIALECT.is_numeric_type("UInt64"));
        assert!(DIALECT.is_numeric_type("Nullable(Int32)"));
        assert!(DIALECT.is_numeric_type("Decimal(18, 2)"));
        assert!(DIALECT.is_numeric_type("Float32"));
        assert!(!DIALECT.is_numeric_type("String"));
        assert!(!DIALECT.is_numeric_type("DateTime"));
        assert!(!DIALECT.is_numeric_type("Array(UInt8)"));
    }
}
