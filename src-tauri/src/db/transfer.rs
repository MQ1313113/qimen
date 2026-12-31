//! 导出（CSV / Excel / SQL）与导入 CSV。
//!
//! 导出：
//! - 整表导出边读边写文件，内存里只有一批（[`PAGE`] 行）。
//!   有单列主键 / 唯一键且用户没指定排序时用「键集翻页」（`WHERE 键 > 上一页最后一行 ORDER BY 键`）：
//!   大表不会越翻越慢，导出期间有写入也不会重复或漏掉已有的行，页与页之间别的语句还能用这条连接。
//!   别的情况（没有这样的键、指定了排序）是一条 SELECT 从头读到尾——不能用 LIMIT / OFFSET 一页一页读：
//!   各页是各查各的，没有 ORDER BY 时服务器不保证两次扫描的顺序一样，有 ORDER BY 时同值的行先后也不定，
//!   页与页之间会重复、会漏行。只有 SQLite 还是 OFFSET 翻页（本地文件，没有流式读；它按 rowid 顺序扫，是稳定的）。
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
const IMPORT_BATCH: usize = 1000;
/// 一批 INSERT 的 SQL 最多多大（字节）。行宽大时按这个提前断开：MySQL 老版本的 max_allowed_packet 默认只有 4MB
const IMPORT_BATCH_BYTES: usize = 1024 * 1024;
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

fn csv_field(s: &str, delimiter: char, out: &mut String) {
    let bytes = s.as_bytes();
    let ascii_delim = delimiter.is_ascii();
    let d = delimiter as u32 as u8;
    let mut needs = s.starts_with(' ') || s.ends_with(' ');
    if !needs {
        if ascii_delim {
            needs = bytes.iter().any(|&c| c == d || c == b'"' || c == b'\n' || c == b'\r');
        } else {
            needs = s.contains(delimiter) || s.contains('"') || s.contains('\n') || s.contains('\r');
        }
    }
    if !needs {
        out.push_str(s);
        return;
    }
    out.reserve(s.len() + 2);
    out.push('"');
    let mut start = 0;
    for (i, &c) in bytes.iter().enumerate() {
        if c == b'"' {
            out.push_str(&s[start..i]);
            out.push_str("\"\"");
            start = i + 1;
        }
    }
    out.push_str(&s[start..]);
    out.push('"');
}

