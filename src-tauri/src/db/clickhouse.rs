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
    /// Decimal 按字符串输出（`output_format_json_quote_decimals = 1`）。默认是 JSON 数字：
    /// 超过 15～17 位有效数字的，经过浮点数就不是原来的数了（123456789012345678.12 → 123456789012345680）
    quote_decimals: bool,
    /// 查询中途出的错按纯文字接在数据后面（`http_write_exception_in_output_format = 0`），不写成一行 JSON
    plain_exceptions: bool,
    /// 上面那个设置服务器认识、却没能关掉（账号不许改设置）：报错可能被写成一行 JSON 混在数据里
    json_exceptions: bool,
}

/// 读结果时接一行数据的回调：列的信息 + 这一行。`Ok(false)` = 够了，不用再读；出错 = 停下
type OnRow<'a> = &'a mut (dyn FnMut(&[Column], Vec<J>) -> AppResult<bool> + Send);

/// 一条查询的结果的开头部分
struct Head {
    columns: Vec<Column>,
    /// 服务器在响应头里给的统计（写了多少行…）
    summary: Option<J>,
}

/// 数据后面跟着的服务器报错 → 整理好的那句话。
/// `last`：前面可能还有数据行（里面也可能有 "Code: " 字样），取最后一处；否则取第一处
fn exception_text(text: &str, last: bool) -> Option<String> {
    let at_line_start = |i: &usize| *i == 0 || text.as_bytes()[*i - 1] == b'\n';
    let all: Vec<usize> = text.match_indices("Code: ").map(|(i, _)| i).collect();
    let at = if last { all.iter().rev().find(|i| at_line_start(i)).or(all.last()) } else { all.iter().find(|i| at_line_start(i)).or(all.first()) };
    let mut msg = &text[*at?..];
    // 25.11 起：报错夹在两行 __exception__ 之间，最后还有一行「长度 标记」
    if let Some(end) = msg.find("__exception__") {
        msg = msg[..end].trim_end();
        if let Some(nl) = msg.rfind('\n')
            && msg[nl + 1..].split(' ').next().is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        {
            msg = &msg[..nl];
        }
    }
    Some(clean_message(msg))
}

/// 把 `JSONCompactEachRowWithNamesAndTypes` 的正文一块一块喂进来：第一行列名、第二行类型、之后每行一个 JSON 数组。
///
/// 查询跑到一半出错时，服务器把报错接在已经输出的数据后面。各个版本写法不一样，都要认出来——
/// 认不出来的后果是：出错的查询看着像成功了，只是数据少了一截（最后还多一行「数据」，内容是那句报错）：
/// - 老版本（22.x、23.x）：直接接一行 `Code: 395. DB::Exception: …`；
/// - 24.x ～ 25.x 默认（`http_write_exception_in_output_format = 1`）：照输出格式写成一行 JSON——`["Code: 395. …"]`，
///   和数据行长得一样，只是列数对不上；
/// - 25.11 起：夹在两行 `__exception__` 之间，然后把连接掐断（客户端这边看到的是一个网络错误）。
struct RowReader {
    buf: Vec<u8>,
    names: Option<Vec<String>>,
    columns: Option<Vec<Column>>,
    /// 数据后面的报错（从它开始，后面的行都是它的一部分）
    exception: Option<String>,
    /// 服务器可能把报错写成一行 JSON（我们没能把那个设置关掉）
    json_exceptions: bool,
    /// 只有一列时：长得像报错的一行先扣着——后面还有数据的话它就是数据，是最后一行的话就是报错
    held: Option<Vec<J>>,
}

impl RowReader {
    fn new(json_exceptions: bool) -> Self {
        Self { buf: Vec::new(), names: None, columns: None, exception: None, json_exceptions, held: None }
    }

