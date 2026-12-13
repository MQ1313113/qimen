//! 导出（CSV / Excel / SQL）与导入 CSV。
//!
//! 导出：
//! - 整表导出按页从服务端读（每页 [`PAGE`] 行），边读边写文件，内存里只有一页。
//!   有单列主键 / 唯一键且用户没指定排序时用「键集翻页」（`WHERE 键 > 上一页最后一行 ORDER BY 键`），
//!   大表不会越翻越慢，导出期间有写入也不会重复或漏掉已有的行；否则退回 OFFSET 翻页。
//! - 先写到 `<目标>.qimen-part`，全部写完才改名成目标文件；失败或取消时删掉，不留半截文件。
//! - Excel 自己写（xlsx 就是 zip 里放几份 XML），不引新依赖；超过行数上限直接报错，不悄悄截断。
//!
//! 导入 CSV：
//! - 整个文件读进内存解析（上限 [`MAX_IMPORT_BYTES`]），自动识别编码（UTF-8 / UTF-16 / GBK）和分隔符。
//! - SQL 在后端生成，多行一条 INSERT；有事务的库整批在一个事务里，任何一批失败全部回滚。

use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value as J;

use super::edit::{self, Flavor};
use super::{Column, DbManager, Dialect, Filter, QUERY_TIMEOUT, Sort, meta};
use crate::error::{AppError, AppResult};

/// 整表导出每页读多少行
const PAGE: usize = 5000;
/// Excel 一张表最多 1,048,576 行，第一行是表头
const XLSX_MAX_ROWS: u64 = 1_048_575;
/// Excel 一个单元格最多 32,767 个字符
const XLSX_MAX_CELL: usize = 32_767;
/// 导入文件大小上限（整个读进内存）
pub const MAX_IMPORT_BYTES: u64 = 256 * 1024 * 1024;
/// 导入时多少行拼成一条 INSERT（SQL Server 一条最多 1000 行）
const IMPORT_BATCH: usize = 200;
const PREVIEW_ROWS: usize = 50;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Format {
    Csv,
    Xlsx,
    Sql,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportOptions {
    pub format: Format,
    /// CSV：文件开头写 UTF-8 BOM（Excel 双击打开中文不乱码）
    #[serde(default)]
    pub bom: bool,
    /// SQL：文件开头带建表语句
    #[serde(default)]
    pub include_ddl: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportSummary {
    pub path: String,
    pub rows: u64,
    pub bytes: u64,
    pub elapsed_ms: u64,
    /// 给用户的提醒（如 Excel 里有被截断的超长单元格）
    pub note: Option<String>,
}

// ---------------- 写文件 ----------------

fn cell_text(v: &J) -> String {
    match v {
        J::Null => String::new(),
        J::String(s) => s.clone(),
        J::Bool(b) => b.to_string(),
        J::Number(n) => n.to_string(),
        J::Object(o) if o.len() == 1 && o.get("$hex").is_some_and(|h| h.is_string()) => format!("0x{}", o["$hex"].as_str().unwrap_or_default()),
        other => other.to_string(),
    }
}

fn csv_field(s: &str, delimiter: char, out: &mut String) {
    let needs = s.contains(delimiter) || s.contains('"') || s.contains('\n') || s.contains('\r') || s.starts_with(' ') || s.ends_with(' ');
    if !needs {
        out.push_str(s);
        return;
    }
    out.push('"');
    for ch in s.chars() {
        if ch == '"' {
            out.push('"');
        }
        out.push(ch);
    }
    out.push('"');
}

/// XML 文本转义；XML 1.0 不允许的控制字符直接去掉（留着 Excel 会说文件损坏）
fn xml_escape(s: &str, out: &mut String) {
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\t' | '\n' | '\r' => out.push(ch),
            c if (c as u32) < 0x20 || c == '\u{FFFE}' || c == '\u{FFFF}' => {}
            c => out.push(c),
        }
    }
}

/// 列号（从 0 开始）→ A、B … Z、AA …
fn col_letters(mut i: usize) -> String {
    let mut s = Vec::new();
    loop {
        s.push(b'A' + (i % 26) as u8);
        if i < 26 {
            break;
        }
        i = i / 26 - 1;
    }
    s.reverse();
    String::from_utf8(s).unwrap_or_default()
}

/// 这个值能不能当数字写进 Excel：Excel 的数字只有 15 位有效数字，超过的（大整数、长小数）保留成文本
fn xlsx_number(v: &J, numeric: bool) -> Option<String> {
    let s = match v {
        J::Number(n) => n.to_string(),
        J::String(s) if numeric => s.trim().to_string(),
        _ => return None,
    };
    if !edit::is_plain_number(&s) || s.to_ascii_lowercase().contains('e') && s.len() > 24 {
        return None;
    }
    let digits = s.split(['e', 'E']).next().unwrap_or("").bytes().filter(u8::is_ascii_digit).count();
    (digits <= 15).then(|| s.trim_start_matches('+').to_string())
}

enum Sink {
    Csv(BufWriter<File>),
    Sql { w: BufWriter<File>, target: String, cols: String },
    Xlsx { zip: Box<zip::ZipWriter<BufWriter<File>>>, truncated: u64 },
}

/// 一次导出的文件写入器：`begin` → 若干次 `row` → `finish`；中途出错调用方丢弃它并删临时文件
struct Writer {
    sink: Sink,
    part: PathBuf,
    dest: PathBuf,
    rows: u64,
    numeric: Vec<bool>,
    buf: String,
}

const XLSX_CONTENT_TYPES: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/><Override PartName="/xl/worksheets/sheet1.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/><Override PartName="/xl/styles.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.styles+xml"/></Types>"#;
const XLSX_RELS: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="xl/workbook.xml"/></Relationships>"#;
const XLSX_WORKBOOK_RELS: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/></Relationships>"#;
/// 样式 0 = 默认；1 = 加粗（表头）
const XLSX_STYLES: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><fonts count="2"><font><sz val="11"/><name val="Calibri"/></font><font><b/><sz val="11"/><name val="Calibri"/></font></fonts><fills count="2"><fill><patternFill patternType="none"/></fill><fill><patternFill patternType="gray125"/></fill></fills><borders count="1"><border><left/><right/><top/><bottom/><diagonal/></border></borders><cellStyleXfs count="1"><xf numFmtId="0" fontId="0" fillId="0" borderId="0"/></cellStyleXfs><cellXfs count="2"><xf numFmtId="0" fontId="0" fillId="0" borderId="0" xfId="0"/><xf numFmtId="0" fontId="1" fillId="0" borderId="0" xfId="0" applyFont="1"/></cellXfs></styleSheet>"#;