/// XML 文本转义；XML 1.0 不允许的控制字符直接去掉（留着 Excel 会说文件损坏）
fn xml_escape(s: &str, out: &mut String) {
    // 绝大多数格子都只是普通文字：先扫一遍看要不要换，不用就整段抄过去
    let plain = !s.as_bytes().iter().any(|&c| c == b'&' || c == b'<' || c == b'>' || c == b'"' || (c < 0x20 && c != b'\t' && c != b'\n' && c != b'\r'))
        && !s.contains('\u{FFFE}')
        && !s.contains('\u{FFFF}');
    if plain {
        out.push_str(s);
        return;
    }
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

/// MySQL 的会话开着 NO_BACKSLASH_ESCAPES 时，导出的 SQL 文件开头的那一句。文件里的字符串不照这个会话的规矩写：
/// 服务器给的建表语句不管会话是什么模式都是照「反斜杠是转义」写的，数据跟它一致，再由这一句把导入的会话调成这种读法
/// （和 mysqldump 在文件开头换 sql_mode 是一个道理；这里只去掉这一项，别的照导入的会话原来的）。
/// 照这个会话的规矩写的话，文件换一台普通的服务器导入时 `C:\temp` 就成了「C: 制表符 emp」，以反斜杠结尾的值还会把后面的吞进去
const MYSQL_FILE_HEAD: &str = "-- 导出时这个会话开着 NO_BACKSLASH_ESCAPES。文件里的字符串是照 MySQL 默认的规矩写的（反斜杠是转义）；\n-- 下面这一句让导入的会话也照这个读法来，文件末尾再放回去。请整个文件一起执行（「运行 SQL 文件」或 mysql 命令行），不要只拷其中几行\nSET @QIMEN_OLD_SQL_MODE = @@SQL_MODE, SQL_MODE = TRIM(BOTH ',' FROM REPLACE(CONCAT(',', @@SQL_MODE, ','), ',NO_BACKSLASH_ESCAPES,', ','));";
const MYSQL_FILE_TAIL: &str = "SET SQL_MODE = @QIMEN_OLD_SQL_MODE;";

enum Sink {
    Csv(BufWriter<File>),
    /// `prefix` = `INSERT INTO 表 (列…) VALUES `，每行只拼后面的括号，不再每行 format! 一遍
    Sql { w: BufWriter<File>, prefix: String, restore_mode: bool, files: bool },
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
    /// XLSX 每一列的列号（A、B…）：开始写之前算好，每格不再重算
    letters: Vec<String>,
    /// 临时文本（数字、JSON）
    scratch: String,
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
                if dialect.no_backslash() {
                    writeln!(w, "{MYSQL_FILE_HEAD}")?;
                }
                if let Some(d) = ddl {
                    writeln!(w, "\n{};\n", d.trim().trim_end_matches(';'))?;
                }
                let cols = columns.iter().map(|c| dialect.quote_ident(&c.name)).collect::<Vec<_>>().join(", ");
                let prefix = format!("INSERT INTO {} ({cols}) VALUES (", dialect.quote_ident(sheet));
                Sink::Sql { w, prefix, restore_mode: dialect.no_backslash(), files: dialect.for_files().is_some() }
            }
            Format::Xlsx => {
                let mut zip = zip::ZipWriter::new(w);
                // 压缩级别用最快的（1）而不是默认的 6：几十万行的表，格子拼 XML 花的时间比压缩少，
                // 级别 6 要好几秒、级别 1 快两三倍，文件只大一点
                let o = zip::write::SimpleFileOptions::default().compression_level(Some(1));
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
                    buf.push_str(r#"<c r=""#);
                    buf.push_str(&col_letters(i));
                    buf.push_str(r#"1" s="1" t="inlineStr"><is><t xml:space="preserve">"#);
                    xml_escape(&c.name, &mut buf);
                    buf.push_str("</t></is></c>");
                }
                buf.push_str("</row>");
                zip.write_all(buf.as_bytes())?;
                Sink::Xlsx { zip: Box::new(zip), truncated: 0 }
            }
        };
        let letters = (0..columns.len()).map(col_letters).collect();
        buf.clear();
        Ok(Self { sink, part, dest: dest.to_path_buf(), rows: 0, numeric, buf, letters, scratch: String::new() })
    }

    fn row(&mut self, dialect: &dyn Dialect, row: &[J]) -> AppResult<()> {
        self.rows += 1;
        let mut buf = std::mem::take(&mut self.buf);
        buf.clear();
        let r = self.write_row(dialect, row, &mut buf);
        self.buf = buf;
        r
    }

    fn write_row(&mut self, dialect: &dyn Dialect, row: &[J], buf: &mut String) -> AppResult<()> {
        use std::fmt::Write as _;
        let numeric = &self.numeric;
        let scratch = &mut self.scratch;
        match &mut self.sink {
            Sink::Csv(w) => {
                for (i, v) in row.iter().enumerate() {
                    if i > 0 {
                        buf.push(',');
                    }
                    match v {
                        J::Null => {}
                        J::String(s) => csv_field(s, ',', buf),
                        J::Bool(b) => buf.push_str(if *b { "true" } else { "false" }),
                        J::Number(n) => {
                            let _ = write!(buf, "{n}");
                        }
                        J::Object(o) if o.len() == 1 && o.get("$hex").is_some_and(|h| h.is_string()) => {
                            buf.push_str("0x");
                            buf.push_str(o["$hex"].as_str().unwrap_or_default());
                        }
                        other => {
                            scratch.clear();
                            let _ = write!(scratch, "{other}");
                            csv_field(scratch, ',', buf);
                        }
                    }
                }
                buf.push_str("\r\n");
                w.write_all(buf.as_bytes())?;
            }
            Sink::Sql { w, prefix, files, .. } => {
                // 文件里的字面量：MySQL 一律照默认的规矩写（见 MYSQL_FILE_HEAD）
                let files_dialect;
                let dialect: &dyn Dialect = if *files {
                    files_dialect = dialect.for_files();
                    files_dialect.as_ref().map(|d| d as &dyn Dialect).unwrap_or(dialect)
                } else {
                    dialect
                };
                buf.push_str(prefix);
                for (i, v) in row.iter().enumerate() {
                    if i > 0 {
                        buf.push_str(", ");
                    }
                    let is_num = numeric.get(i).copied().unwrap_or(false);
                    if edit::write_literal(buf, dialect, v, is_num).is_err() {
                        // 数组 / 对象（ClickHouse）：按 JSON 文本写成字符串
                        scratch.clear();
                        let _ = write!(scratch, "{v}");
                        dialect.quote_str_into(scratch, buf);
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
                buf.push_str("<row r=\"");
                let _ = write!(buf, "{r}\">");
                for (i, v) in row.iter().enumerate() {
                    if v.is_null() {
                        continue;
                    }
                    let letter = self.letters.get(i).map(String::as_str).unwrap_or("");
                    if let Some(n) = xlsx_number(v, numeric.get(i).copied().unwrap_or(false)) {
                        buf.push_str("<c r=\"");
                        buf.push_str(letter);
                        let _ = write!(buf, "{r}\"><v>{n}</v></c>");
                    } else if let J::Bool(b) = v {
                        buf.push_str("<c r=\"");
                        buf.push_str(letter);
                        buf.push_str("\" t=\"b\"><v>");
                        buf.push(if *b { '1' } else { '0' });
                        buf.push_str("</v></c>");
                    } else {
                        scratch.clear();
                        let text: &str = match v {
                            J::String(s) => s.as_str(),
                            J::Object(o) if o.len() == 1 && o.get("$hex").is_some_and(|h| h.is_string()) => {
                                scratch.push_str("0x");
                                scratch.push_str(o["$hex"].as_str().unwrap_or_default());
                                scratch.as_str()
                            }
                            other => {
                                let _ = write!(scratch, "{other}");
                                scratch.as_str()
                            }
                        };
                        buf.push_str("<c r=\"");
                        buf.push_str(letter);
                        let _ = write!(buf, "{r}\" t=\"inlineStr\"><is><t xml:space=\"preserve\">");
                        if text.len() > XLSX_MAX_CELL && text.chars().count() > XLSX_MAX_CELL {
                            let cut: String = text.chars().take(XLSX_MAX_CELL).collect();
                            *truncated += 1;
                            xml_escape(&cut, buf);
                        } else {
                            xml_escape(text, buf);
                        }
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
            Sink::Sql { mut w, restore_mode, .. } => {
                if restore_mode {
                    writeln!(w, "{MYSQL_FILE_TAIL}")?;
                }
                w.flush()?
            }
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
    #[cfg(test)]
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
        self.export_table_with(conn_id, schema, table, sort, filters, path, opts, cancel, progress, &|| {}).await
    }

    /// 同 [`Self::export_table`]。`holds`：这次是一条 SELECT 从头读到尾的（读完之前这条连接上别的语句都要等）时，开始读之前调一次
    #[allow(clippy::too_many_arguments)]
    pub async fn export_table_with(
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
        holds: &(dyn Fn() + Send + Sync),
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
            // 没有能拿来翻页的键、或者用户指定了排序：一条 SELECT 从头读到尾（为什么不分页见文件开头）。
            // PostgreSQL 上用户自己开的事务还没结束时不这么读：中途取消要请服务器中断查询，那会把用户的事务一起作废
            let whole = key.is_none() && s.driver.can_stream() && !(matches!(s.driver, super::Driver::Pg(_)) && s.driver.open_tx().await == Some(true));
            if whole {
                holds();
                let base = if where_sql.is_empty() { from.clone() } else { format!("{from} WHERE ({where_sql})") };
                let sql = d.order_sql(&base, sort.as_ref());
                let mut writer: Option<Writer> = None;
                {
                    let _gate = s.gate.read().await;
                    s.driver
                        .stream_rows(&sql, Some(&schema), PAGE, &mut |columns, rows| {
                            cancelled(cancel)?;
                            if writer.is_none() {
                                writer = Some(Writer::begin(&dest, &opts, columns, &table, d, ddl.as_deref())?);
                            }
                            let w = writer.as_mut().expect("上面刚创建");
                            for row in &rows {
                                w.row(d, row)?;
                            }
                            progress(w.rows);
                            Ok(())
                        })
                        .await?;
                }
                cancelled(cancel)?;
                // 一行都没有：表头照表的列写
                let w = match writer {
                    Some(w) => w,
                    None => {
                        let columns: Vec<Column> = cols.iter().map(|c| Column { name: c.name.clone(), type_name: c.type_name.clone(), numeric: d.is_numeric_type(&c.type_name) }).collect();
                        Writer::begin(&dest, &opts, &columns, &table, d, ddl.as_deref())?
                    }
                };
                return w.finish();
            }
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
    /// 文件里有按这个编码解不出来的字节（预览里显示成 �）。这样的文件不让导入：换一个编码，或者先把文件修好
    pub garbled: bool,
}

/// 字节 → 文本：BOM 优先，其次合法的 UTF-8，否则按 GBK（GB18030）。
/// 第三项：有没有解不出来的字节（它们变成了 �）
fn decode(bytes: &[u8], forced: Option<&str>) -> AppResult<(String, String, bool)> {
    if let Some(name) = forced.map(str::trim).filter(|n| !n.is_empty()) {
        let enc = encoding_rs::Encoding::for_label(name.as_bytes()).ok_or_else(|| AppError::Invalid(format!("不支持的编码 {name}")))?;
        let (text, _, bad) = enc.decode(bytes);
        return Ok((text.into_owned(), name.to_string(), bad));
    }
    if let Some((enc, bom_len)) = encoding_rs::Encoding::for_bom(bytes) {
        let (text, bad) = enc.decode_without_bom_handling(&bytes[bom_len..]);
        return Ok((text.into_owned(), enc.name().to_string(), bad));
    }
    match std::str::from_utf8(bytes) {
        Ok(s) => Ok((s.to_string(), "UTF-8".into(), false)),
        Err(_) => {
            let (text, _, bad) = encoding_rs::GB18030.decode(bytes);
            Ok((text.into_owned(), "GBK".into(), bad))
        }
    }
}

/// 导入一个有解不出来的字节的文件时的拒绝
fn garbled_refusal(encoding: &str) -> AppError {
    AppError::Invalid(format!(
        "文件里有按「{encoding}」解不出来的字节（预览里显示成 � 的地方），照这样导进去就是乱码，所以没有导入。在上面换一个编码再试；换了都不对的话是文件本身坏了，要先修好"
    ))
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
#[cfg(test)]
pub fn parse_csv(text: &str, delimiter: char) -> AppResult<Vec<Vec<String>>> {
    Ok(parse_csv_lines(text, delimiter)?.0)
}

/// 同 [`parse_csv`]，另外给出空白行都在哪：每一项是「它后面那一行在结果里的下标」（末尾的空白行 = 结果的长度）
fn parse_csv_lines(text: &str, delimiter: char) -> AppResult<(Vec<Vec<String>>, Vec<usize>)> {
    if !delimiter.is_ascii() {
        // 罕见的分隔符：退回逐字符的写法
        return parse_csv_lines_chars(text, delimiter);
    }
    // 按字节扫：UTF-8 的多字节字符里不会出现 ASCII 的引号、分隔符和换行。按字段整段切片，不再一个字符一个字符地 push
    let delim = delimiter as u8;
    let bytes = text.as_bytes();
    let n = bytes.len();
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut blanks: Vec<usize> = Vec::new();
    let mut row: Vec<String> = Vec::new();
    let mut field = String::new();
    let mut line = 1usize;
    let mut was_quoted = false;
    let mut i = 0usize;
    let end_row = |row: &mut Vec<String>, field: &mut String, was_quoted: &mut bool, rows: &mut Vec<Vec<String>>, blanks: &mut Vec<usize>| {
        row.push(std::mem::take(field));
        let blank = row.len() == 1 && row[0].is_empty() && !*was_quoted;
        *was_quoted = false;
        let r = std::mem::take(row);
        if blank {
            blanks.push(rows.len());
        } else {
            rows.push(r);
        }
    };
    while i < n {
        field.clear();
        if bytes[i] == b'"' {
            // 引号字段：里面的 "" 是一个引号，引号里可以有分隔符和换行
            let quote_line = line;
            was_quoted = true;
            let inner_start = i + 1;
            let mut seg = inner_start;
            let mut j = seg;
            loop {
                let Some(off) = bytes[j..].iter().position(|&c| c == b'"') else {
                    return Err(AppError::Invalid(format!("第 {quote_line} 行有一个引号没有配对的结束引号，文件可能不完整")));
                };
                let q = j + off;
                if q + 1 < n && bytes[q + 1] == b'"' {
                    field.push_str(&text[seg..q]);
                    field.push('"');
                    seg = q + 2;
                    j = q + 2;
                } else {
                    field.push_str(&text[seg..q]);
                    if bytes[inner_start..q].contains(&b'\n') {
                        line += bytes[inner_start..q].iter().filter(|&&c| c == b'\n').count();
                    }
                    i = q + 1;
                    break;
                }
            }
        }
        // 普通字符（引号闭合之后剩下的、以及不以引号开头的字段）：引号在这里是普通字符
        let start = i;
        while i < n {
            let c = bytes[i];
            if c == delim || c == b'\r' || c == b'\n' {
                break;
            }
            i += 1;
        }
        if i > start {
            field.push_str(&text[start..i]);
        }
        if i >= n {
            break;
        }
        if bytes[i] == delim {
            row.push(std::mem::take(&mut field));
            was_quoted = false;
            i += 1;
        } else {
            if bytes[i] == b'\r' && i + 1 < n && bytes[i + 1] == b'\n' {
                i += 2;
            } else {
                i += 1;
            }
            line += 1;
            end_row(&mut row, &mut field, &mut was_quoted, &mut rows, &mut blanks);
        }
    }
    if !field.is_empty() || !row.is_empty() || was_quoted {
        end_row(&mut row, &mut field, &mut was_quoted, &mut rows, &mut blanks);
    }
    Ok((rows, blanks))
}

/// 分隔符不是 ASCII 字符时的逐字符版本（原来的写法）
fn parse_csv_lines_chars(text: &str, delimiter: char) -> AppResult<(Vec<Vec<String>>, Vec<usize>)> {
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut blanks: Vec<usize> = Vec::new();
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
        if blank {
            blanks.push(rows.len());
        } else {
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
    Ok((rows, blanks))
}

/// 只有一列的文件里，空行不是「分隔用的空行」，是一个空的值（导出一张只有一列的表，值是空的 / NULL 的那几行就是空行）：
/// 放回去。开头的和末尾的空行不算（文件最后多敲的回车）。原来一律跳过——导进去的行数比文件里的少，还对不上号
fn keep_blank_values(rows: Vec<Vec<String>>, blanks: &[usize]) -> Vec<Vec<String>> {
    if blanks.is_empty() || rows.iter().any(|r| r.len() != 1) {
        return rows;
    }
    let mut out = Vec::with_capacity(rows.len() + blanks.len());
    let mut next = blanks.iter().peekable();
    for (i, r) in rows.into_iter().enumerate() {
        // 排在这一行前面的空行（下标是从小到大的，轮到第 i 行时比它小的都已经取走了）
        while next.next_if(|&&at| at <= i).is_some() {
            if i > 0 {
                out.push(vec![String::new()]);
            }
        }
        out.push(r);
    }
    out
}

struct Parsed {
    delimiter: char,
    encoding: String,
    garbled: bool,
    headers: Vec<String>,
    rows: Vec<Vec<String>>,
}

fn load_csv(path: &str, opts: &CsvOptions) -> AppResult<Parsed> {
    let size = std::fs::metadata(path).map_err(|e| AppError::Invalid(format!("无法读取文件：{e}")))?.len();
    if size > MAX_IMPORT_BYTES {
        return Err(AppError::Invalid(format!("文件有 {} MB，超过导入上限 {} MB，请拆分后再导入", size / 1024 / 1024, MAX_IMPORT_BYTES / 1024 / 1024)));
    }
    let bytes = std::fs::read(path).map_err(|e| AppError::Invalid(format!("无法读取文件：{e}")))?;
    let (text, encoding, garbled) = decode(&bytes, opts.encoding.as_deref())?;
    drop(bytes);
    let delimiter = match opts.delimiter.as_deref() {
        Some("\\t") | Some("tab") => '\t',
        Some(d) if d.chars().count() == 1 => d.chars().next().unwrap_or(','),
        Some(d) if !d.is_empty() => return Err(AppError::Invalid(format!("分隔符只能是一个字符：{d}"))),
        _ => detect_delimiter(&text),
    };
    let (rows, blanks) = parse_csv_lines(&text, delimiter)?;
    let mut rows = keep_blank_values(rows, &blanks);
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
    Ok(Parsed { delimiter, encoding, garbled, headers, rows })
}

pub fn csv_preview(path: &str, opts: &CsvOptions) -> AppResult<CsvPreview> {
    let p = load_csv(path, opts)?;
    Ok(CsvPreview {
        delimiter: if p.delimiter == '\t' { "\\t".into() } else { p.delimiter.to_string() },
        encoding: p.encoding,
        total_rows: p.rows.len() as u64,
        rows: p.rows.into_iter().take(PREVIEW_ROWS).collect(),
        headers: p.headers,
        garbled: p.garbled,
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

/// 一条多行 INSERT 的开头（`INSERT INTO 表 (列…) VALUES `）和每一列怎么对应
struct InsertPlan<'a> {
    d: &'a dyn Dialect,
    head: String,
    /// (文件里的列号, 表里的列名, 是否数字列)
    used: Vec<(usize, &'a str, bool)>,
    width: usize,
    empty_as_null: bool,
}

impl<'a> InsertPlan<'a> {
    fn new(d: &'a dyn Dialect, target: &str, cols: &'a [super::ColumnInfo], mapping: &'a [Option<String>], empty_as_null: bool) -> AppResult<Self> {
        let mut used: Vec<(usize, &'a str, bool)> = Vec::new();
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
        Ok(Self { d, head, used, width: mapping.len(), empty_as_null })
    }

    /// 把一行拼到 `sql` 后面（`sep` = 不是这一批的第一行时先写 ", "）。`line` 是这一行在文件里的行号（从 1 开始，报错用）
    fn push_row(&self, sql: &mut String, row: &[String], sep: bool, line: usize) -> AppResult<()> {
        if row.len() > self.width {
            return Err(AppError::Invalid(format!("第 {line} 行数据有 {} 列，比表头多（{} 列）。可能是分隔符或引号不对", row.len(), self.width)));
        }
        if sep {
            sql.push_str(", ");
        }
        sql.push('(');
        for (k, (i, _, numeric)) in self.used.iter().enumerate() {
            if k > 0 {
                sql.push_str(", ");
            }
            // 这一行比表头短：缺的列当空
            let v = row.get(*i).map(String::as_str).unwrap_or("");
            if v.is_empty() && (self.empty_as_null || *numeric) {
                sql.push_str("NULL");
            } else if *numeric && edit::is_plain_number(v.trim()) {
                sql.push_str(v.trim());
            } else {
                self.d.quote_str_into(v, sql);
            }
        }
        sql.push(')');
        Ok(())
    }
}

/// 把数据行拼成若干条多行 INSERT；返回 (语句, 这条语句覆盖的数据行范围 从 1 开始)
#[cfg(test)]
pub fn build_inserts(
    d: &dyn Dialect,
    target: &str,
    cols: &[super::ColumnInfo],
    mapping: &[Option<String>],
    rows: &[Vec<String>],
    empty_as_null: bool,
    batch: usize,
) -> AppResult<Vec<(String, (usize, usize))>> {
    let plan = InsertPlan::new(d, target, cols, mapping, empty_as_null)?;
    let batch = batch.max(1);
    let mut out = Vec::new();
    for (bi, chunk) in rows.chunks(batch).enumerate() {
        let mut sql = plan.head.clone();
        for (ri, row) in chunk.iter().enumerate() {
            plan.push_row(&mut sql, row, ri > 0, bi * batch + ri + 1)?;
        }
        let first = bi * batch + 1;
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
        if parsed.garbled {
            return Err(garbled_refusal(&parsed.encoding));
        }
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
        // 一次只拼一批、执行完再拼下一批（原来先全部拼好放进内存，再一批一批发）
        let plan = InsertPlan::new(d, &d.qualified(&schema, &table), &cols, &opts.mapping, opts.empty_as_null)?;
        let tx = Flavor::of(&s.driver).tx();
        let _gate = s.gate.write().await;
        if let Some((begin, _, _)) = tx {
            edit::run(&s, begin, &schema).await.map_err(|e| AppError::Sql(format!("无法开始事务，没有导入任何数据：{e}")))?;
        }
        let total = parsed.rows.len();
        let mut start = 0usize;
        let mut done = 0u64;
        let mut failure: Option<String> = None;
        let mut sql = String::with_capacity(64 * 1024);
        // 第一批走平时那条路（核对 / 切换当前库）；之后这批连接一直拿着写锁，库不会变，不用每批再问一次
        let mut checked = false;
        while start < total {
            if cancel.load(Ordering::Relaxed) {
                failure = Some("已取消".into());
                break;
            }
            sql.clear();
            sql.push_str(&plan.head);
            let mut end = start;
            while end < total && end - start < IMPORT_BATCH {
                if end > start && sql.len() >= IMPORT_BATCH_BYTES {
                    break;
                }
                if let Err(e) = plan.push_row(&mut sql, &parsed.rows[end], end > start, end + 1) {
                    failure = Some(format!("第 {} 行数据导入失败：{e}", end + 1));
                    break;
                }
                end += 1;
            }
            if failure.is_some() {
                break;
            }
            let r = if checked { edit::run_in_current(&s, &sql).await } else { edit::run(&s, &sql, &schema).await };
            checked = true;
            if let Err(e) = r {
                failure = Some(format!("第 {}–{} 行数据导入失败：{e}", start + 1, end));
                break;
            }
            done = end as u64;
            progress(done);
            start = end;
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
        let (text, enc, _) = decode(&bytes, None).unwrap();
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

    /// MySQL 的会话开着 NO_BACKSLASH_ESCAPES 时导出的 SQL 文件：字面量还是照默认的规矩写（和服务器给的建表语句一致），
    /// 文件自己在开头把导入的会话调成这种读法、末尾放回去
    #[test]
    fn sql_exported_from_a_no_backslash_session_pins_how_it_is_read() {
        use super::super::NoBackslashDialect;
        const N: NoBackslashDialect = NoBackslashDialect { numeric_prefixes: &["int", "decimal"] };
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("out.sql");
        let opts = ExportOptions { format: Format::Sql, bom: false, include_ddl: true };
        let mut w = Writer::begin(&dest, &opts, &cols()[..2], "t", &N, Some("CREATE TABLE `t` (id int, `na,me` varchar(9) DEFAULT 'a\\\\b');")).unwrap();
        w.row(&N, &[json!(1), json!(r"C:\dir\it's\")]).unwrap();
        w.finish().unwrap();
        let text = std::fs::read_to_string(&dest).unwrap();
        let lines: Vec<&str> = text.lines().filter(|l| !l.is_empty()).collect();
        assert_eq!(lines[0], "-- 由 Qimen 导出：t");
        assert!(lines[1].starts_with("-- ") && lines[1].contains("NO_BACKSLASH_ESCAPES") && lines[2].starts_with("-- "), "{text}");
        assert_eq!(lines[3], "SET @QIMEN_OLD_SQL_MODE = @@SQL_MODE, SQL_MODE = TRIM(BOTH ',' FROM REPLACE(CONCAT(',', @@SQL_MODE, ','), ',NO_BACKSLASH_ESCAPES,', ','));");
        assert_eq!(lines[4], r"CREATE TABLE `t` (id int, `na,me` varchar(9) DEFAULT 'a\\b');");
        // 反斜杠写两遍、引号前面加反斜杠：就是默认规矩下的写法
        assert_eq!(lines[5], r"INSERT INTO `t` (`id`, `na,me`) VALUES (1, 'C:\\dir\\it\'s\\');");
        assert_eq!(lines[6], "SET SQL_MODE = @QIMEN_OLD_SQL_MODE;");
        assert_eq!(lines.len(), 7);
        // 文件里的每一句在两种读法下拆出来都是同样的几条（开头那一句里没有反斜杠；它执行之后才轮到后面的）
        // 普通的会话导出的文件和原来一样：不带这两句
        let (_d, path, _, _) = export(Format::Sql, false, None);
        let plain = std::fs::read_to_string(&path).unwrap();
        assert!(!plain.contains("SQL_MODE") && !plain.contains("NO_BACKSLASH_ESCAPES"), "{plain}");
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
    fn bytes_that_do_not_decode_are_reported_not_silently_replaced() {
        // 规规矩矩的 GBK、UTF-8、带 BOM 的 UTF-16：没有解不出来的
        let (gbk, _, _) = encoding_rs::GBK.encode("名称,值\n张三,1\n");
        assert_eq!(decode(&gbk, None).unwrap(), ("名称,值\n张三,1\n".to_string(), "GBK".to_string(), false));
        assert!(!decode("名称,a".as_bytes(), None).unwrap().2);
        assert!(!decode(&gbk, Some("gbk")).unwrap().2);
        // 不是 UTF-8、按 GBK 也读不通（半个字）：原来悄悄换成 �，照样导进去
        let broken = [&gbk[..], &[0x81]].concat();
        let (text, enc, bad) = decode(&broken, None).unwrap();
        assert!(bad && enc == "GBK" && text.contains('\u{fffd}'), "{text:?}");
        // 选错了编码（GBK 的文件按 UTF-8 读）
        assert!(decode(&gbk, Some("utf-8")).unwrap().2);
        // 带 BOM 的文件里有解不出来的字节
        assert!(decode(&[0xEF, 0xBB, 0xBF, b'a', 0x80], None).unwrap().2);
        assert!(!decode(&[0xEF, 0xBB, 0xBF, b'a'], None).unwrap().2);
        // 文件里本来就有 � 这个字符（合法的 UTF-8）：不算
        assert!(!decode("a,\u{fffd}".as_bytes(), None).unwrap().2);

        // 预览照样给（好让人换编码），带着记号
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("broken.csv");
        std::fs::write(&path, &broken).unwrap();
        let p = csv_preview(path.to_str().unwrap(), &CsvOptions { delimiter: None, encoding: None, header: true }).unwrap();
        assert!(p.garbled && p.rows.last().is_some_and(|r| r[0] == "\u{fffd}"), "{p:?}");
        assert!(garbled_refusal("GBK").to_string().contains("按「GBK」解不出来的字节"));
        std::fs::write(&path, &gbk).unwrap();
        assert!(!csv_preview(path.to_str().unwrap(), &CsvOptions { delimiter: None, encoding: None, header: true }).unwrap().garbled);
    }

    #[test]
    fn blank_lines_in_a_single_column_file_are_empty_values() {
        let load = |text: &str| {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("one.csv");
            std::fs::write(&path, text).unwrap();
            let p = load_csv(path.to_str().unwrap(), &CsvOptions { delimiter: None, encoding: None, header: true }).unwrap();
            (p.headers, p.rows)
        };
        let one = |v: &[&str]| v.iter().map(|s| vec![s.to_string()]).collect::<Vec<_>>();
        // 只有一列：中间的空行是空的值（导出时 NULL / 空字符串就是这么写的）；末尾多的回车不算
        let (h, rows) = load("name\n\na\n\n\nb\n\n\n");
        assert_eq!(h, ["name"]);
        assert_eq!(rows, one(&["", "a", "", "", "b"]));
        // 开头的空行不算（表头前面的）；\r\n 一样
        assert_eq!(load("\r\n\r\nname\r\nx\r\n\r\ny\r\n").1, one(&["x", "", "y"]));
        // 带引号的空值本来就留着
        assert_eq!(load("name\n\"\"\nz\n").1, one(&["", "z"]));
        // 不止一列：空行还是跳过（它不是一行数据）
        let (_, rows) = load("a,b\n\n1,2\n\n3,4\n");
        assert_eq!(rows, vec![vec!["1".to_string(), "2".to_string()], vec!["3".to_string(), "4".to_string()]]);
        // 没有空行的照旧
        assert_eq!(load("name\na\nb").1, one(&["a", "b"]));
    }

    #[test]
    fn detects_encoding_and_delimiter() {
        assert_eq!(decode("名称,a".as_bytes(), None).unwrap(), ("名称,a".to_string(), "UTF-8".to_string(), false));
        let (gbk, _, _) = encoding_rs::GBK.encode("名称,值");
        assert_eq!(decode(&gbk, None).unwrap(), ("名称,值".to_string(), "GBK".to_string(), false));
        let utf16: Vec<u8> = [0xFF, 0xFE].into_iter().chain("名,b".encode_utf16().flat_map(u16::to_le_bytes)).collect();
        assert_eq!(decode(&utf16, None).unwrap(), ("名,b".to_string(), "UTF-16LE".to_string(), false));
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