    /// 喂一块。`Ok(false)` = `on_row` 说够了
    fn feed(&mut self, chunk: &[u8], on_row: OnRow<'_>) -> AppResult<bool> {
        self.buf.extend_from_slice(chunk);
        let mut from = 0;
        while let Some(n) = self.buf[from..].iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = self.buf[from..from + n].to_vec();
            from += n + 1;
            if !self.line(&line, on_row)? {
                self.buf.drain(..from);
                return Ok(false);
            }
        }
        self.buf.drain(..from);
        Ok(true)
    }

    fn line(&mut self, raw: &[u8], on_row: OnRow<'_>) -> AppResult<bool> {
        let line = raw.strip_suffix(b"\r").unwrap_or(raw);
        if line.is_empty() {
            return Ok(true);
        }
        if let Some(e) = &mut self.exception {
            e.push_str(&String::from_utf8_lossy(line));
            e.push('\n');
            return Ok(true);
        }
        let arr = match serde_json::from_slice::<J>(line) {
            Ok(J::Array(a)) => a,
            // 不是一行数据：服务器的报错
            _ => {
                self.exception = Some(format!("{}\n", String::from_utf8_lossy(line)));
                return Ok(true);
            }
        };
        let Some(names) = &self.names else {
            self.names = Some(arr.into_iter().map(|x| x.as_str().unwrap_or_default().to_string()).collect());
            return Ok(true);
        };
        let Some(columns) = &self.columns else {
            let columns = names
                .iter()
                .zip(arr.iter())
                .map(|(name, ty)| {
                    let ty = ty.as_str().unwrap_or_default();
                    Column { name: name.clone(), type_name: ty.to_string(), numeric: DIALECT.is_numeric_type(ty) }
                })
                .collect();
            self.columns = Some(columns);
            return Ok(true);
        };
        if arr.len() != columns.len() {
            // 写成一行 JSON 的报错：列数对不上（数据行不会这样）
            self.exception = Some(match arr.as_slice() {
                [J::String(s)] => format!("{s}\n"),
                _ => format!("ClickHouse 返回的一行数据有 {} 列，表头是 {} 列\n", arr.len(), columns.len()),
            });
            return Ok(true);
        }
        // 扣着的那一行后面还有数据：它是数据
        if let Some(row) = self.held.take()
            && !on_row(columns, row)?
        {
            return Ok(false);
        }
        if self.json_exceptions && matches!(arr.as_slice(), [J::String(s)] if s.starts_with("Code: ") && s.contains("DB::Exception")) {
            self.held = Some(arr);
            return Ok(true);
        }
        on_row(columns, arr)
    }

    /// 正文读完了（或者读到一半网络层出了错）。服务器的报错优先：新版本出错时掐断连接，网络错误只是表象
    fn finish(&mut self, transport: Option<AppError>) -> AppResult<()> {
        // 最后没有换行的那一截：是报错的话接上；是半行数据的话，说明正文没给全
        let rest = std::mem::take(&mut self.buf);
        let rest = String::from_utf8_lossy(&rest).into_owned();
        let mut cut_short = false;
        if !rest.trim().is_empty() {
            match &mut self.exception {
                Some(e) => e.push_str(&rest),
                None if rest.contains("Code: ") => self.exception = Some(rest),
                None => cut_short = true,
            }
        }
        if let Some(row) = self.held.take()
            && let [J::String(s)] = row.as_slice()
        {
            self.exception = Some(format!("{s}\n"));
        }
        if let Some(text) = &self.exception {
            let msg = exception_text(text, false).unwrap_or_else(|| format!("ClickHouse 返回了不是数据的内容：{}", text.trim().chars().take(300).collect::<String>()));
            return Err(if text.contains("Code: 394") { AppError::Cancelled } else { AppError::Sql(msg) });
        }
        if let Some(e) = transport {
            return Err(e);
        }
        if cut_short {
            return Err(AppError::Sql("ClickHouse 返回的数据不完整（连接中途断开了？）".into()));
        }
        Ok(())
    }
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
    // 查询跑到一半才出错时，正文里前面是已经输出的数据行（可以有好几 MB），报错在最后
    let tail = &body[body.char_indices().rev().nth(64 * 1024).map_or(0, |(i, _)| i)..];
    let msg = exception_text(tail, true).unwrap_or_else(|| clean_message(tail));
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
        let mut me = Self { client, base, headers, database: spec.database.clone(), running: Mutex::new(None), quote_decimals: false, plain_exceptions: false, json_exceptions: false };
        // 握手：验证地址、认证
        me.scalar("SELECT 1", None).await?;
        // 两个输出设置各试一次，行得通才带上：老版本不认识的设置、只读账号不许改的设置，带上去每条查询都会报错
        me.quote_decimals = true;
        if me.scalar("SELECT 1", None).await.is_err() {
            me.quote_decimals = false;
        }
        me.plain_exceptions = true;
        if let Err(e) = me.scalar("SELECT 1", None).await {
            me.plain_exceptions = false;
            // 「不认识这个设置」的老版本本来就是按纯文字写的；别的原因（不许改）才要防着
            me.json_exceptions = !e.to_string().contains("Unknown setting");
        }
        Ok(me)
    }

    pub fn dialect(&self) -> &dyn Dialect {
        &DIALECT
    }

    /// （Decimal 按字符串要, 报错按纯文字写, 报错可能被写成一行 JSON）：连上时探出来的。集成测试里核对用
    #[cfg(test)]
    pub(super) fn output_settings(&self) -> (bool, bool, bool) {
        (self.quote_decimals, self.plain_exceptions, self.json_exceptions)
    }

    fn url(&self, database: Option<&str>, query_id: Option<&str>, params: &[(&str, &str)]) -> String {
        let mut u = reqwest::Url::parse(&self.base).expect("base url");
        {
            let mut q = u.query_pairs_mut();
            q.append_pair("default_format", "JSONCompactEachRowWithNamesAndTypes");
            // 64 位整数按字符串返回，避免 JS 精度丢失
            q.append_pair("output_format_json_quote_64bit_integers", "1");
            q.append_pair("output_format_json_quote_denormals", "1");
            if self.quote_decimals {
                q.append_pair("output_format_json_quote_decimals", "1");
            }
            if self.plain_exceptions {
                q.append_pair("http_write_exception_in_output_format", "0");
            }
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
        let started = Instant::now();
        let mut rows: Vec<Vec<J>> = Vec::new();
        let mut truncated = false;
        let head = self
            .read(sql, database, params, &mut |_, row| {
                if rows.len() >= limit {
                    truncated = true;
                    return Ok(false);
                }
                rows.push(row);
                Ok(true)
            })
            .await?;
        let affected = if head.columns.is_empty() {
            head.summary
                .as_ref()
                .and_then(|s| s.get("written_rows"))
                .and_then(|w| w.as_str().and_then(|x| x.parse::<u64>().ok()).or_else(|| w.as_u64()))
                .or(Some(0))
        } else {
            None
        };
        Ok(ResultSet {
            lost: false,
            statement: sql.to_string(),
            columns: head.columns,
            rows,
            truncated,
            affected,
            elapsed_ms: started.elapsed().as_millis() as u64,
            error: None,
        })
    }

    /// 把一条查询的全部行读出来，一批一批交给 `on_rows`（不整个放进内存；整表导出用）。
    /// `on_rows` 返回错误（比如取消）就停下，并让服务器把这条查询结束掉
    pub async fn stream(&self, sql: &str, database: Option<&str>, batch: usize, on_rows: super::RowSink<'_>) -> AppResult<u64> {
        let mut buf: Vec<Vec<J>> = Vec::with_capacity(batch);
        let mut total = 0u64;
        let head = self
            .read(sql, database, &[], &mut |columns, row| {
                buf.push(row);
                total += 1;
                if buf.len() >= batch {
                    on_rows(columns, std::mem::take(&mut buf))?;
                }
                Ok(true)
            })
            .await?;
        if !buf.is_empty() {
            on_rows(&head.columns, buf)?;
        }
        Ok(total)
    }

    /// 执行一条语句，把结果一行一行交给 `on_row`（`Ok(false)` = 够了，不用再读；出错 = 停下并结束服务器上的查询）
    async fn read(&self, sql: &str, database: Option<&str>, params: &[(&str, &str)], on_row: OnRow<'_>) -> AppResult<Head> {
        let query_id = uuid::Uuid::new_v4().to_string();
        if let Ok(mut r) = self.running.lock() {
            *r = Some(query_id.clone());
        }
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
        let mut reader = RowReader::new(self.json_exceptions);
        // 读到一半网络层出的错。先留着：新版本的服务器查询中途出错时就是把连接掐断的，真正的原因在已经收到的正文里
        let mut transport: Option<AppError> = None;
        let mut stopped: Option<AppError> = None;
        let mut enough = false;
        while let Some(chunk) = stream.next().await {
            match chunk {
                Err(e) => {
                    transport = Some(map_reqwest(e));
                    break;
                }
                Ok(c) => match reader.feed(&c, on_row) {
                    Ok(true) => {}
                    Ok(false) => {
                        enough = true;
                        break;
                    }
                    Err(e) => {
                        stopped = Some(e);
                        break;
                    }
                },
            }
        }
        drop(stream);
        if stopped.is_some() {
            // 没读完就不读了（取消、写文件出错）：让服务器把这条查询结束掉
            let _ = self.cancel().await;
        }
        self.clear_running(&query_id);
        if let Some(e) = stopped {
            return Err(e);
        }
        if !enough {
            reader.finish(transport)?;
        }
        Ok(Head { columns: reader.columns.unwrap_or_default(), summary })
    }

    /// 流式读一条 `… FORMAT Values` 查询：每读出完整的一行（形如 `(1,'a',[1,2])`，原样的字节）回调一次。
    /// 值由 ClickHouse 自己写成字面量，数组、Map、元组这些复杂类型原样存得回去。
    /// `on_row` 返回错误（比如取消）就停下并结束服务器上的查询
    pub async fn stream_values(&self, sql: &str, database: Option<&str>, on_row: &mut (dyn FnMut(&[u8]) -> AppResult<()> + Send)) -> AppResult<u64> {
        let query_id = uuid::Uuid::new_v4().to_string();
        if let Ok(mut r) = self.running.lock() {
            *r = Some(query_id.clone());
        }
        let resp = self.client.post(self.url(database, Some(&query_id), &[])).headers(self.headers.clone()).body(sql.to_string()).send().await.map_err(map_reqwest)?;
        let status = resp.status().as_u16();
        let ch_code: Option<u16> = resp.headers().get("X-ClickHouse-Exception-Code").and_then(|v| v.to_str().ok()).and_then(|s| s.parse().ok());
        if status >= 400 || ch_code.is_some() {
            let body = resp.text().await.unwrap_or_default();
            self.clear_running(&query_id);
            return Err(map_http_error(status, ch_code, &body));
        }
        let mut stream = resp.bytes_stream();
        let mut scan = ValuesScanner::default();
        let mut total = 0u64;
        let mut stop: Option<AppError> = None;
        'outer: while let Some(chunk) = stream.next().await {
            let chunk = match chunk {
                Ok(c) => c,
                Err(e) => {
                    stop = Some(map_reqwest(e));
                    break;
                }
            };
            for &b in chunk.iter() {
                if scan.push(b) {
                    total += 1;
                    if let Err(e) = on_row(&scan.row) {
                        stop = Some(e);
                        break 'outer;
                    }
                    scan.row.clear();
                }
            }
        }
        drop(stream);
        if stop.is_some() {
            // 没读完就不读了：让服务器把这条查询结束掉
            let _ = self.cancel().await;
        }
        self.clear_running(&query_id);
        // 查询跑到一半出错时，服务器把报错的话直接接在数据后面（新版本接完就把连接掐断：这边看到的网络错误只是表象）
        let server_said = scan.garbage().and_then(|text| exception_text(&text, false).map(|m| (text, m)));
        if let Some(e) = stop {
            return Err(match server_said {
                Some((_, msg)) if matches!(e, AppError::Ssh(_)) => AppError::Sql(msg),
                _ => e,
            });
        }
        if let Some((text, msg)) = server_said {
            return Err(if text.contains("Code: 394") { AppError::Cancelled } else { AppError::Sql(msg) });
        }
        if let Some(text) = scan.garbage() {
            return Err(AppError::Sql(clean_message(&text)));
        }
        if !scan.row.is_empty() {
            return Err(AppError::Sql("ClickHouse 返回的数据不完整（连接中途断开了？）".into()));
        }
        Ok(total)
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

/// 把 `FORMAT Values` 的输出（`(1,'a'),(2,'b')…`，行与行之间没有换行）按行切开。一个字节一个字节喂进来
#[derive(Default)]
pub struct ValuesScanner {
    /// 正在攒的这一行（`push` 返回 true 时是完整的一行，用完要清空）
    pub row: Vec<u8>,
    depth: usize,
    in_str: bool,
    esc: bool,
    /// 行与行之间出现了不该有的东西（服务器的报错）：从那里起全部收在这里
    junk: Vec<u8>,
    bad: bool,
}

impl ValuesScanner {
    /// 喂一个字节；正好读完一行时返回 true
    pub fn push(&mut self, b: u8) -> bool {
        if self.bad {
            if self.junk.len() < 4096 {
                self.junk.push(b);
            }
            return false;
        }
        if self.in_str {
            self.row.push(b);
            if self.esc {
                self.esc = false;
            } else if b == b'\\' {
                self.esc = true;
            } else if b == b'\'' {
                self.in_str = false;
            }
            return false;
        }
        match b {
            b'(' | b'[' | b'{' if self.depth > 0 || b == b'(' => {
                self.depth += 1;
                self.row.push(b);
            }
            b')' | b']' | b'}' if self.depth > 0 => {
                self.depth -= 1;
                self.row.push(b);
                return self.depth == 0;
            }
            b'\'' if self.depth > 0 => {
                self.in_str = true;
                self.row.push(b);
            }
            _ if self.depth > 0 => self.row.push(b),
            b',' | b' ' | b'\n' | b'\r' | b'\t' => {}
            _ => {
                self.bad = true;
                self.junk.push(b);
            }
        }
        false
    }

    /// 行与行之间出现的不该有的内容（没有就是 None）
    pub fn garbage(&self) -> Option<String> {
        self.bad.then(|| String::from_utf8_lossy(&self.junk).trim().to_string())
    }
}

/// 一行 Values 里不是合法 UTF-8 的字节（String 列里放的二进制）写成 `\xHH`：
/// 转储文件才是一份干净的 UTF-8 文本，ClickHouse 读回来还是原来的字节
pub fn values_row_text(row: &[u8]) -> std::borrow::Cow<'_, str> {
    if let Ok(s) = std::str::from_utf8(row) {
        return std::borrow::Cow::Borrowed(s);
    }
    let mut out = String::with_capacity(row.len() + 16);
    for chunk in row.utf8_chunks() {
        out.push_str(chunk.valid());
        for b in chunk.invalid() {
            out.push_str(&format!("\\x{b:02X}"));
        }
    }
    std::borrow::Cow::Owned(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 把一段正文（分成几块）喂给 RowReader：读出的行 + 最后的结果
    fn read_body(json_exceptions: bool, chunks: &[&[u8]], transport: bool) -> (Vec<Vec<J>>, Result<(), AppError>) {
        let mut rows: Vec<Vec<J>> = Vec::new();
        let mut reader = RowReader::new(json_exceptions);
        let res = {
            let mut on = |_: &[Column], row: Vec<J>| {
                rows.push(row);
                Ok(true)
            };
            for c in chunks {
                assert!(reader.feed(c, &mut on).unwrap());
            }
            let cut = transport.then(|| AppError::Ssh("ClickHouse 网络错误：error decoding response body".into()));
            reader.finish(cut)
        };
        (rows, res)
    }

    const HEAD2: &[u8] = b"[\"n\", \"s\"]\n[\"UInt64\", \"String\"]\n";
    const HEAD1: &[u8] = b"[\"s\"]\n[\"String\"]\n";

    /// 两个输出设置：连上时探过、行得通的才带在每个请求上
    #[test]
    fn output_settings_ride_on_every_request_only_when_the_server_took_them() {
        let driver = |quote_decimals: bool, plain_exceptions: bool| ChDriver {
            client: reqwest::Client::new(),
            base: "http://ch.local:8123/".into(),
            headers: HeaderMap::new(),
            database: None,
            running: Mutex::new(None),
            quote_decimals,
            plain_exceptions,
            json_exceptions: false,
        };
        let both = driver(true, true).url(None, None, &[]);
        assert!(both.contains("output_format_json_quote_decimals=1") && both.contains("http_write_exception_in_output_format=0"), "{both}");
        let none = driver(false, false).url(Some("db1"), None, &[]);
        assert!(!none.contains("quote_decimals") && !none.contains("http_write_exception"), "{none}");
        assert!(none.contains("database=db1") && none.contains("output_format_json_quote_64bit_integers=1"), "{none}");
    }

    #[test]
    fn rows_are_read_across_chunk_boundaries() {
        let body = [HEAD2, b"[\"1\", \"a\"]\n[\"2\", \"b\\nc\"]\n"].concat();
        // 不管正文在哪里被切开，读出来的都一样
        for cut in 0..body.len() {
            let (rows, res) = read_body(false, &[&body[..cut], &body[cut..]], false);
            assert!(res.is_ok(), "{cut}: {res:?}");
            assert_eq!(rows, vec![vec![serde_json::json!("1"), serde_json::json!("a")], vec![serde_json::json!("2"), serde_json::json!("b\nc")]], "{cut}");
        }
        // 没有结果集的语句：一行都没有
        let (rows, res) = read_body(false, &[b""], false);
        assert!(rows.is_empty() && res.is_ok());
        // 正文只给了一半（最后一行没写完）、又没有别的说法：不能当成读完了
        let (rows, res) = read_body(false, &[HEAD2, b"[\"1\", \"a\"]\n[\"2\", \"b"], false);
        assert_eq!(rows.len(), 1);
        assert!(res.unwrap_err().to_string().contains("不完整"));
        // 读到一半网络断了
        let (_, res) = read_body(false, &[HEAD2, b"[\"1\", \"a\"]\n"], true);
        assert!(matches!(res, Err(AppError::Ssh(_))), "{res:?}");
    }

    #[test]
    fn an_error_in_the_middle_of_a_query_is_an_error_whatever_the_server_version_writes() {
        let said = |res: Result<(), AppError>| res.unwrap_err().to_string();
        // 老版本（22.x）：一行纯文字接在数据后面
        let (rows, res) = read_body(false, &[HEAD2, b"[\"1\", \"a\"]\nCode: 395. DB::Exception: boom: while executing 'FUNCTION throwIf'. (FUNCTION_THROW_IF_VALUE_IS_NON_ZERO) (version 22.8.13.1 (official build))\n"], false);
        assert_eq!(rows.len(), 1);
        assert_eq!(said(res), "Code: 395. boom: while executing 'FUNCTION throwIf'. (FUNCTION_THROW_IF_VALUE_IS_NON_ZERO)");
        // 接在半行数据后面（没有换行）
        let (_, res) = read_body(false, &[HEAD2, b"[\"1\", \"a\"]\n[\"2\", \"bCode: 241. DB::Exception: Memory limit exceeded (version 22.8)"], false);
        assert_eq!(said(res), "Code: 241. Memory limit exceeded");

        // 24.x ～ 25.x 默认：写成一行 JSON。原来被当成最后一行数据——查询看着成功了，数据少了一截
        let (rows, res) = read_body(false, &[HEAD2, b"[\"1\", \"a\"]\n[\"Code: 395. DB::Exception: boom (version 24.8.4.13 (official build))\"]\n"], false);
        assert_eq!(rows.len(), 1, "报错不能算一行数据");
        assert_eq!(said(res), "Code: 395. boom");
        // 列数对不上、又不是一句话的：也不能当数据
        let (rows, res) = read_body(false, &[HEAD2, b"[\"1\", \"a\"]\n[1, 2, 3]\n"], false);
        assert_eq!(rows.len(), 1);
        assert!(said(res).contains("有 3 列，表头是 2 列"));

        // 25.11 起：夹在两行 __exception__ 之间，然后连接被掐断（这边看到的是网络错误——那只是表象）
        let framed = b"[\"1\", \"a\"]\n\r\n__exception__\r\ntshrgpgwwideptkl\r\nCode: 395. DB::Exception: boom: while executing 'FUNCTION throwIf'. (FUNCTION_THROW_IF_VALUE_IS_NON_ZERO) (version 26.11.6.4 (official build))\n286 tshrgpgwwideptkl\r\n__exception__\r\n";
        for transport in [true, false] {
            let (rows, res) = read_body(false, &[HEAD2, framed], transport);
            assert_eq!(rows.len(), 1);
            assert_eq!(said(res), "Code: 395. boom: while executing 'FUNCTION throwIf'. (FUNCTION_THROW_IF_VALUE_IS_NON_ZERO)");
        }
        // 报错里没有带版本号的那一截时，后面的「长度 标记」和 __exception__ 也不能混进报错里
        let bare = b"[\"1\", \"a\"]\n\r\n__exception__\r\nabcdefghijklmnop\r\nCode: 395. DB::Exception: boom\n31 abcdefghijklmnop\r\n__exception__\r\n";
        let (_, res) = read_body(false, &[HEAD2, bare], true);
        assert_eq!(said(res), "Code: 395. boom");
        // 被「停止」的查询：算取消，不算出错
        let (_, res) = read_body(false, &[HEAD2, b"Code: 394. DB::Exception: Query was cancelled. (QUERY_WAS_CANCELLED) (version 23.3)\n"], false);
        assert!(matches!(res, Err(AppError::Cancelled)), "{res:?}");
    }

    #[test]
    fn a_single_text_column_that_looks_like_an_error_is_data_unless_it_is_the_servers_last_word() {
        let exc = b"[\"Code: 60. DB::Exception: Table default.x does not exist. (UNKNOWN_TABLE) (version 24.8)\"]\n";
        // 查日志表里的报错那一列：值本身就长这样。只有一列时靠列数分不出来
        let body = [HEAD1, b"[\"a\"]\n", exc, b"[\"b\"]\n"].concat();
        // 我们把「报错写成 JSON」关掉了的服务器（正常情况）：全是数据
        let (rows, res) = read_body(false, &[&body, exc], false);
        assert!(res.is_ok() && rows.len() == 4, "{res:?} {}", rows.len());
        // 没能关掉的服务器：中间的是数据；最后一行是这个样子的，算报错（宁可报错，不能把出了错的查询当成成功）
        let (rows, res) = read_body(true, &[&body], false);
        assert!(res.is_ok() && rows.len() == 3, "{res:?} {}", rows.len());
        let (rows, res) = read_body(true, &[&body, exc], false);
        assert_eq!(rows.len(), 3);
        assert_eq!(res.unwrap_err().to_string(), "Code: 60. Table default.x does not exist. (UNKNOWN_TABLE)");
    }

    #[test]
    fn the_error_is_found_behind_megabytes_of_rows() {
        // 查询跑到一半才出错、而响应头还没发：状态码是 500，正文里前面是已经输出的数据行
        let mut body = String::new();
        for i in 0..50_000 {
            body.push_str(&format!("[\"{i}\", \"Code: 1. not this one\"]\n"));
        }
        body.push_str("Code: 395. DB::Exception: boom (version 26.11.6.4 (official build))\n");
        assert!(matches!(map_http_error(500, Some(395), &body), AppError::Sql(m) if m == "Code: 395. boom"));
        // 报错接在半行数据后面（前面没有换行）、前面的数据里又有同样的字样：要的是最后一处
        let body = "[\"1\", \"Code: 1. not this one\"]\n[\"2\", \"abCode: 395. DB::Exception: boom (version 26)";
        assert!(matches!(map_http_error(500, Some(395), body), AppError::Sql(m) if m == "Code: 395. boom"));
        // 中文在 64KB 的边界上也不出错
        let body = format!("{}Code: 62. DB::Exception: 语法错误 (version 26)", "表".repeat(40_000));
        assert!(matches!(map_http_error(400, Some(62), &body), AppError::Sql(m) if m == "Code: 62. 语法错误"));
        assert_eq!(exception_text("no error here", true), None);
    }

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
    fn values_output_is_cut_into_rows() {
        let feed = |text: &[u8]| {
            let mut sc = ValuesScanner::default();
            let mut rows = Vec::new();
            for &b in text {
                if sc.push(b) {
                    rows.push(String::from_utf8_lossy(&sc.row).into_owned());
                    sc.row.clear();
                }
            }
            (rows, sc.garbage(), sc.row.len())
        };
        let (rows, junk, left) = feed(br"(1,'a),(b','it\'s',[1,2,(3,'x]')],{'k':(1,2)},NULL),(2,'\\',[],{},'\'')");
        assert_eq!(rows, vec![r"(1,'a),(b','it\'s',[1,2,(3,'x]')],{'k':(1,2)},NULL)", r"(2,'\\',[],{},'\'')"]);
        assert_eq!((junk, left), (None, 0));
        // 查询跑到一半出错：报错的话接在数据后面
        let (rows, junk, _) = feed(b"(1),(2)\nCode: 241. DB::Exception: Memory limit exceeded");
        assert_eq!(rows.len(), 2);
        assert_eq!(junk.as_deref(), Some("Code: 241. DB::Exception: Memory limit exceeded"));
        // 连接断在一行中间
        let (rows, junk, left) = feed(b"(1),(2,'ab");
        assert_eq!((rows.len(), junk, left > 0), (1, None, true));
        assert_eq!(feed(b"").0.len(), 0);
        // 不是合法 UTF-8 的字节写成 \xHH，别的不动
        assert_eq!(values_row_text("(1,'中文')".as_bytes()), "(1,'中文')");
        assert_eq!(values_row_text(b"(1,'a\xff\xfeb\xe4\xb8\xad')"), "(1,'a\\xFF\\xFEb中')");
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