fn io_err(e: impl std::fmt::Display) -> AppError {
    AppError::Io(std::io::Error::other(e.to_string()))
}

impl Writer {
    /// `sheet`：Excel 工作表名 / SQL 里的表名；`dialect`：SQL 格式用来加引号
    fn begin(dest: &Path, opts: &ExportOptions, columns: &[Column], sheet: &str, dialect: &dyn Dialect, ddl: Option<&str>) -> AppResult<Self> {
        if columns.is_empty() {
            return Err(AppError::Invalid("没有可导出的列".into()));
        }
        let mut name = dest.file_name().map(|n| n.to_os_string()).ok_or_else(|| AppError::Invalid("导出路径无效".into()))?;
        name.push(".qimen-part");
        let part = dest.with_file_name(name);
        let file = File::create(&part).map_err(|e| AppError::Invalid(format!("无法写入 {}：{e}", dest.display())))?;
        let mut w = BufWriter::with_capacity(256 * 1024, file);
        let numeric = columns.iter().map(|c| c.numeric).collect();
        let mut buf = String::new();
        let sink = match opts.format {
            Format::Csv => {
                if opts.bom {
                    w.write_all(b"\xEF\xBB\xBF")?;
                }
                for (i, c) in columns.iter().enumerate() {
                    if i > 0 {
                        buf.push(',');
                    }
                    csv_field(&c.name, ',', &mut buf);
                }
                buf.push_str("\r\n");
                w.write_all(buf.as_bytes())?;
                Sink::Csv(w)
            }
            Format::Sql => {
                writeln!(w, "-- 由 Qimen 导出：{}", super::dump::one_line(sheet))?;
                if let Some(d) = ddl {
                    writeln!(w, "\n{};\n", d.trim().trim_end_matches(';'))?;
                }
                let cols = columns.iter().map(|c| dialect.quote_ident(&c.name)).collect::<Vec<_>>().join(", ");
                Sink::Sql { w, target: dialect.quote_ident(sheet), cols }
            }
            Format::Xlsx => {
                let mut zip = zip::ZipWriter::new(w);
                let o = zip::write::SimpleFileOptions::default();
                for (path, body) in [("[Content_Types].xml", XLSX_CONTENT_TYPES), ("_rels/.rels", XLSX_RELS), ("xl/_rels/workbook.xml.rels", XLSX_WORKBOOK_RELS), ("xl/styles.xml", XLSX_STYLES)] {
                    zip.start_file(path, o).map_err(io_err)?;
                    zip.write_all(body.as_bytes())?;
                }
                // 工作表名：最多 31 个字符，不能含 : \ / ? * [ ]
                let mut sheet_name: String = sheet.chars().map(|c| if ":\\/?*[]".contains(c) { '_' } else { c }).take(31).collect();
                if sheet_name.trim().is_empty() {
                    sheet_name = "Sheet1".into();
                }
                buf.push_str(r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name=""#);
                xml_escape(&sheet_name, &mut buf);
                buf.push_str(r#"" sheetId="1" r:id="rId1"/></sheets></workbook>"#);
                zip.start_file("xl/workbook.xml", o).map_err(io_err)?;
                zip.write_all(buf.as_bytes())?;
                zip.start_file("xl/worksheets/sheet1.xml", o).map_err(io_err)?;
                buf.clear();
                // 冻结表头行
                buf.push_str(r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetViews><sheetView workbookViewId="0"><pane ySplit="1" topLeftCell="A2" activePane="bottomLeft" state="frozen"/></sheetView></sheetViews><sheetData><row r="1">"#);
                for (i, c) in columns.iter().enumerate() {
                    buf.push_str(&format!(r#"<c r="{}1" s="1" t="inlineStr"><is><t xml:space="preserve">"#, col_letters(i)));
                    xml_escape(&c.name, &mut buf);
                    buf.push_str("</t></is></c>");
                }
                buf.push_str("</row>");
                zip.write_all(buf.as_bytes())?;
                Sink::Xlsx { zip: Box::new(zip), truncated: 0 }
            }
        };
        buf.clear();
        Ok(Self { sink, part, dest: dest.to_path_buf(), rows: 0, numeric, buf })
    }

    fn row(&mut self, dialect: &dyn Dialect, row: &[J]) -> AppResult<()> {
        self.rows += 1;
        let buf = &mut self.buf;
        buf.clear();
        match &mut self.sink {
            Sink::Csv(w) => {
                for (i, v) in row.iter().enumerate() {
                    if i > 0 {
                        buf.push(',');
                    }
                    csv_field(&cell_text(v), ',', buf);
                }
                buf.push_str("\r\n");
                w.write_all(buf.as_bytes())?;
            }
            Sink::Sql { w, target, cols } => {
                buf.push_str(&format!("INSERT INTO {target} ({cols}) VALUES ("));
                for (i, v) in row.iter().enumerate() {
                    if i > 0 {
                        buf.push_str(", ");
                    }
                    let numeric = self.numeric.get(i).copied().unwrap_or(false);
                    match edit::literal(dialect, v, numeric) {
                        Ok(l) => buf.push_str(&l),
                        // 数组 / 对象（ClickHouse）：按 JSON 文本写成字符串
                        Err(_) => buf.push_str(&dialect.quote_str(&v.to_string())),
                    }
                }
                buf.push_str(");\n");
                w.write_all(buf.as_bytes())?;
            }
            Sink::Xlsx { zip, truncated } => {
                if self.rows > XLSX_MAX_ROWS {
                    return Err(AppError::Invalid(format!("超过 Excel 一张表的行数上限（{XLSX_MAX_ROWS} 行数据），请改用 CSV 导出")));
                }
                let r = self.rows + 1;
                buf.push_str(&format!(r#"<row r="{r}">"#));
                for (i, v) in row.iter().enumerate() {
                    if v.is_null() {
                        continue;
                    }
                    let cell = format!("{}{r}", col_letters(i));
                    if let Some(n) = xlsx_number(v, self.numeric.get(i).copied().unwrap_or(false)) {
                        buf.push_str(&format!(r#"<c r="{cell}"><v>{n}</v></c>"#));
                    } else if let J::Bool(b) = v {
                        buf.push_str(&format!(r#"<c r="{cell}" t="b"><v>{}</v></c>"#, u8::from(*b)));
                    } else {
                        let mut text = cell_text(v);
                        if text.chars().count() > XLSX_MAX_CELL {
                            text = text.chars().take(XLSX_MAX_CELL).collect();
                            *truncated += 1;
                        }
                        buf.push_str(&format!(r#"<c r="{cell}" t="inlineStr"><is><t xml:space="preserve">"#));
                        xml_escape(&text, buf);
                        buf.push_str("</t></is></c>");
                    }
                }
                buf.push_str("</row>");
                zip.write_all(buf.as_bytes())?;
            }
        }
        Ok(())
    }

    /// 写完收尾，把临时文件改名成目标文件
    fn finish(self) -> AppResult<(u64, u64, Option<String>)> {
        let mut note = None;
        match self.sink {
            Sink::Csv(mut w) => w.flush()?,
            Sink::Sql { mut w, .. } => w.flush()?,
            Sink::Xlsx { mut zip, truncated } => {
                zip.write_all(b"</sheetData></worksheet>")?;
                let mut w = zip.finish().map_err(io_err)?;
                w.flush()?;
                if truncated > 0 {
                    note = Some(format!("有 {truncated} 个单元格超过 Excel 的 {XLSX_MAX_CELL} 字上限，已截断；要完整内容请用 CSV"));
                }
            }
        }
        std::fs::rename(&self.part, &self.dest).map_err(|e| AppError::Invalid(format!("无法写入 {}：{e}", self.dest.display())))?;
        let bytes = std::fs::metadata(&self.dest).map(|m| m.len()).unwrap_or(0);
        Ok((self.rows, bytes, note))
    }
}

fn cancelled(flag: &AtomicBool) -> AppResult<()> {
    if flag.load(Ordering::Relaxed) { Err(AppError::Cancelled) } else { Ok(()) }
}

/// 跑 `body`；失败（含取消）时删掉临时文件
async fn guarded<F>(dest: &Path, body: F) -> AppResult<ExportSummary>
where
    F: std::future::Future<Output = AppResult<(u64, u64, Option<String>)>>,
{
    let started = Instant::now();
    let mut name = dest.file_name().map(|n| n.to_os_string()).unwrap_or_default();
    name.push(".qimen-part");
    let part = dest.with_file_name(name);
    match body.await {
        Ok((rows, bytes, note)) => Ok(ExportSummary { path: dest.to_string_lossy().into_owned(), rows, bytes, elapsed_ms: started.elapsed().as_millis() as u64, note }),
        Err(e) => {
            let _ = std::fs::remove_file(&part);
            Err(e)
        }
    }
}

impl DbManager {
    /// 登记一个可取消的任务；返回取消标志
    pub fn job_begin(&self, job_id: &str) -> Arc<AtomicBool> {
        let flag = Arc::new(AtomicBool::new(false));
        if let Ok(mut j) = self.jobs.lock() {
            j.insert(job_id.to_string(), flag.clone());
        }
        flag
    }
    pub fn job_end(&self, job_id: &str) {
        if let Ok(mut j) = self.jobs.lock() {
            j.remove(job_id);
        }
    }
    /// 请求取消；任务不存在（已结束）时返回 false
    pub fn job_cancel(&self, job_id: &str) -> bool {
        self.jobs.lock().ok().and_then(|j| j.get(job_id).cloned()).map(|f| f.store(true, Ordering::Relaxed)).is_some()
    }

    /// 把一张表（可带筛选和排序）导出到文件。`progress` 每写完一页回调一次已写行数。
    #[allow(clippy::too_many_arguments)]
    pub async fn export_table(
        &self,
        conn_id: String,
        schema: String,
        table: String,
        sort: Option<Sort>,
        filters: Vec<Filter>,
        path: String,
        opts: ExportOptions,
        cancel: &AtomicBool,
        progress: &(dyn Fn(u64) + Send + Sync),
    ) -> AppResult<ExportSummary> {
        let s = self.get(&conn_id)?;
        let dest = PathBuf::from(&path);
        guarded(&dest, async {
            let d = s.driver.dialect();
            let cols = meta(s.driver.columns(&schema, &table)).await?;
            let numeric = |name: &str| cols.iter().any(|c| c.name == name && d.is_numeric_type(&c.type_name));
            let where_sql = d.where_clause(&filters, &numeric)?;
            // 键集翻页的条件：没有用户排序，且能用单独一列定位一行
            let key: Option<String> = if sort.is_some() {
                None
            } else {
                let indexes = meta(s.driver.indexes(&schema, &table)).await.unwrap_or_default();
                edit::pick_key(Flavor::of(&s.driver), &cols, &indexes).ok().filter(|k| k.len() == 1).map(|mut k| k.remove(0))
            };
            let ddl = if opts.format == Format::Sql && opts.include_ddl { Some(meta(s.driver.ddl(&schema, &table)).await?) } else { None };
            let from = format!("SELECT * FROM {}", d.qualified(&schema, &table));
            let mut writer: Option<Writer> = None;
            let mut last_key: Option<J> = None;
            let mut offset = 0usize;
            loop {
                cancelled(cancel)?;
                let mut conds: Vec<String> = Vec::new();
                if !where_sql.is_empty() {
                    conds.push(format!("({where_sql})"));
                }
                if let (Some(k), Some(v)) = (&key, &last_key) {
                    conds.push(format!("{} > {}", d.quote_ident(k), edit::literal(d, v, numeric(k))?));
                }
                let base = if conds.is_empty() { from.clone() } else { format!("{from} WHERE {}", conds.join(" AND ")) };
                let sql = match &key {
                    Some(k) => d.page_sql(&base, Some(&Sort { column: k.clone(), desc: false }), PAGE, 0),
                    None => d.page_sql(&base, sort.as_ref(), PAGE, offset),
                };
                let set = {
                    let _gate = s.gate.read().await;
                    tokio::time::timeout(QUERY_TIMEOUT, s.driver.execute(&sql, Some(&schema), PAGE))
                        .await
                        .map_err(|_| AppError::Timeout(format!("读取数据超过 {} 秒", QUERY_TIMEOUT.as_secs())))??
                };
                if writer.is_none() {
                    writer = Some(Writer::begin(&dest, &opts, &set.columns, &table, d, ddl.as_deref())?);
                }
                let w = writer.as_mut().expect("上面刚创建");
                for row in &set.rows {
                    w.row(d, row)?;
                }
                progress(w.rows);
                let n = set.rows.len();
                if n < PAGE {
                    break;
                }
                if let Some(k) = &key {
                    let idx = set.columns.iter().position(|c| &c.name == k).ok_or_else(|| AppError::Internal(format!("结果里没有键列 {k}")))?;
                    let v = set.rows[n - 1].get(idx).cloned().unwrap_or(J::Null);
                    if v.is_null() || last_key.as_ref() == Some(&v) {
                        return Err(AppError::Internal(format!("键列 {k} 的值没有前进，导出中止（避免死循环）")));
                    }
                    last_key = Some(v);
                } else {
                    offset += n;
                }
            }
            writer.expect("至少执行过一次").finish()
        })
        .await
    }

    /// 把前端手里的一份结果集（查询结果）导出到文件
    pub async fn export_rows(&self, conn_id: String, name: String, columns: Vec<Column>, rows: Vec<Vec<J>>, path: String, opts: ExportOptions) -> AppResult<ExportSummary> {
        let s = self.get(&conn_id)?;
        let dest = PathBuf::from(&path);
        guarded(&dest, async {
            let d = s.driver.dialect();
            let mut w = Writer::begin(&dest, &opts, &columns, if name.trim().is_empty() { "result" } else { name.trim() }, d, None)?;
            for row in &rows {
                w.row(d, row)?;
            }
            w.finish()
        })
        .await
    }
}

// ---------------- 导入 CSV ----------------

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CsvOptions {
    /// 分隔符；不传则自动识别
    pub delimiter: Option<String>,
    /// UTF-8 / GBK / UTF-16LE / UTF-16BE；不传则自动识别
    pub encoding: Option<String>,
    /// 第一行是列名
    #[serde(default = "yes")]
    pub header: bool,
}

fn yes() -> bool {
    true
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CsvPreview {
    pub delimiter: String,
    pub encoding: String,
    /// 列名（没有表头行时是「第 1 列」…）
    pub headers: Vec<String>,
    /// 前几行数据
    pub rows: Vec<Vec<String>>,
    /// 数据行总数（不含表头）
    pub total_rows: u64,
}

/// 字节 → 文本：BOM 优先，其次合法的 UTF-8，否则按 GBK（GB18030）
fn decode(bytes: &[u8], forced: Option<&str>) -> AppResult<(String, String)> {
    if let Some(name) = forced.map(str::trim).filter(|n| !n.is_empty()) {
        let enc = encoding_rs::Encoding::for_label(name.as_bytes()).ok_or_else(|| AppError::Invalid(format!("不支持的编码 {name}")))?;
        let (text, _, _) = enc.decode(bytes);
        return Ok((text.into_owned(), name.to_string()));
    }
    if let Some((enc, bom_len)) = encoding_rs::Encoding::for_bom(bytes) {
        let (text, _) = enc.decode_without_bom_handling(&bytes[bom_len..]);
        return Ok((text.into_owned(), enc.name().to_string()));
    }
    match std::str::from_utf8(bytes) {
        Ok(s) => Ok((s.to_string(), "UTF-8".into())),
        Err(_) => {
            let (text, _, _) = encoding_rs::GB18030.decode(bytes);
            Ok((text.into_owned(), "GBK".into()))
        }
    }
}

/// 第一行里（引号外）出现最多的候选分隔符
fn detect_delimiter(text: &str) -> char {
    let mut counts = [(',', 0usize), ('\t', 0), (';', 0), ('|', 0)];
    let mut quoted = false;
    for ch in text.chars() {
        match ch {
            '"' => quoted = !quoted,
            '\n' if !quoted => break,
            c if !quoted => {
                if let Some(e) = counts.iter_mut().find(|e| e.0 == c) {
                    e.1 += 1;
                }
            }
            _ => {}
        }
    }
    counts.iter().max_by_key(|e| e.1).filter(|e| e.1 > 0).map(|e| e.0).unwrap_or(',')
}

/// RFC 4180：字段可用双引号包起来，里面的引号写两遍，引号内可以有分隔符和换行。行尾 \r\n / \n / \r 都认。
/// 完全空白的行跳过。
pub fn parse_csv(text: &str, delimiter: char) -> AppResult<Vec<Vec<String>>> {
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut row: Vec<String> = Vec::new();
    let mut field = String::new();
    let mut chars = text.chars().peekable();
    let (mut quoted, mut was_quoted) = (false, false);
    let mut line = 1usize;
    let mut quote_line = 1usize;
    let mut end_row = |row: &mut Vec<String>, field: &mut String, was_quoted: &mut bool| {
        row.push(std::mem::take(field));
        let blank = row.len() == 1 && row[0].is_empty() && !*was_quoted;
        *was_quoted = false;
        let r = std::mem::take(row);
        if !blank {
            rows.push(r);
        }
    };
    while let Some(c) = chars.next() {
        if quoted {
            match c {
                '"' if chars.peek() == Some(&'"') => {
                    chars.next();
                    field.push('"');
                }
                '"' => quoted = false,
                '\n' => {
                    line += 1;
                    field.push(c);
                }
                _ => field.push(c),
            }
            continue;
        }
        match c {
            '"' if field.is_empty() && !was_quoted => {
                quoted = true;
                was_quoted = true;
                quote_line = line;
            }
            c if c == delimiter => {
                row.push(std::mem::take(&mut field));
                was_quoted = false;
            }
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                line += 1;
                end_row(&mut row, &mut field, &mut was_quoted);
            }
            '\n' => {
                line += 1;
                end_row(&mut row, &mut field, &mut was_quoted);
            }
            _ => field.push(c),
        }
    }
    if quoted {
        return Err(AppError::Invalid(format!("第 {quote_line} 行有一个引号没有配对的结束引号，文件可能不完整")));
    }
    if !field.is_empty() || !row.is_empty() || was_quoted {
        end_row(&mut row, &mut field, &mut was_quoted);
    }
    Ok(rows)
}

struct Parsed {
    delimiter: char,
    encoding: String,
    headers: Vec<String>,
    rows: Vec<Vec<String>>,
}

fn load_csv(path: &str, opts: &CsvOptions) -> AppResult<Parsed> {
    let size = std::fs::metadata(path).map_err(|e| AppError::Invalid(format!("无法读取文件：{e}")))?.len();
    if size > MAX_IMPORT_BYTES {
        return Err(AppError::Invalid(format!("文件有 {} MB，超过导入上限 {} MB，请拆分后再导入", size / 1024 / 1024, MAX_IMPORT_BYTES / 1024 / 1024)));
    }
    let bytes = std::fs::read(path).map_err(|e| AppError::Invalid(format!("无法读取文件：{e}")))?;
    let (text, encoding) = decode(&bytes, opts.encoding.as_deref())?;
    drop(bytes);
    let delimiter = match opts.delimiter.as_deref() {
        Some("\\t") | Some("tab") => '\t',
        Some(d) if d.chars().count() == 1 => d.chars().next().unwrap_or(','),
        Some(d) if !d.is_empty() => return Err(AppError::Invalid(format!("分隔符只能是一个字符：{d}"))),
        _ => detect_delimiter(&text),
    };
    let mut rows = parse_csv(&text, delimiter)?;
    if rows.is_empty() {
        return Err(AppError::Invalid("文件是空的".into()));
    }
    let width = rows.iter().map(Vec::len).max().unwrap_or(0);
    let headers = if opts.header {
        let mut h = rows.remove(0);
        for (i, name) in h.iter_mut().enumerate() {
            *name = name.trim().to_string();
            if name.is_empty() {
                *name = format!("第 {} 列", i + 1);
            }
        }
        (h.len()..width).for_each(|i| h.push(format!("第 {} 列", i + 1)));
        h
    } else {
        (0..width).map(|i| format!("第 {} 列", i + 1)).collect()
    };
    Ok(Parsed { delimiter, encoding, headers, rows })
}

pub fn csv_preview(path: &str, opts: &CsvOptions) -> AppResult<CsvPreview> {
    let p = load_csv(path, opts)?;
    Ok(CsvPreview {
        delimiter: if p.delimiter == '\t' { "\\t".into() } else { p.delimiter.to_string() },
        encoding: p.encoding,
        total_rows: p.rows.len() as u64,
        rows: p.rows.into_iter().take(PREVIEW_ROWS).collect(),
        headers: p.headers,
    })
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportOptions {
    #[serde(flatten)]
    pub csv: CsvOptions,
    /// 文件里第 i 列写进表的哪一列；`null` = 不导入这一列
    pub mapping: Vec<Option<String>>,
    /// 空单元格当 NULL（否则当空字符串）
    #[serde(default = "yes")]
    pub empty_as_null: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportSummary {
    pub rows: u64,
    pub elapsed_ms: u64,
}

/// 把数据行拼成若干条多行 INSERT；返回 (语句, 这条语句覆盖的数据行范围 从 1 开始)
pub fn build_inserts(
    d: &dyn Dialect,
    target: &str,
    cols: &[super::ColumnInfo],
    mapping: &[Option<String>],
    rows: &[Vec<String>],
    empty_as_null: bool,
    batch: usize,
) -> AppResult<Vec<(String, (usize, usize))>> {
    // (文件里的列号, 表里的列名, 是否数字列)
    let mut used: Vec<(usize, &str, bool)> = Vec::new();
    for (i, m) in mapping.iter().enumerate() {
        let Some(name) = m.as_deref().filter(|n| !n.is_empty()) else { continue };
        let c = cols.iter().find(|c| c.name == name).ok_or_else(|| AppError::Invalid(format!("表里没有列 {name}")))?;
        if used.iter().any(|u| u.1 == name) {
            return Err(AppError::Invalid(format!("表的列 {name} 被对应了两次")));
        }
        used.push((i, name, d.is_numeric_type(&c.type_name)));
    }
    if used.is_empty() {
        return Err(AppError::Invalid("至少要选一列导入".into()));
    }
    let head = format!("INSERT INTO {target} ({}) VALUES ", used.iter().map(|u| d.quote_ident(u.1)).collect::<Vec<_>>().join(", "));
    let mut out = Vec::new();
    for (bi, chunk) in rows.chunks(batch.max(1)).enumerate() {
        let mut sql = head.clone();
        for (ri, row) in chunk.iter().enumerate() {
            let line = bi * batch.max(1) + ri + 1;
            if row.len() > mapping.len() {
                return Err(AppError::Invalid(format!("第 {line} 行数据有 {} 列，比表头多（{} 列）。可能是分隔符或引号不对", row.len(), mapping.len())));
            }
            if ri > 0 {
                sql.push_str(", ");
            }
            sql.push('(');
            for (k, (i, _, numeric)) in used.iter().enumerate() {
                if k > 0 {
                    sql.push_str(", ");
                }
                // 这一行比表头短：缺的列当空
                let v = row.get(*i).map(String::as_str).unwrap_or("");
                if v.is_empty() && (empty_as_null || *numeric) {
                    sql.push_str("NULL");
                } else {
                    sql.push_str(&edit::literal(d, &J::String(v.to_string()), *numeric)?);
                }
            }
            sql.push(')');
        }
        let first = bi * batch.max(1) + 1;
        out.push((sql, (first, first + chunk.len() - 1)));
    }
    Ok(out)
}

impl DbManager {
    /// 把 CSV 导入一张表。生产连接需 `confirmed`。`progress` 回调已导入的行数。
    #[allow(clippy::too_many_arguments)]
    pub async fn import_csv(
        &self,
        conn_id: String,
        schema: String,
        table: String,
        path: String,
        opts: ImportOptions,
        confirmed: bool,
        cancel: &AtomicBool,
        progress: &(dyn Fn(u64) + Send + Sync),
    ) -> AppResult<ImportSummary> {
        let started = Instant::now();
        let s = self.get(&conn_id)?;
        if s.read_only {
            return Err(AppError::Invalid("该连接是只读模式，不能导入数据（可在连接设置里关闭只读）".into()));
        }
        s.refuse_inside_user_tx("导入").await?;
        let parsed = {
            let (p, o) = (path.clone(), opts.csv.clone());
            tokio::task::spawn_blocking(move || load_csv(&p, &o)).await.map_err(|e| AppError::Internal(format!("读取文件失败：{e}")))??
        };
        if parsed.rows.is_empty() {
            return Err(AppError::Invalid("文件里没有数据行".into()));
        }
        if s.protected && !confirmed {
            return Err(AppError::NeedsConfirm(format!("生产环境：将向 {schema}.{table} 导入 {} 行", parsed.rows.len())));
        }
        let d = s.driver.dialect();
        let cols = meta(s.driver.columns(&schema, &table)).await?;
        if cols.is_empty() {
            return Err(AppError::NotFound(format!("表 {schema}.{table} 不存在或没有列")));
        }
        let statements = build_inserts(d, &d.qualified(&schema, &table), &cols, &opts.mapping, &parsed.rows, opts.empty_as_null, IMPORT_BATCH)?;
        let tx = Flavor::of(&s.driver).tx();
        let _gate = s.gate.write().await;
        if let Some((begin, _, _)) = tx {
            edit::run(&s, begin, &schema).await.map_err(|e| AppError::Sql(format!("无法开始事务，没有导入任何数据：{e}")))?;
        }
        let mut done = 0u64;
        let mut failure: Option<String> = None;
        for (sql, (a, b)) in &statements {
            if cancel.load(Ordering::Relaxed) {
                failure = Some("已取消".into());
                break;
            }
            if let Err(e) = edit::run(&s, sql, &schema).await {
                failure = Some(format!("第 {a}–{b} 行数据导入失败：{e}"));
                break;
            }
            done = *b as u64;
            progress(done);
        }
        if let Some(reason) = failure {
            let tail = match tx {
                Some((_, _, rollback)) => match tokio::time::timeout(Duration::from_secs(15), s.driver.execute(rollback, Some(&schema), 1)).await {
                    Ok(Ok(_)) => "已全部回滚，表里的数据没有变化。".to_string(),
                    _ => "回滚命令没有发送成功（连接可能已断开，断开后服务端会自动回滚）。请重新连接后核对数据。".to_string(),
                },
                None if done == 0 => "没有导入任何数据。".to_string(),
                None => format!("这个库没有事务，前 {done} 行已经导入，不会撤销。"),
            };
            return Err(if reason == "已取消" && (tx.is_some() || done == 0) { AppError::Cancelled } else { AppError::Sql(format!("{reason}\n{tail}")) });
        }
        if let Some((_, commit, rollback)) = tx
            && let Err(e) = edit::run(&s, commit, &schema).await
        {
            let _ = tokio::time::timeout(Duration::from_secs(15), s.driver.execute(rollback, Some(&schema), 1)).await;
            return Err(AppError::Sql(format!("提交事务失败，数据没有导入：{e}")));
        }
        Ok(ImportSummary { rows: done, elapsed_ms: started.elapsed().as_millis() as u64 })
    }
}

#[cfg(test)]
mod tests {
    use super::super::{BacktickDialect, ColumnInfo};
    use super::*;
    use serde_json::json;
    use std::io::Read;

    const D: BacktickDialect = BacktickDialect { numeric_prefixes: &["int", "decimal"] };

    fn cols() -> Vec<Column> {
        vec![
            Column { name: "id".into(), type_name: "int".into(), numeric: true },
            Column { name: "na,me".into(), type_name: "varchar".into(), numeric: false },
            Column { name: "amount".into(), type_name: "decimal".into(), numeric: true },
            Column { name: "raw".into(), type_name: "blob".into(), numeric: false },
        ]
    }
    fn rows() -> Vec<Vec<J>> {
        vec![
            vec![json!(1), json!("plain"), json!("3.50"), json!({"$hex": "dead"})],
            vec![json!(2), json!("he said \"hi\", ok\nline2"), J::Null, J::Null],
            vec![json!("3"), json!(" 中文 <&> it's "), json!("12345678901234567890.12"), json!([1, "a"])],
        ]
    }
    fn export(format: Format, bom: bool, ddl: Option<&str>) -> (tempfile::TempDir, PathBuf, u64, Option<String>) {
        let dir = tempfile::tempdir().unwrap();
        let ext = match format {
            Format::Csv => "csv",
            Format::Xlsx => "xlsx",
            Format::Sql => "sql",
        };
        let dest = dir.path().join(format!("out.{ext}"));
        let opts = ExportOptions { format, bom, include_ddl: ddl.is_some() };
        let mut w = Writer::begin(&dest, &opts, &cols(), "my t", &D, ddl).unwrap();
        assert!(!dest.exists(), "写完之前不应出现目标文件");
        for r in rows() {
            w.row(&D, &r).unwrap();
        }
        let (n, bytes, note) = w.finish().unwrap();
        assert_eq!(n, 3);
        assert!(dest.exists() && bytes > 0);
        assert!(!dir.path().join(format!("out.{ext}.qimen-part")).exists(), "临时文件应已改名");
        (dir, dest, bytes, note)
    }

    #[test]
    fn csv_export_round_trips_through_the_parser() {
        let (_d, path, _, _) = export(Format::Csv, true, None);
        let bytes = std::fs::read(&path).unwrap();
        assert!(bytes.starts_with(b"\xEF\xBB\xBF"));
        let (text, enc) = decode(&bytes, None).unwrap();
        assert_eq!(enc, "UTF-8");
        assert!(!text.starts_with('\u{feff}'), "BOM 不应留在内容里");
        let parsed = parse_csv(&text, ',').unwrap();
        assert_eq!(
            parsed,
            vec![
                vec!["id", "na,me", "amount", "raw"],
                vec!["1", "plain", "3.50", "0xdead"],
                vec!["2", "he said \"hi\", ok\nline2", "", ""],
                vec!["3", " 中文 <&> it's ", "12345678901234567890.12", "[1,\"a\"]"],
            ]
        );
        // 不带 BOM
        let (_d, path, _, _) = export(Format::Csv, false, None);
        assert!(std::fs::read(&path).unwrap().starts_with(b"id,"));
    }

    #[test]
    fn sql_export_quotes_by_dialect() {
        let (_d, path, _, _) = export(Format::Sql, false, Some("CREATE TABLE `my t` (id int);"));
        let text = std::fs::read_to_string(&path).unwrap();
        let lines: Vec<&str> = text.lines().filter(|l| !l.is_empty()).collect();
        assert_eq!(lines[0], "-- 由 Qimen 导出：my t");
        assert_eq!(lines[1], "CREATE TABLE `my t` (id int);");
        assert_eq!(lines[2], "INSERT INTO `my t` (`id`, `na,me`, `amount`, `raw`) VALUES (1, 'plain', 3.50, X'dead');");
        assert_eq!(lines[3], "INSERT INTO `my t` (`id`, `na,me`, `amount`, `raw`) VALUES (2, 'he said \"hi\", ok");
        assert_eq!(lines[4], "line2', NULL, NULL);");
        // 大数保持原样不丢精度；数组按 JSON 文本
        assert_eq!(lines[5], "INSERT INTO `my t` (`id`, `na,me`, `amount`, `raw`) VALUES (3, ' 中文 <&> it\\'s ', 12345678901234567890.12, '[1,\"a\"]');");
    }

    #[test]
    fn xlsx_export_is_a_valid_package() {
        let (_d, path, _, note) = export(Format::Xlsx, false, None);
        assert!(note.is_none());
        // 需要拿真实的 Excel / Numbers 打开核对时：QIMEN_KEEP_XLSX=/某处/out.xlsx cargo test xlsx_export
        if let Ok(keep) = std::env::var("QIMEN_KEEP_XLSX") {
            std::fs::copy(&path, keep).unwrap();
        }
        let mut zip = zip::ZipArchive::new(File::open(&path).unwrap()).unwrap();
        let mut names: Vec<String> = (0..zip.len()).map(|i| zip.by_index(i).unwrap().name().unwrap().to_string()).collect();
        names.sort();
        assert_eq!(names, ["[Content_Types].xml", "_rels/.rels", "xl/_rels/workbook.xml.rels", "xl/styles.xml", "xl/workbook.xml", "xl/worksheets/sheet1.xml"]);
        let mut read = |name: &str| {
            let mut s = String::new();
            zip.by_name(name).unwrap().read_to_string(&mut s).unwrap();
            s
        };
        assert!(read("xl/workbook.xml").contains(r#"<sheet name="my t" sheetId="1" r:id="rId1"/>"#));
        let sheet = read("xl/worksheets/sheet1.xml");
        assert!(sheet.ends_with("</sheetData></worksheet>"));
        // 表头加粗；列名里的逗号原样
        assert!(sheet.contains(r#"<c r="B1" s="1" t="inlineStr"><is><t xml:space="preserve">na,me</t></is></c>"#), "{sheet}");
        // 数字是数字，文本是文本，二进制是 0x 文本
        assert!(sheet.contains(r#"<row r="2"><c r="A2"><v>1</v></c><c r="B2" t="inlineStr"><is><t xml:space="preserve">plain</t></is></c><c r="C2"><v>3.50</v></c><c r="D2" t="inlineStr"><is><t xml:space="preserve">0xdead</t></is></c></row>"#), "{sheet}");
        // NULL 不写单元格；特殊字符转义、换行保留
        assert!(sheet.contains("<row r=\"3\"><c r=\"A3\"><v>2</v></c><c r=\"B3\" t=\"inlineStr\"><is><t xml:space=\"preserve\">he said &quot;hi&quot;, ok\nline2</t></is></c></row>"), "{sheet}");
        // 超过 15 位有效数字的数保留成文本（Excel 的数字会丢精度）
        assert!(sheet.contains(r#"<c r="C4" t="inlineStr"><is><t xml:space="preserve">12345678901234567890.12</t></is></c>"#), "{sheet}");
        assert!(sheet.contains("中文 &lt;&amp;&gt; it's"), "{sheet}");
        // 每份 XML 都是良构的：标签成对
        for name in names {
            let x = read(&name);
            let opens = x.matches('<').count();
            assert_eq!(opens, x.matches('>').count(), "{name}");
        }
    }

    #[test]
    fn xlsx_helpers() {
        assert_eq!([0, 25, 26, 27, 51, 52, 701, 702, 16383].map(col_letters), ["A", "Z", "AA", "AB", "AZ", "BA", "ZZ", "AAA", "XFD"]);
        assert_eq!(xlsx_number(&json!(12), false).as_deref(), Some("12"));
        assert_eq!(xlsx_number(&json!("12"), false), None, "文本列里的数字保持文本（如手机号、邮编）");
        assert_eq!(xlsx_number(&json!("0012"), true).as_deref(), Some("0012"));
        assert_eq!(xlsx_number(&json!("123456789012345"), true).as_deref(), Some("123456789012345"));
        assert_eq!(xlsx_number(&json!("1234567890123456"), true), None);
        assert_eq!(xlsx_number(&json!("abc"), true), None);
        let mut s = String::new();
        xml_escape("a\u{0}b\u{b}c\td", &mut s);
        assert_eq!(s, "abc\td");
        // 超长单元格截断并提醒
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("big.xlsx");
        let c = vec![Column { name: "t".into(), type_name: "text".into(), numeric: false }];
        let mut w = Writer::begin(&dest, &ExportOptions { format: Format::Xlsx, bom: false, include_ddl: false }, &c, "s", &D, None).unwrap();
        w.row(&D, &[json!("字".repeat(XLSX_MAX_CELL + 5))]).unwrap();
        let (_, _, note) = w.finish().unwrap();
        assert!(note.unwrap().contains("1 个单元格"));
    }

    #[tokio::test]
    async fn failed_export_leaves_no_files() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("x.csv");
        let d2 = dest.clone();
        let r = guarded(&dest, async move {
            let mut w = Writer::begin(&d2, &ExportOptions { format: Format::Csv, bom: false, include_ddl: false }, &cols(), "t", &D, None)?;
            w.row(&D, &rows()[0])?;
            Err::<(u64, u64, Option<String>), _>(AppError::Cancelled)
        })
        .await;
        assert!(matches!(r, Err(AppError::Cancelled)));
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0, "取消后不应留下任何文件");
        // 目标文件夹不存在：报错说得清
        let e = Writer::begin(&dir.path().join("nope/x.csv"), &ExportOptions { format: Format::Csv, bom: false, include_ddl: false }, &cols(), "t", &D, None).err().unwrap();
        assert!(e.to_string().contains("无法写入"), "{e}");
    }

    #[test]
    fn csv_parser_handles_the_awkward_cases() {
        let p = |s: &str| parse_csv(s, ',').unwrap();
        assert_eq!(p("a,b\r\n1,2\r\n"), [["a", "b"], ["1", "2"]]);
        assert_eq!(p("a,b\n1,2"), [["a", "b"], ["1", "2"]], "最后一行没有换行");
        assert_eq!(p("a\rb\r"), [["a"], ["b"]], "老 Mac 的 \\r 换行");
        assert_eq!(p("\"x,y\",\"he said \"\"hi\"\"\",\"l1\nl2\""), [["x,y", "he said \"hi\"", "l1\nl2"]]);
        assert_eq!(p("a,,c\n,,\n"), vec![vec!["a", "", "c"], vec!["", "", ""]], "空字段保留");
        assert_eq!(p("a\n\n\nb\n"), [["a"], ["b"]], "空行跳过");
        assert_eq!(p("\"\"\n"), [[""]], "带引号的空字段算一行");
        assert_eq!(p("a,b,\n"), [["a", "b", ""]], "行尾的分隔符表示还有一个空字段");
        assert_eq!(parse_csv("a\tb c\t\"d\te\"", '\t').unwrap(), [["a", "b c", "d\te"]]);
        // 字段中间的引号按普通字符处理
        assert_eq!(p("5\" disk,x"), [["5\" disk", "x"]]);
        assert!(p("").is_empty());
        let e = parse_csv("a,b\n1,\"oops\n2,3\n", ',').unwrap_err();
        assert!(e.to_string().contains("第 2 行") && e.to_string().contains("引号"), "{e}");
    }

    #[test]
    fn detects_encoding_and_delimiter() {
        assert_eq!(decode("名称,a".as_bytes(), None).unwrap(), ("名称,a".to_string(), "UTF-8".to_string()));
        let (gbk, _, _) = encoding_rs::GBK.encode("名称,值");
        assert_eq!(decode(&gbk, None).unwrap(), ("名称,值".to_string(), "GBK".to_string()));
        let utf16: Vec<u8> = [0xFF, 0xFE].into_iter().chain("名,b".encode_utf16().flat_map(u16::to_le_bytes)).collect();
        assert_eq!(decode(&utf16, None).unwrap(), ("名,b".to_string(), "UTF-16LE".to_string()));
        assert_eq!(decode(&gbk, Some("gbk")).unwrap().0, "名称,值");
        assert!(decode(b"x", Some("no-such")).is_err());
        assert_eq!(detect_delimiter("a;b;c\n1,2;3"), ';');
        assert_eq!(detect_delimiter("a\tb\n"), '\t');
        assert_eq!(detect_delimiter("\"a;b;c\",d\n"), ',', "引号里的不算");
        assert_eq!(detect_delimiter("single\n"), ',');
    }

    #[test]
    fn preview_reads_headers_and_counts() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("in.csv");
        std::fs::write(&f, "\u{feff}id; name ;\n1;甲;x\n2;乙\n").unwrap();
        let p = csv_preview(f.to_str().unwrap(), &CsvOptions { header: true, ..Default::default() }).unwrap();
        assert_eq!((p.delimiter.as_str(), p.encoding.as_str(), p.total_rows), (";", "UTF-8", 2));
        assert_eq!(p.headers, ["id", "name", "第 3 列"], "列名去空白；空列名给个名字");
        assert_eq!(p.rows, vec![vec!["1", "甲", "x"], vec!["2", "乙"]]);
        let p = csv_preview(f.to_str().unwrap(), &CsvOptions { header: false, delimiter: Some(";".into()), ..Default::default() }).unwrap();
        assert_eq!((p.headers.len(), p.total_rows), (3, 3));
        assert!(csv_preview(dir.path().join("none.csv").to_str().unwrap(), &CsvOptions::default()).is_err());
        std::fs::write(&f, "").unwrap();
        assert!(csv_preview(f.to_str().unwrap(), &CsvOptions::default()).unwrap_err().to_string().contains("空的"));
    }

    #[test]
    fn builds_batched_inserts() {
        let c = |n: &str, t: &str| ColumnInfo { name: n.into(), type_name: t.into(), nullable: true, default: None, key: None, extra: None, comment: None };
        let table = [c("id", "int"), c("name", "varchar(8)"), c("note", "text")];
        let mapping = [Some("id".to_string()), None, Some("name".to_string())];
        let rows: Vec<Vec<String>> = [["1", "skip", "o'k"], ["x", "skip", ""], ["", "skip", "c"]].iter().map(|r| r.iter().map(|s| s.to_string()).collect()).collect();
        let v = build_inserts(&D, "`s`.`t`", &table, &mapping, &rows, true, 2).unwrap();
        assert_eq!(v.len(), 2);
        // 数字列：纯数字不加引号，非数字加引号交给服务端报错；空 → NULL
        assert_eq!(v[0], ("INSERT INTO `s`.`t` (`id`, `name`) VALUES (1, 'o\\'k'), ('x', NULL)".to_string(), (1, 2)));
        assert_eq!(v[1], ("INSERT INTO `s`.`t` (`id`, `name`) VALUES (NULL, 'c')".to_string(), (3, 3)));
        // 空当空字符串：文本列是 ''，数字列仍是 NULL（空字符串不是数字）
        let v = build_inserts(&D, "t", &table, &mapping, &rows[1..], false, 10).unwrap();
        assert_eq!(v[0].0, "INSERT INTO t (`id`, `name`) VALUES ('x', ''), (NULL, 'c')");
        // 行比表头短：缺的列当空；比表头长：报错并指出行号
        let short = vec![vec!["7".to_string()]];
        assert_eq!(build_inserts(&D, "t", &table, &mapping, &short, true, 10).unwrap()[0].0, "INSERT INTO t (`id`, `name`) VALUES (7, NULL)");
        let long = vec![vec!["1".into(), "a".into(), "b".into()], vec!["1".into(), "a".into(), "b".into(), "extra".to_string()]];
        let e = build_inserts(&D, "t", &table, &mapping, &long, true, 10).unwrap_err();
        assert!(e.to_string().contains("第 2 行"), "{e}");
        // 映射错误
        assert!(build_inserts(&D, "t", &table, &[None, None, None], &rows, true, 10).is_err());
        assert!(build_inserts(&D, "t", &table, &[Some("nope".into())], &rows, true, 10).is_err());
        assert!(build_inserts(&D, "t", &table, &[Some("id".into()), Some("id".into())], &rows, true, 10).is_err());
    }
}
