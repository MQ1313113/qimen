//! 运行 SQL 文件：把一个 .sql 文件拆成一条条语句，按顺序在连接上执行（Navicat 的「运行 SQL 文件」）。
//!
//! - 文件边读边拆，不整个读进内存：几百 MB 的转储文件也能跑，内存里只有当前这一条语句。
//! - 怎么拆按各库自己的规矩（[`Rules`]）：
//!   MySQL 认 `DELIMITER`（mysqldump / Navicat 导出的存储过程、触发器靠它）和 `/*!… */` 这种会被执行的注释；
//!   PostgreSQL 认 `$tag$ … $tag$`、`E'…'`、函数体里的 `BEGIN … END`，psql 的 `\` 命令不发给服务器，
//!   `COPY … FROM stdin` 后面跟着的数据走 COPY 协议送进去（pg_dump 默认导出的就是这种）；
//!   SQL Server 按独占一行的 `GO` 分批，批里的分号不拆；
//!   SQLite 的 `CREATE TRIGGER … BEGIN …; END;` 要到 `; END ;` 才算一条。
//! - 语句原样发给服务器（里面的注释也留着：存储过程的正文不该被改动），只丢掉语句之间的注释和空白。
//! - 编码：先看 BOM，没有就把整个文件过一遍——全部是合法的 UTF-8 就按 UTF-8，否则按 GB18030（GBK 的超集）。
//! - 出错默认停下（前面执行过的不回滚，和逐条手工执行一样）；可以选「遇到错误继续」，错误记下来最后一起给。
//!   取消：正在执行的那一条会被请求中断，之后的不再执行。

use std::collections::VecDeque;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use encoding_rs::{Decoder, Encoding, GB18030, UTF_8, UTF_16BE, UTF_16LE};
use regex::Regex;
use serde::{Deserialize, Serialize};

use super::edit::Flavor;
use super::{DbManager, Driver, JobProgress};
use crate::error::{AppError, AppResult};

/// 一次从文件读多少字节
const CHUNK: usize = 64 * 1024;
/// COPY 数据一次送多少（整行）
const COPY_CHUNK: usize = 64 * 1024;
/// 最多记下多少条错误（再多只计数）
const MAX_ERRORS: usize = 50;
/// 错误里带的语句开头最多多少个字符
const STMT_PREVIEW: usize = 300;
/// 文件里单条语句最长执行多久（建大索引、导大表可能很久；到点才放弃）
const FILE_STMT_TIMEOUT: Duration = Duration::from_secs(6 * 3600);

// ---------------- 拆语句的规矩 ----------------

/// 各库在「一条语句到哪里结束」这件事上的差别
#[derive(Debug, Clone, Copy, Default)]
pub struct Rules {
    /// `'…'` 里反斜杠是转义（MySQL / ClickHouse）
    backslash: bool,
    /// `"…"` 里反斜杠也是转义（MySQL 的 `"…"` 是字符串；ClickHouse 的是标识符，同样认反斜杠）
    dq_backslash: bool,
    /// `` `…` `` 是标识符
    backtick: bool,
    /// `[…]` 是标识符（SQL Server / SQLite）
    bracket: bool,
    /// `#` 到行尾是注释（MySQL / ClickHouse）
    hash_comment: bool,
    /// `--` 后面要跟空白才算注释（MySQL：`1--1` 是算式）
    dash_needs_space: bool,
    /// `/* /* */ */` 可以嵌套（PostgreSQL / SQL Server）
    nested_comment: bool,
    /// `$tag$ … $tag$`（PostgreSQL 的美元引号、ClickHouse 的 heredoc）
    dollar_quote: bool,
    /// `E'…'` 里反斜杠是转义（PostgreSQL）
    e_string: bool,
    /// `DELIMITER xx` 换语句结束符（MySQL 客户端的命令）
    delimiter_cmd: bool,
    /// `/*! … */`、`/*M! … */` 是会被执行的注释，不能当注释丢掉（MySQL / MariaDB）
    exec_comment: bool,
    /// psql 的那一套：`\命令` 独占一行、括号里和 `BEGIN … END` 里的分号不结束语句
    psql: bool,
    /// 独占一行的 `GO` 结束一批（SQL Server），分号不拆
    go_batches: bool,
    /// 和 `go_batches` 一起用：分号也拆（查询页里的 SQL Server——一条语句一个结果）。
    /// `CREATE / ALTER PROCEDURE | FUNCTION | TRIGGER` 例外：按 T-SQL 的规矩，它的正文一直到这一批结束
    go_and_semi: bool,
    /// `CREATE TRIGGER` 要到 `; END ;` 才结束（SQLite）
    sqlite_trigger: bool,
}

impl Rules {
    pub fn of(f: Flavor) -> Self {
        match f {
            Flavor::Mysql => Rules { backslash: true, dq_backslash: true, backtick: true, hash_comment: true, dash_needs_space: true, delimiter_cmd: true, exec_comment: true, ..Default::default() },
            Flavor::ClickHouse => Rules { backslash: true, dq_backslash: true, backtick: true, hash_comment: true, dollar_quote: true, ..Default::default() },
            Flavor::Pg => Rules { nested_comment: true, dollar_quote: true, e_string: true, psql: true, ..Default::default() },
            Flavor::Sqlite => Rules { backtick: true, bracket: true, sqlite_trigger: true, ..Default::default() },
            Flavor::Mssql => Rules { bracket: true, nested_comment: true, go_batches: true, ..Default::default() },
        }
    }

    /// MySQL 的会话开着 NO_BACKSLASH_ESCAPES 时：引号里的反斜杠不是转义（只该对 MySQL 的规矩用）
    pub fn no_backslash(mut self, on: bool) -> Self {
        if on {
            self.backslash = false;
            self.dq_backslash = false;
        }
        self
    }

    /// 查询页里拆语句用的规矩：和文件的一样，只是 SQL Server 的分号也拆
    /// （文件里一批是一批；查询页里历来是一条语句一个结果，`GO` 另外也认）
    pub fn for_query(f: Flavor) -> Self {
        Rules { go_and_semi: f == Flavor::Mssql, ..Rules::of(f) }
    }
}

/// 把一段 SQL 按这个库的规矩拆成一条条语句（语句原样，只丢掉语句之间的注释和空白；psql 的 `\命令` 不算语句）
pub fn split_all(sql: &str, rules: Rules) -> Vec<String> {
    let mut sp = Splitter::new(sql.as_bytes(), UTF_8, rules);
    let mut out = Vec::new();
    // 从内存里读不会出错；真出错了就到此为止
    while let Ok(Some(item)) = sp.next_item() {
        if let Item::Statement { text, .. } = item {
            out.push(text);
        }
    }
    out
}

// ---------------- 读文件 ----------------

/// 文件用的是什么编码。返回（编码，文件大小）
pub fn detect_encoding(path: &Path) -> AppResult<(&'static Encoding, u64)> {
    let mut f = File::open(path).map_err(|e| AppError::Invalid(format!("打不开 {}：{e}", path.display())))?;
    let size = f.metadata().map(|m| m.len()).unwrap_or(0);
    let mut buf = vec![0u8; CHUNK];
    let mut carry: Vec<u8> = Vec::new();
    let mut first = true;
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        if first {
            first = false;
            if buf[..n].starts_with(&[0xEF, 0xBB, 0xBF]) {
                return Ok((UTF_8, size));
            }
            if buf[..n].starts_with(&[0xFF, 0xFE]) {
                return Ok((UTF_16LE, size));
            }
            if buf[..n].starts_with(&[0xFE, 0xFF]) {
                return Ok((UTF_16BE, size));
            }
        }
        // 上一块末尾可能留着半个字符：接上这一块再验
        carry.extend_from_slice(&buf[..n]);
        match std::str::from_utf8(&carry) {
            Ok(_) => carry.clear(),
            Err(e) if e.error_len().is_none() => {
                let keep = carry.split_off(e.valid_up_to());
                carry = keep;
            }
            Err(_) => return gbk_or_refuse(path, size),
        }
    }
    if carry.is_empty() { Ok((UTF_8, size)) } else { gbk_or_refuse(path, size) }
}

/// 不是 UTF-8 的文件：是规规矩矩的 GBK 才按 GBK 读，不然不执行。
///
/// 原来只要有一个字节不是合法的 UTF-8，整个文件就按 GBK 读、读不出来的字节换成 �。
/// UTF-8 的文件里夹着没转成十六进制的二进制数据时（mysqldump 不带 `--hex-blob` 导出的 BLOB / BINARY 列就是这样）
/// 就中招了：文件里的「中文」被读成「涓枃」发给服务器，语句大多还是合法的，所以一路成功——数据存成了乱码
fn gbk_or_refuse(path: &Path, size: u64) -> AppResult<(&'static Encoding, u64)> {
    let mut f = File::open(path).map_err(|e| AppError::Invalid(format!("打不开 {}：{e}", path.display())))?;
    let mut decoder = GB18030.new_decoder_without_bom_handling();
    let mut buf = vec![0u8; CHUNK];
    let mut out = String::with_capacity(CHUNK * 4);
    loop {
        let n = f.read(&mut buf)?;
        let last = n == 0;
        let mut rest = &buf[..n];
        loop {
            out.clear();
            let (result, read, had_errors) = decoder.decode_to_string(rest, &mut out, last);
            if had_errors {
                return Err(AppError::Invalid(
                    "这个文件读不出来：它不是 UTF-8，按 GBK 读也有读不出来的字节——多半是里面有没转成十六进制的二进制数据（mysqldump 不带 --hex-blob 导出的 BLOB / BINARY 列就是这样）。硬着头皮按 GBK 执行，文件里的中文会被悄悄存成乱码，所以没有执行。mysqldump 导出的文件请加上 --hex-blob 重新导出"
                        .into(),
                ));
            }
            rest = &rest[read..];
            if result == encoding_rs::CoderResult::InputEmpty {
                break;
            }
        }
        if last {
            return Ok((GB18030, size));
        }
    }
}

fn encoding_label(e: &'static Encoding) -> String {
    if e == GB18030 { "GBK / GB18030".into() } else { e.name().to_string() }
}

/// 边读边解码的字符流（带任意长度的预读）
struct Source<R: Read> {
    reader: R,
    decoder: Decoder,
    chars: VecDeque<char>,
    eof: bool,
    /// 已经从文件读走的字节数（进度用）
    bytes: u64,
    raw: Vec<u8>,
    text: String,
}

impl<R: Read> Source<R> {
    fn new(reader: R, encoding: &'static Encoding) -> Self {
        Self { reader, decoder: encoding.new_decoder_with_bom_removal(), chars: VecDeque::with_capacity(CHUNK * 2), eof: false, bytes: 0, raw: vec![0; CHUNK], text: String::new() }
    }

    /// 让缓冲里至少有 `n` 个字符（文件读完了就有多少算多少）
    fn fill(&mut self, n: usize) -> AppResult<()> {
        while self.chars.len() < n && !self.eof {
            let got = self.reader.read(&mut self.raw)?;
            let last = got == 0;
            self.bytes += got as u64;
            self.text.clear();
            self.text.reserve(self.decoder.max_utf8_buffer_length(got).unwrap_or(got * 4 + 16));
            let _ = self.decoder.decode_to_string(&self.raw[..got], &mut self.text, last);
            self.chars.extend(self.text.chars());
            if last {
                self.eof = true;
            }
        }
        Ok(())
    }

    fn peek(&mut self, i: usize) -> AppResult<Option<char>> {
        if self.chars.len() <= i {
            self.fill(i + 1)?;
        }
        Ok(self.chars.get(i).copied())
    }

    fn bump(&mut self) -> AppResult<Option<char>> {
        if self.chars.is_empty() {
            self.fill(1)?;
        }
        Ok(self.chars.pop_front())
    }
}

// ---------------- 拆语句 ----------------

/// 从文件里拆出来的一项
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Item {
    /// 一条要发给服务器的语句（SQL Server 是一批）；`line` 是它开头所在的行号（从 1 起）
    Statement { text: String, line: u64 },
    /// psql 的 `\命令`（不发给服务器）
    Meta { text: String, line: u64 },
}

/// 一条语句的另外几种写法：查询页把关（只读 / 生产确认）用。[`Splitter::tracking`] 打开之后才有
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Extra {
    /// 去掉了注释的：字符串、美元引号里的内容原样；`/*+ 提示 */` 和 MySQL 会被执行的 `/*! … */` 留着
    pub clean: String,
    /// 只剩代码骨架的：注释去掉、带引号的东西都掏空（`'…'` → `''`）。
    /// 判断「这是什么语句」「有没有 WHERE」看它——不会被字符串、注释里的字骗到
    pub bare: String,
    /// MySQL 会被执行的注释（`/*!50003 … */`）里面的内容：也是要执行的 SQL，把关时要一起看
    pub exec: Vec<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tok {
    Semi,
    End,
    Other,
}

pub struct Splitter<R: Read> {
    src: Source<R>,
    rules: Rules,
    delimiter: Vec<char>,
    line: u64,
    in_copy: bool,
    /// 要不要顺带算出 [`Extra`]（文件里的语句可能有几十 MB，用不着的时候不算）
    track: bool,
    extra: Extra,
}

fn is_word_start(c: char) -> bool {
    c.is_alphabetic() || c == '_'
}

impl<R: Read> Splitter<R> {
    pub fn new(reader: R, encoding: &'static Encoding, rules: Rules) -> Self {
        Self { src: Source::new(reader, encoding), rules, delimiter: vec![';'], line: 1, in_copy: false, track: false, extra: Extra::default() }
    }

    /// MySQL：从下一条语句起，引号里的反斜杠是不是转义。文件执行到一半会变
    /// （mysqldump 的文件开头就把 sql_mode 整个换掉；存储过程前后各换一次），所以每读一条之前照会话现在的样子设一次
    pub fn set_no_backslash(&mut self, on: bool) {
        self.rules.backslash = !on;
        self.rules.dq_backslash = !on;
    }

    /// 每读出一条语句，顺带算出它的另外几种写法（见 [`Extra`]）
    pub fn tracking(mut self) -> Self {
        self.track = true;
        self
    }

    /// 刚读出来的那条语句的另外几种写法（要先 [`Self::tracking`]）
    pub fn extra(&self) -> &Extra {
        &self.extra
    }

    /// 已经从文件读走的字节数
    pub fn bytes(&self) -> u64 {
        self.src.bytes
    }

    fn take(&mut self) -> AppResult<Option<char>> {
        let c = self.src.bump()?;
        if c == Some('\n') {
            self.line += 1;
        }
        Ok(c)
    }

    fn is_word_char(&self, c: char) -> bool {
        c.is_alphanumeric() || c == '_' || (c == '$' && self.rules.dollar_quote) || ((c == '@' || c == '#') && self.rules.go_batches)
    }

    /// 接下来是不是一段到行尾的注释
    fn line_comment_here(&mut self) -> AppResult<bool> {
        let c = self.src.peek(0)?;
        if c == Some('#') && self.rules.hash_comment {
            return Ok(true);
        }
        if c == Some('-') && self.src.peek(1)? == Some('-') {
            if !self.rules.dash_needs_space {
                return Ok(true);
            }
            return Ok(match self.src.peek(2)? {
                None => true,
                Some(ch) => ch.is_whitespace() || ch.is_control(),
            });
        }
        Ok(false)
    }

    /// 读到行尾（把换行也读走），返回这一行剩下的内容
    fn read_line(&mut self) -> AppResult<String> {
        let mut out = String::new();
        while let Some(c) = self.take()? {
            if c == '\n' {
                break;
            }
            out.push(c);
        }
        Ok(out)
    }

    /// 把 `/* … */` 读走；`out` 有值时原样抄进去
    fn block_comment(&mut self, mut out: Option<&mut String>) -> AppResult<()> {
        let mut depth = 0usize;
        loop {
            let Some(c) = self.take()? else { return Ok(()) };
            if let Some(o) = out.as_deref_mut() {
                o.push(c);
            }
            if c == '/' && self.src.peek(0)? == Some('*') {
                // 开头的那个，或者（允许嵌套的库里）里面又开了一层
                if depth == 0 || self.rules.nested_comment {
                    depth += 1;
                    self.take()?;
                    if let Some(o) = out.as_deref_mut() {
                        o.push('*');
                    }
                }
            } else if c == '*' && self.src.peek(0)? == Some('/') {
                self.take()?;
                if let Some(o) = out.as_deref_mut() {
                    o.push('/');
                }
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Ok(());
                }
            }
        }
    }

    /// 接下来的几个字符是不是这个关键字（不分大小写），而且后面跟着空白
    fn keyword_here(&mut self, kw: &str) -> AppResult<bool> {
        for (i, k) in kw.chars().enumerate() {
            match self.src.peek(i)? {
                Some(c) if c.eq_ignore_ascii_case(&k) => {}
                _ => return Ok(false),
            }
        }
        Ok(matches!(self.src.peek(kw.chars().count())?, Some(c) if c.is_whitespace()))
    }

    fn at_delimiter(&mut self) -> AppResult<bool> {
        for i in 0..self.delimiter.len() {
            if self.src.peek(i)? != Some(self.delimiter[i]) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// 抄一段带引号的内容（字符串或标识符）：到配对的引号为止，写两遍的引号算内容
    fn copy_quoted(&mut self, out: &mut String, close: char, backslash: bool) -> AppResult<()> {
        if let Some(open) = self.take()? {
            out.push(open);
        }
        loop {
            let Some(c) = self.take()? else { return Ok(()) };
            out.push(c);
            if backslash && c == '\\' {
                if let Some(n) = self.take()? {
                    out.push(n);
                }
                continue;
            }
            if c == close {
                if self.src.peek(0)? == Some(close) {
                    self.take()?;
                    out.push(close);
                    continue;
                }
                return Ok(());
            }
        }
    }

    /// 当前位置是 `$`：后面是不是一个美元引号的开头（`$$` 或 `$tag$`）。是的话返回 tag
    fn dollar_tag(&mut self) -> AppResult<Option<String>> {
        let mut tag = String::new();
        for i in 1..=64 {
            match self.src.peek(i)? {
                Some('$') => return Ok(Some(tag)),
                Some(c) if c.is_alphabetic() || c == '_' || (c.is_ascii_digit() && !tag.is_empty()) => tag.push(c),
                _ => return Ok(None),
            }
        }
        Ok(None)
    }

    fn copy_dollar(&mut self, out: &mut String, tag: &str) -> AppResult<()> {
        let close = format!("${tag}$");
        for _ in 0..close.chars().count() {
            if let Some(c) = self.take()? {
                out.push(c);
            }
        }
        let body = out.len();
        loop {
            let Some(c) = self.take()? else { return Ok(()) };
            out.push(c);
            if c == '$' && out.len() >= body + close.len() && out.ends_with(&close) {
                return Ok(());
            }
        }
    }

    /// 预读一个词（不读走）
    fn peek_word(&mut self) -> AppResult<String> {
        let mut w = String::new();
        for i in 0..256 {
            match self.src.peek(i)? {
                Some(c) if self.is_word_char(c) => w.push(c),
                _ => break,
            }
        }
        Ok(w)
    }

    /// `GO` 后面到行尾是不是只有空白 / 次数 / 注释（那才是批结束符）
    fn go_line_ahead(&mut self, from: usize) -> AppResult<bool> {
        for i in from..from + 256 {
            match self.src.peek(i)? {
                None | Some('\n') => return Ok(true),
                Some(c) if c.is_whitespace() || c.is_ascii_digit() => {}
                Some('-') => return Ok(self.src.peek(i + 1)? == Some('-')),
                _ => return Ok(false),
            }
        }
        Ok(false)
    }

    /// 下一项；文件读完返回 None
    pub fn next_item(&mut self) -> AppResult<Option<Item>> {
        loop {
            // 语句之间：空白和注释丢掉
            loop {
                let Some(c) = self.src.peek(0)? else { return Ok(None) };
                if c.is_whitespace() || c == '\u{feff}' {
                    self.take()?;
                } else if self.line_comment_here()? {
                    self.read_line()?;
                } else if c == '/' && self.src.peek(1)? == Some('*') {
                    if self.rules.exec_comment && (self.src.peek(2)? == Some('!') || (self.src.peek(2)? == Some('M') && self.src.peek(3)? == Some('!'))) {
                        break;
                    }
                    self.block_comment(None)?;
                } else {
                    break;
                }
            }
            let start = self.line;
            if self.rules.psql && self.src.peek(0)? == Some('\\') {
                let text = self.read_line()?;
                return Ok(Some(Item::Meta { text: text.trim().to_string(), line: start }));
            }
            if self.rules.delimiter_cmd && self.keyword_here("DELIMITER")? {
                let rest = self.read_line()?;
                if let Some(d) = rest.split_whitespace().nth(1) {
                    self.delimiter = d.chars().collect();
                }
                continue;
            }
            let text = self.read_statement()?;
            let t = text.trim();
            if !t.is_empty() {
                return Ok(Some(Item::Statement { text: t.to_string(), line: start }));
            }
        }
    }

    fn read_statement(&mut self) -> AppResult<String> {
        let r = self.rules;
        let mut out = String::new();
        // 开头的几个词：判断是不是 CREATE TRIGGER（SQLite）/ CREATE FUNCTION、PROCEDURE（PostgreSQL）
        let mut words: Vec<String> = Vec::new();
        let mut trigger = false;
        let mut routine = false;
        // SQL Server：CREATE / ALTER PROCEDURE | FUNCTION | TRIGGER 的正文一直到这一批结束，里面的分号不拆
        let mut tsql_routine = false;
        let track = self.track;
        let mut x = Extra::default();
        let mut hist = [Tok::Other, Tok::Other];
        let mut paren = 0usize;
        let mut begin = 0usize;
        // 这一行到现在只有空白（GO 要独占一行）
        let mut line_blank = true;
        let semicolon = self.delimiter == [';'];
        loop {
            let Some(c) = self.src.peek(0)? else { break };
            if (!r.go_batches || r.go_and_semi) && self.at_delimiter()? {
                let closes = if !semicolon {
                    true
                } else if trigger {
                    hist == [Tok::Semi, Tok::End]
                } else {
                    paren == 0 && begin == 0 && !tsql_routine
                };
                if closes {
                    for _ in 0..self.delimiter.len() {
                        self.take()?;
                    }
                    break;
                }
                self.take()?;
                out.push(';');
                if track {
                    x.clean.push(';');
                    x.bare.push(';');
                }
                hist = [hist[1], Tok::Semi];
                line_blank = false;
                continue;
            }
            match c {
                '\'' => {
                    // E'…'：前面紧挨着一个单独的 E
                    let e = r.e_string && {
                        let mut it = out.chars().rev();
                        matches!(it.next(), Some('e' | 'E')) && !it.next().is_some_and(|p| p.is_alphanumeric() || p == '_')
                    };
                    let from = out.len();
                    self.copy_quoted(&mut out, '\'', r.backslash || e)?;
                    if track {
                        x.clean.push_str(&out[from..]);
                        x.bare.push_str("''");
                    }
                }
                '"' | '`' | '[' if c == '"' || (c == '`' && r.backtick) || (c == '[' && r.bracket) => {
                    let (close, backslash, empty) = match c {
                        '"' => ('"', r.dq_backslash, "\"\""),
                        '`' => ('`', false, "``"),
                        _ => (']', false, "[]"),
                    };
                    let from = out.len();
                    self.copy_quoted(&mut out, close, backslash)?;
                    if track {
                        x.clean.push_str(&out[from..]);
                        x.bare.push_str(empty);
                    }
                }
                '$' if r.dollar_quote && !out.chars().next_back().is_some_and(|p| p.is_alphanumeric() || p == '_') => match self.dollar_tag()? {
                    Some(tag) => {
                        let from = out.len();
                        self.copy_dollar(&mut out, &tag)?;
                        if track {
                            x.clean.push_str(&out[from..]);
                            x.bare.push_str("''");
                        }
                    }
                    None => {
                        self.take()?;
                        out.push('$');
                        if track {
                            x.clean.push('$');
                            x.bare.push('$');
                        }
                    }
                },
                '-' | '#' if self.line_comment_here()? => {
                    // 语句里面的注释原样留着（不算记号）；换行留给下面处理
                    while let Some(n) = self.src.peek(0)? {
                        if n == '\n' {
                            break;
                        }
                        self.take()?;
                        out.push(n);
                    }
                    continue;
                }
                '/' if self.src.peek(1)? == Some('*') => {
                    let from = out.len();
                    self.block_comment(Some(&mut out))?;
                    if track {
                        let comment = &out[from..];
                        if r.exec_comment && (comment.starts_with("/*!") || comment.starts_with("/*M!")) {
                            // 会被执行的注释：发给服务器时留着；里面的内容单独记下（去掉开头的记号和版本号、结尾的 */）
                            x.clean.push_str(comment);
                            let inner = comment.trim_start_matches("/*M!").trim_start_matches("/*!").trim_start_matches(|d: char| d.is_ascii_digit());
                            x.exec.push(inner.strip_suffix("*/").unwrap_or(inner).to_string());
                        } else if comment.starts_with("/*+") {
                            // 给优化器的提示：留着
                            x.clean.push_str(comment);
                        } else {
                            x.clean.push(' ');
                        }
                        x.bare.push(' ');
                    }
                    line_blank = false;
                    continue;
                }
                '\n' => {
                    self.take()?;
                    out.push('\n');
                    if track {
                        x.clean.push('\n');
                        x.bare.push('\n');
                    }
                    line_blank = true;
                    continue;
                }
                c if c.is_whitespace() => {
                    self.take()?;
                    out.push(c);
                    if track {
                        x.clean.push(c);
                        x.bare.push(c);
                    }
                    continue;
                }
                c if is_word_start(c) || ((c == '@' || c == '#') && r.go_batches) => {
                    let w = self.peek_word()?;
                    let n = w.chars().count();
                    if r.go_batches && line_blank && w.eq_ignore_ascii_case("GO") && self.go_line_ahead(n)? {
                        self.read_line()?;
                        break;
                    }
                    for _ in 0..n {
                        self.take()?;
                    }
                    out.push_str(&w);
                    if track {
                        x.clean.push_str(&w);
                        x.bare.push_str(&w);
                    }
                    let up = w.to_ascii_uppercase();
                    if words.len() < 4 {
                        words.push(up.clone());
                        let w: Vec<&str> = words.iter().map(String::as_str).collect();
                        if r.sqlite_trigger {
                            trigger = trigger || matches!(w.as_slice(), ["CREATE", "TRIGGER"] | ["CREATE", "TEMP" | "TEMPORARY", "TRIGGER"]);
                        }
                        if r.go_and_semi {
                            tsql_routine = tsql_routine
                                || matches!(w.as_slice(), ["CREATE" | "ALTER", "PROC" | "PROCEDURE" | "FUNCTION" | "TRIGGER"] | ["CREATE", "OR", "ALTER", "PROC" | "PROCEDURE" | "FUNCTION" | "TRIGGER"]);
                        }
                        if r.psql {
                            routine = routine || matches!(w.as_slice(), ["CREATE", "FUNCTION" | "PROCEDURE"] | ["CREATE", "OR", "REPLACE", "FUNCTION" | "PROCEDURE"]);
                        }
                    }
                    if routine && paren == 0 {
                        match up.as_str() {
                            "BEGIN" => begin += 1,
                            "CASE" if begin >= 1 => begin += 1,
                            "END" => begin = begin.saturating_sub(1),
                            _ => {}
                        }
                    }
                    hist = [hist[1], if up == "END" { Tok::End } else { Tok::Other }];
                    line_blank = false;
                    continue;
                }
                _ => {
                    if r.psql && c == '(' {
                        paren += 1;
                    } else if r.psql && c == ')' {
                        paren = paren.saturating_sub(1);
                    }
                    self.take()?;
                    out.push(c);
                    if track {
                        x.clean.push(c);
                        x.bare.push(c);
                    }
                }
            }
            hist = [hist[1], Tok::Other];
            line_blank = false;
        }
        if track {
            self.extra = x;
        }
        Ok(out)
    }

    /// 刚读到一条 `COPY … FROM stdin;`：后面跟着的是数据，不是语句。之后用 [`Self::copy_chunk`] 一块一块读
    pub fn begin_copy(&mut self) -> AppResult<()> {
        // COPY 语句那一行剩下的部分（通常只有一个换行）
        self.read_line()?;
        self.in_copy = true;
        Ok(())
    }

    /// `COPY … FROM stdin;` 后面跟着的数据：一次给一块（都是整行），到 `\.` 那一行为止返回 None（之后再调也是 None）。
    /// 调用方必须一直读到 None，后面的语句才对得上
    pub fn copy_chunk(&mut self) -> AppResult<Option<String>> {
        if !self.in_copy {
            return Ok(None);
        }
        let mut out = String::new();
        loop {
            if self.src.peek(0)?.is_none() {
                self.in_copy = false;
                return Ok(if out.is_empty() { None } else { Some(out) });
            }
            if self.src.peek(0)? == Some('\\') && self.src.peek(1)? == Some('.') && matches!(self.src.peek(2)?, None | Some('\n') | Some('\r')) {
                if !out.is_empty() {
                    // 先把攒着的交出去；下一次进来再处理结束的那一行
                    return Ok(Some(out));
                }
                self.read_line()?;
                self.in_copy = false;
                return Ok(None);
            }
            while let Some(c) = self.take()? {
                out.push(c);
                if c == '\n' {
                    break;
                }
            }
            if out.len() >= COPY_CHUNK {
                return Ok(Some(out));
            }
        }
    }
}

// ---------------- 执行 ----------------

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunFileOptions {
    /// 在哪个库 / 模式里执行（MySQL、ClickHouse：先切到这个库；PostgreSQL：search_path 的第一项）
    #[serde(default)]
    pub schema: Option<String>,
    /// 遇到错误继续执行后面的语句（默认停下）
    #[serde(default)]
    pub continue_on_error: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RunFileError {
    /// 这条语句在文件里的行号
    pub line: u64,
    /// 语句的开头（太长的截断）
    pub statement: String,
    pub message: String,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RunFileSummary {
    pub path: String,
    /// 执行成功的语句数
    pub statements: u64,
    /// 执行失败的语句数
    pub failed: u64,
    /// 影响的行数合计（各库报的口径不一样，只作参考）
    pub affected: u64,
    /// 文件大小
    pub bytes: u64,
    pub elapsed_ms: u64,
    /// 文件按什么编码读的
    pub encoding: String,
    /// 前若干条错误（最多 50 条，`failed` 是总数）
    pub errors: Vec<RunFileError>,
    /// 出错之后停下了（没有选「遇到错误继续」），后面的语句没有执行
    pub stopped: bool,
    /// 被取消了，后面的语句没有执行
    pub cancelled: bool,
    /// 结束时文件里开的事务还没提交（中途停下了，或者文件里少了 COMMIT）：已经回滚，那个事务里的语句没有生效
    pub rolled_back: bool,
    pub notes: Vec<String>,
}

static COPY_STDIN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?is)^COPY\s.*\sFROM\s+STDIN\b").expect("regex"));
/// 改客户端编码的语句（`SET NAMES gbk`、`SET character_set_client = …`、PostgreSQL 的 `SET client_encoding`）。
/// 文件不是 UTF-8 的时候，内容是先转成 UTF-8 再发给服务器的；再照文件里说的让服务器按 GBK 去读，中文就又成了乱码——跳过并提醒
static SET_CHARSET: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?is)^(/\*!\d+\s+)?SET\s+(NAMES\b|CHARACTER\s+SET\b|CHARSET\b|(@@)?(SESSION\.)?CHARACTER_SET_(CLIENT|CONNECTION|RESULTS)\s*=|CLIENT_ENCODING\b)").expect("regex")
});
/// 开头是 COPY 的语句（再细看是不是 `COPY … TO STDOUT`：那种是把数据输出给客户端的，这里接不住）
static COPY_HEAD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^COPY\s").expect("regex"));
/// mysqldump 在开了 GTID 的服务器上会写这一句（给搭主从用的）。普通导入用不着，而且多半执行不了
/// （要求目标库从来没有执行过事务、还要管理员权限）——执行不了的话整个导入一开头就停了
static GTID_PURGED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?is)^SET\s+@@GLOBAL\.GTID_PURGED\s*=").expect("regex"));
static USE_DB: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?is)^USE\s+(.+?)\s*;?\s*$").expect("regex"));

/// `USE 库名`：切到了哪个库
pub(super) fn use_target(flavor: Flavor, stmt: &str) -> Option<String> {
    if !matches!(flavor, Flavor::Mysql | Flavor::ClickHouse) {
        return None;
    }
    let name = USE_DB.captures(stmt)?.get(1)?.as_str().trim();
    let name = name.strip_prefix('`').and_then(|n| n.strip_suffix('`')).map(|n| n.replace("``", "`")).unwrap_or_else(|| name.trim_matches('"').to_string());
    (!name.is_empty()).then_some(name)
}

fn first_word(stmt: &str) -> String {
    stmt.split(|c: char| !(c.is_alphanumeric() || c == '_')).find(|w| !w.is_empty()).unwrap_or("").to_ascii_uppercase()
}

fn preview(stmt: &str) -> String {
    let one: String = stmt.split_whitespace().collect::<Vec<_>>().join(" ");
    if one.chars().count() > STMT_PREVIEW { format!("{}…", one.chars().take(STMT_PREVIEW).collect::<String>()) } else { one }
}

fn human_size(n: u64) -> String {
    if n < 1024 * 1024 { format!("{:.1} KB", n as f64 / 1024.0) } else { format!("{:.1} MB", n as f64 / 1024.0 / 1024.0) }
}

/// 执行一条语句，返回影响的行数。期间每 200ms 看一眼取消标志：取消了就请服务器中断这条语句
async fn exec(d: &Driver, sql: &str, schema: Option<&str>, cancel: &AtomicBool) -> AppResult<u64> {
    let fut = d.execute_script(sql, schema);
    tokio::pin!(fut);
    let deadline = tokio::time::sleep(FILE_STMT_TIMEOUT);
    tokio::pin!(deadline);
    let mut asked = false;
    loop {
        tokio::select! {
            r = &mut fut => return r,
            _ = tokio::time::sleep(Duration::from_millis(200)), if !asked => {
                if cancel.load(Ordering::Relaxed) {
                    asked = true;
                    let _ = d.cancel().await;
                }
            }
            _ = &mut deadline => return Err(AppError::Timeout(format!("这条语句执行超过 {} 小时，已放弃等待", FILE_STMT_TIMEOUT.as_secs() / 3600))),
        }
    }
}

/// SQLite 没有事务时每条语句各落一次盘，几万条 INSERT 要跑很久：文件自己没开事务的那几段，这里替它包起来。
/// 文件自己的 BEGIN / COMMIT、PRAGMA 这类不能在事务里做的，先把我们开的那个提交掉再执行
struct SqliteTx {
    on: bool,
    ours: bool,
    theirs: bool,
}

impl SqliteTx {
    async fn before(&mut self, d: &Driver, stmt: &str) {
        if !self.on {
            return;
        }
        let w = first_word(stmt);
        let control = matches!(w.as_str(), "BEGIN" | "COMMIT" | "END" | "ROLLBACK" | "SAVEPOINT" | "RELEASE" | "PRAGMA" | "VACUUM" | "ATTACH" | "DETACH");
        if control {
            self.commit(d).await;
            match w.as_str() {
                "BEGIN" | "SAVEPOINT" => self.theirs = true,
                "COMMIT" | "END" | "RELEASE" => self.theirs = false,
                "ROLLBACK" if !stmt.to_ascii_uppercase().contains(" TO ") => self.theirs = false,
                _ => {}
            }
        } else if !self.ours && !self.theirs && d.execute_script("BEGIN", None).await.is_ok() {
            self.ours = true;
        }
    }

    async fn commit(&mut self, d: &Driver) {
        if self.ours {
            let _ = d.execute_script("COMMIT", None).await;
            self.ours = false;
        }
    }
}

impl DbManager {
    /// 运行一个 SQL 文件。只读连接拒绝；生产连接要 `confirmed`。
    /// 语句执行出错不算这个函数失败：错误在返回的概况里（`errors` / `stopped`），这样界面能说清执行到了哪。
    pub async fn run_sql_file(
        &self,
        conn_id: String,
        path: String,
        opts: RunFileOptions,
        confirmed: bool,
        cancel: &AtomicBool,
        progress: &(dyn Fn(JobProgress) + Send + Sync),
    ) -> AppResult<RunFileSummary> {
        let s = self.get(&conn_id)?;
        if s.read_only {
            return Err(AppError::Invalid("该连接是只读模式，不能运行 SQL 文件（可在连接设置里关闭只读）".into()));
        }
        let p = PathBuf::from(&path);
        let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.clone());
        let probe = p.clone();
        let (encoding, size) = tokio::task::spawn_blocking(move || detect_encoding(&probe)).await.map_err(|e| AppError::Internal(format!("读取文件失败：{e}")))??;
        if s.protected && !confirmed {
            return Err(AppError::NeedsConfirm(format!("生产环境：要运行 SQL 文件「{name}」（{}）。文件里的语句会直接执行，不会逐条确认", human_size(size))));
        }
        let flavor = Flavor::of(&s.driver);
        let file = File::open(&p).map_err(|e| AppError::Invalid(format!("打不开 {path}：{e}")))?;
        let mut sp = Splitter::new(file, encoding, Rules::of(flavor));
        let started = Instant::now();
        let mut sum = RunFileSummary { path, bytes: size, encoding: encoding_label(encoding), ..Default::default() };
        let mut schema = opts.schema.clone().filter(|x| !x.trim().is_empty());

        // MySQL / PostgreSQL / SQL Server：另开一条连接来跑，跑完就关（和 mysql、psql 命令行导入一个道理）。
        // 文件里会改会话的设置（mysqldump 把时区改成 UTC、关掉外键检查、锁表；pg_dump 清空 search_path；
        // Navicat 给每张表的数据包一个事务）——文件中途停下时这些都来不及放回去。在用户正在用的那条连接上跑的话，
        // 之后查询页里的时间会差几个小时、改的数据落在一个没提交的事务里。专用连接一关，这些都跟着没了。
        // ClickHouse 走 HTTP、没有会话状态；SQLite 是本地文件，第二条连接只会多出锁的问题：这两种仍在原连接上跑
        let forked = if matches!(flavor, Flavor::Mysql | Flavor::Pg | Flavor::Mssql) {
            Some(s.fork().await.map_err(|e| AppError::Invalid(format!("给这个文件另开一条数据库连接没有成功，没有运行：{e}")))?)
        } else {
            None
        };
        let drv: &Driver = forked.as_ref().unwrap_or(&s.driver);
        // SQLite 用的是原连接：整个过程独占它，界面上别的查询不会插进文件开的事务里
        let gate = if flavor == Flavor::Sqlite { Some(s.gate.write().await) } else { None };
        // SQLite：文件多半会关掉外键检查（.dump 的开头就是），跑完要放回原样
        let saved_fk = if flavor == Flavor::Sqlite { drv.execute("PRAGMA foreign_keys", None, 1).await.ok().and_then(|r| r.rows.first().and_then(|row| row.first().cloned())) } else { None };
        let mut tx = SqliteTx { on: flavor == Flavor::Sqlite, ours: false, theirs: false };
        let mut metas = 0u64;
        let mut last_report = Instant::now();
        let mut fatal: Option<AppError> = None;
        // MySQL：专用连接上先切好库，之后每条语句不再带库名（带着的话驱动每条都要先问一次「现在在哪个库」，
        // 往返多一倍；文件里自己的 USE 照常执行，切到哪就是哪）
        if flavor == Flavor::Mysql
            && let Some(db) = schema.take()
            && let Err(e) = drv.execute_script(&format!("USE `{}`", db.replace('`', "``")), None).await
        {
            fatal = Some(AppError::Invalid(format!("切换到数据库「{db}」没有成功，没有运行：{e}")));
        }
        loop {
            if fatal.is_some() {
                break;
            }
            if cancel.load(Ordering::Relaxed) {
                sum.cancelled = true;
                break;
            }
            // 服务器这会儿怎么读反斜杠，下一条就怎么拆（前一条可能刚改过 sql_mode）
            if flavor == Flavor::Mysql {
                sp.set_no_backslash(drv.no_backslash());
            }
            let item = match sp.next_item() {
                Ok(Some(i)) => i,
                Ok(None) => break,
                Err(e) => {
                    fatal = Some(e);
                    break;
                }
            };
            let (text, line) = match item {
                Item::Meta { text, .. } => {
                    let cmd = text.split_whitespace().next().unwrap_or("").to_string();
                    if matches!(cmd.as_str(), "\\connect" | "\\c") {
                        let note = format!("文件里有 {text}（切换数据库）：这里切换不了，后面的语句仍然在当前连接的数据库里执行");
                        if !sum.notes.contains(&note) {
                            sum.notes.push(note);
                        }
                    } else {
                        metas += 1;
                    }
                    continue;
                }
                Item::Statement { text, line } => (text, line),
            };
            if flavor == Flavor::Mysql && GTID_PURGED.is_match(&text) {
                let note = "跳过了文件里的 SET @@GLOBAL.GTID_PURGED（mysqldump 给搭主从复制用的，普通导入用不着；要用它请用 mysql 命令行导入）".to_string();
                if !sum.notes.contains(&note) {
                    sum.notes.push(note);
                }
                continue;
            }
            if encoding != UTF_8 && SET_CHARSET.is_match(&text) {
                let note = format!("跳过了文件里改客户端编码的语句（SET NAMES 这类）：文件是按 {} 读出来、转成 UTF-8 发给服务器的，不能再让服务器按别的编码去读", encoding_label(encoding));
                if !sum.notes.contains(&note) {
                    sum.notes.push(note);
                }
                continue;
            }
            if flavor == Flavor::Pg && COPY_HEAD.is_match(&text) && super::guard::is_copy_to_stdout(&text) {
                let note = "跳过了文件里的 COPY … TO STDOUT（它是把数据输出到屏幕上的，这里接不住）".to_string();
                if !sum.notes.contains(&note) {
                    sum.notes.push(note);
                }
                continue;
            }
            let result = if flavor == Flavor::Pg && COPY_STDIN.is_match(&text) {
                if let Err(e) = sp.begin_copy() {
                    fatal = Some(e);
                    break;
                }
                let r = match drv {
                    Driver::Pg(d) => d.copy_in(&text, schema.as_deref(), &mut || sp.copy_chunk()).await,
                    _ => Err(AppError::Internal("COPY 只在 PostgreSQL 上支持".into())),
                };
                // 不管成没成，这一段数据都要读过去，后面的语句才对得上
                while let Ok(Some(_)) = sp.copy_chunk() {}
                r
            } else {
                tx.before(drv, &text).await;
                exec(drv, &text, schema.as_deref(), cancel).await
            };
            match result {
                Ok(n) => {
                    sum.statements += 1;
                    sum.affected += n;
                    // ClickHouse 走 HTTP、没有会话：文件里的 USE 要记下来，后面每条语句带上
                    if flavor == Flavor::ClickHouse
                        && let Some(db) = use_target(flavor, &text)
                    {
                        schema = Some(db);
                    }
                }
                Err(AppError::Cancelled) => {
                    sum.cancelled = true;
                    break;
                }
                Err(e) => {
                    sum.failed += 1;
                    if sum.errors.len() < MAX_ERRORS {
                        sum.errors.push(RunFileError { line, statement: preview(&text), message: e.to_string() });
                    }
                    if !opts.continue_on_error {
                        sum.stopped = true;
                        break;
                    }
                }
            }
            if last_report.elapsed() >= Duration::from_millis(200) {
                last_report = Instant::now();
                progress(JobProgress { rows: sum.statements, done: sp.bytes(), total: size, label: None });
            }
        }
        tx.commit(drv).await;
        // 文件里开的事务到这里还没提交（中途停下了，或者文件里少了 COMMIT）：回滚掉并告诉用户。
        // mysql / psql 命令行导入时也是这样——连接一断，没提交的就撤销了
        if drv.in_transaction().await == Some(true) {
            let _ = drv.execute_script("ROLLBACK", None).await;
            sum.rolled_back = true;
            sum.notes.push("文件里开的事务到结束时还没有提交（中途停下了，或者文件里少了 COMMIT）：这个事务里已经执行的语句撤销了，没有生效".into());
        }
        if let Some(v) = saved_fk {
            let on = v.as_i64() == Some(1) || v.as_str() == Some("1");
            let _ = drv.execute_script(&format!("PRAGMA foreign_keys = {}", if on { "ON" } else { "OFF" }), None).await;
        }
        drop(gate);
        if let Some(d) = forked {
            d.close().await;
        }
        if let Some(e) = fatal {
            return Err(e);
        }
        if metas > 0 {
            sum.notes.push(format!("跳过了 {metas} 条 psql 的命令（以 \\ 开头的行，只有 psql 自己认）"));
        }
        sum.elapsed_ms = started.elapsed().as_millis() as u64;
        progress(JobProgress { rows: sum.statements, done: if sum.cancelled || sum.stopped { sp.bytes() } else { size }, total: size, label: None });
        Ok(sum)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_rules_also_give_the_comment_free_and_bare_forms() {
        let parse = |flavor: Flavor, sql: &str| {
            let mut sp = Splitter::new(sql.as_bytes(), UTF_8, Rules::for_query(flavor)).tracking();
            let mut out = Vec::new();
            while let Some(Item::Statement { text, .. }) = sp.next_item().unwrap() {
                out.push((text, sp.extra().clone()));
            }
            out
        };
        // PostgreSQL：反斜杠不是转义，'C:\' 到第二个引号就结束了——后面的 DROP 是另一条语句
        let v = parse(Flavor::Pg, "SELECT 'C:\\' AS p; DROP TABLE t -- 删掉\n; SELECT doc #>> '{a,b}' /* 取值 */ FROM \"T;1\" WHERE x = $q$it's; -- 不是注释$q$");
        let texts: Vec<&str> = v.iter().map(|(t, _)| t.as_str()).collect();
        assert_eq!(texts, ["SELECT 'C:\\' AS p", "DROP TABLE t -- 删掉", "SELECT doc #>> '{a,b}' /* 取值 */ FROM \"T;1\" WHERE x = $q$it's; -- 不是注释$q$"]);
        assert_eq!(v[0].1.clean, "SELECT 'C:\\' AS p");
        assert_eq!(v[0].1.bare, "SELECT '' AS p");
        assert_eq!(v[1].1.clean.trim(), "DROP TABLE t");
        assert_eq!(v[2].1.clean, "SELECT doc #>> '{a,b}'   FROM \"T;1\" WHERE x = $q$it's; -- 不是注释$q$");
        assert_eq!(v[2].1.bare, "SELECT doc #>> ''   FROM \"\" WHERE x = ''");
        // MySQL：会被执行的注释留着，里面的内容单独给出来；提示留着；别的注释去掉；# 是注释
        let v = parse(Flavor::Mysql, "/*!50003 DROP TABLE `a;b` */; SELECT /*+ MAX_EXECUTION_TIME(9) */ 'x\\'; where' /* c */ # 尾巴\n FROM t /*M!100100 WHERE 1 */");
        assert_eq!(v.len(), 2, "{v:?}");
        assert_eq!((v[0].1.clean.as_str(), v[0].1.bare.trim()), ("/*!50003 DROP TABLE `a;b` */", ""));
        assert_eq!(v[0].1.exec, [" DROP TABLE `a;b` "]);
        assert_eq!(v[1].1.clean, "SELECT /*+ MAX_EXECUTION_TIME(9) */ 'x\\'; where'   \n FROM t /*M!100100 WHERE 1 */");
        assert_eq!(v[1].1.bare, "SELECT   ''   \n FROM t  ");
        assert_eq!(v[1].1.exec, [" WHERE 1 "]);
        // SQL Server：查询页里分号也拆；# 是临时表不是注释；[ ] 里的分号、引号不算；GO 另外也认
        let v = parse(Flavor::Mssql, "SELECT * FROM #tmp; SELECT 'a\\'; UPDATE [we;ird'] SET a = 1\nGO\nSELECT 2");
        let texts: Vec<&str> = v.iter().map(|(t, _)| t.as_str()).collect();
        assert_eq!(texts, ["SELECT * FROM #tmp", "SELECT 'a\\'", "UPDATE [we;ird'] SET a = 1", "SELECT 2"]);
        assert_eq!(v[2].1.bare, "UPDATE [] SET a = 1\n");
        // 存储过程的正文一直到这一批结束（GO），里面的分号不拆
        let v = parse(Flavor::Mssql, "CREATE OR ALTER PROCEDURE p AS BEGIN SELECT 1; SELECT 2; END\nGO\nSELECT 3; SELECT 4");
        let texts: Vec<&str> = v.iter().map(|(t, _)| t.as_str()).collect();
        assert_eq!(texts, ["CREATE OR ALTER PROCEDURE p AS BEGIN SELECT 1; SELECT 2; END", "SELECT 3", "SELECT 4"]);
        // 文件里的规矩没变：SQL Server 一批是一批
        assert_eq!(split(Flavor::Mssql, "SELECT 1; SELECT 2\nGO\nSELECT 3"), ["SELECT 1; SELECT 2", "SELECT 3"]);
        // 不开 tracking 的时候什么都不算
        let mut sp = Splitter::new("SELECT 'a' -- x".as_bytes(), UTF_8, Rules::for_query(Flavor::Pg));
        assert!(sp.next_item().unwrap().is_some());
        assert_eq!(sp.extra(), &Extra::default());
        // split_all：只要语句
        assert_eq!(split_all("\\d t\nSELECT 1; -- x\nSELECT 2", Rules::of(Flavor::Pg)), ["SELECT 1", "SELECT 2"]);
    }

    fn split(flavor: Flavor, sql: &str) -> Vec<String> {
        let mut sp = Splitter::new(sql.as_bytes(), UTF_8, Rules::of(flavor));
        let mut out = Vec::new();
        while let Some(i) = sp.next_item().unwrap() {
            out.push(match i {
                Item::Statement { text, .. } => text,
                Item::Meta { text, .. } => format!("META {text}"),
            });
        }
        out
    }

    #[test]
    fn mysql_quotes_comments_and_delimiter() {
        let sql = "-- 开头的注释\n# 另一种\n/* 块 ; 注释 */\nSELECT 'a;b', \"c;d\", `e;f`, 'it\\'s; ok', 'x''y;z';\n\
                   INSERT INTO t VALUES (1) -- 行尾 ; 注释\n, (2);\n\
                   /*!40101 SET NAMES utf8mb4 */;\n\
                   SELECT 1--1;\n\
                   DELIMITER ;;\nCREATE PROCEDURE p() BEGIN SELECT 1; SELECT ';;'; END ;;\ndelimiter ;\n\
                   DELIMITER $$\nCREATE TRIGGER tr BEFORE INSERT ON t FOR EACH ROW BEGIN SET NEW.a = 1; END$$\nDELIMITER ;\nSELECT 2";
        let v = split(Flavor::Mysql, sql);
        assert_eq!(
            v,
            vec![
                "SELECT 'a;b', \"c;d\", `e;f`, 'it\\'s; ok', 'x''y;z'",
                "INSERT INTO t VALUES (1) -- 行尾 ; 注释\n, (2)",
                "/*!40101 SET NAMES utf8mb4 */",
                "SELECT 1--1",
                "CREATE PROCEDURE p() BEGIN SELECT 1; SELECT ';;'; END",
                "CREATE TRIGGER tr BEFORE INSERT ON t FOR EACH ROW BEGIN SET NEW.a = 1; END",
                "SELECT 2",
            ]
        );
        // 空语句、只有注释的尾巴都不算
        assert!(split(Flavor::Mysql, " ;;\n -- x\n/* y */ ; ").is_empty());
    }

    #[test]
    fn postgres_dollar_quotes_e_strings_meta_and_function_bodies() {
        let sql = "\\restrict abc\nSET search_path = '';\n\
                   CREATE FUNCTION f() RETURNS int AS $body$ BEGIN RETURN 1; END; $body$ LANGUAGE plpgsql;\n\
                   SELECT $$a;b$$, E'it\\'s;', 'back\\', 2, $1, a$b$c;\n\
                   /* 外 /* 内 ; */ 还在注释里 ; */ SELECT 3;\n\
                   CREATE OR REPLACE FUNCTION g() RETURNS int LANGUAGE sql BEGIN ATOMIC SELECT 1; SELECT CASE WHEN true THEN 2 END; END;\n\
                   CREATE RULE r AS ON INSERT TO t DO (INSERT INTO a VALUES (1); INSERT INTO b VALUES (2));\n\
                   SELECT 4;\n\\unrestrict abc\n";
        let v = split(Flavor::Pg, sql);
        assert_eq!(
            v,
            vec![
                "META \\restrict abc",
                "SET search_path = ''",
                "CREATE FUNCTION f() RETURNS int AS $body$ BEGIN RETURN 1; END; $body$ LANGUAGE plpgsql",
                "SELECT $$a;b$$, E'it\\'s;', 'back\\', 2, $1, a$b$c",
                "SELECT 3",
                "CREATE OR REPLACE FUNCTION g() RETURNS int LANGUAGE sql BEGIN ATOMIC SELECT 1; SELECT CASE WHEN true THEN 2 END; END",
                "CREATE RULE r AS ON INSERT TO t DO (INSERT INTO a VALUES (1); INSERT INTO b VALUES (2))",
                "SELECT 4",
                "META \\unrestrict abc",
            ]
        );
    }

    #[test]
    fn postgres_copy_data_is_read_as_lines() {
        let sql = "COPY public.t (id, name) FROM stdin;\n1\ta;b\n2\t\\N\n\\.\n\nSELECT 1;\nCOPY u FROM stdin;\n\\.\nSELECT 2;";
        let mut sp = Splitter::new(sql.as_bytes(), UTF_8, Rules::of(Flavor::Pg));
        let Some(Item::Statement { text, line }) = sp.next_item().unwrap() else { panic!() };
        assert_eq!((text.as_str(), line), ("COPY public.t (id, name) FROM stdin", 1));
        assert!(COPY_STDIN.is_match(&text));
        // 还没说「后面是数据」之前不会误读
        assert_eq!(sp.copy_chunk().unwrap(), None);
        sp.begin_copy().unwrap();
        assert_eq!(sp.copy_chunk().unwrap().as_deref(), Some("1\ta;b\n2\t\\N\n"));
        assert_eq!(sp.copy_chunk().unwrap(), None);
        // 读完之后再调不会把后面的语句吃掉
        assert_eq!(sp.copy_chunk().unwrap(), None);
        assert_eq!(sp.next_item().unwrap(), Some(Item::Statement { text: "SELECT 1".into(), line: 6 }));
        assert!(matches!(sp.next_item().unwrap(), Some(Item::Statement { text, .. }) if text == "COPY u FROM stdin"));
        // 空的 COPY 数据
        sp.begin_copy().unwrap();
        assert_eq!(sp.copy_chunk().unwrap(), None);
        assert_eq!(sp.next_item().unwrap(), Some(Item::Statement { text: "SELECT 2".into(), line: 9 }));
        assert_eq!(sp.next_item().unwrap(), None);
        assert!(!COPY_STDIN.is_match("COPY t TO stdout"));
        use super::super::guard::is_copy_to_stdout;
        for yes in ["COPY t TO stdout", "copy (select 1)\n to STDOUT with (format csv, delimiter ';')", "COPY t (a, b) TO STDOUT"] {
            assert!(COPY_HEAD.is_match(yes) && is_copy_to_stdout(yes), "{yes}");
        }
        for no in ["COPY t TO '/tmp/a.csv'", "COPY (SELECT ' TO STDOUT') TO '/tmp/a.csv'", "COPY t FROM stdin", "SELECT 'COPY t TO STDOUT'"] {
            assert!(!is_copy_to_stdout(no), "{no}");
        }
        assert!(!COPY_STDIN.is_match("INSERT INTO t VALUES ('COPY x FROM stdin')"));
    }

    #[test]
    fn sqlite_triggers_end_at_semicolon_end_semicolon() {
        let sql = "CREATE TABLE t (a, [b;c], \"d;e\", `f;g`);\n\
                   CREATE TRIGGER tr AFTER INSERT ON t BEGIN\n  UPDATE t SET a = CASE WHEN a > 1 THEN 2 ELSE 3 END;\n  DELETE FROM t WHERE a = 'x;';\nEND;\n\
                   CREATE TEMP TRIGGER tr2 AFTER DELETE ON t BEGIN SELECT 1; END;\n\
                   INSERT INTO t VALUES ('back\\', 1);";
        let v = split(Flavor::Sqlite, sql);
        assert_eq!(v.len(), 4, "{v:?}");
        assert!(v[1].starts_with("CREATE TRIGGER tr") && v[1].ends_with("END"), "{}", v[1]);
        assert!(v[1].contains("ELSE 3 END;\n  DELETE"));
        assert_eq!(v[2], "CREATE TEMP TRIGGER tr2 AFTER DELETE ON t BEGIN SELECT 1; END");
        assert_eq!(v[3], "INSERT INTO t VALUES ('back\\', 1)");
    }

    #[test]
    fn sqlserver_batches_split_on_go_only() {
        let sql = "CREATE TABLE t (a int); INSERT INTO t VALUES (1);\nGO\n-- 注释\nCREATE PROCEDURE p AS\nBEGIN\n  SELECT 'GO'; SELECT [GO] FROM t; -- GO\n  /* \nGO\n */\nEND\ngo 2\nSELECT @GO, GOAL FROM t\n  GO  -- 结束\nSELECT 3";
        let v = split(Flavor::Mssql, sql);
        assert_eq!(v.len(), 4, "{v:?}");
        assert_eq!(v[0], "CREATE TABLE t (a int); INSERT INTO t VALUES (1);");
        assert!(v[1].starts_with("CREATE PROCEDURE p AS") && v[1].ends_with("END"), "{}", v[1]);
        assert_eq!(v[2], "SELECT @GO, GOAL FROM t");
        assert_eq!(v[3], "SELECT 3");
    }

    #[test]
    fn clickhouse_backslashes_and_heredocs() {
        let v = split(Flavor::ClickHouse, "INSERT INTO t VALUES ('a\\';b', \"c\\\";d\");\nSELECT $x$ ; $x$; -- 尾\nUSE `my``db`;");
        assert_eq!(v, vec!["INSERT INTO t VALUES ('a\\';b', \"c\\\";d\")", "SELECT $x$ ; $x$", "USE `my``db`"]);
        assert_eq!(use_target(Flavor::ClickHouse, &v[2]).as_deref(), Some("my`db"));
        assert_eq!(use_target(Flavor::Mysql, "use  shop ;").as_deref(), Some("shop"));
        assert_eq!(use_target(Flavor::Pg, "USE shop"), None);
        assert_eq!(use_target(Flavor::Mysql, "SELECT 'USE x'"), None);
        assert!(GTID_PURGED.is_match("SET @@GLOBAL.GTID_PURGED=/*!80000 '+'*/ 'abc:1-56'"));
        assert!(!GTID_PURGED.is_match("SET @@SESSION.SQL_LOG_BIN= 0") && !GTID_PURGED.is_match("SELECT 'SET @@GLOBAL.GTID_PURGED='"));
    }

    #[test]
    fn line_numbers_point_at_the_statement() {
        let mut sp = Splitter::new("\n\n-- c\nSELECT 1;\n\nSELECT\n 2;\n   SELECT 3".as_bytes(), UTF_8, Rules::of(Flavor::Mysql));
        let mut lines = Vec::new();
        while let Some(Item::Statement { line, .. }) = sp.next_item().unwrap() {
            lines.push(line);
        }
        assert_eq!(lines, vec![4, 6, 8]);
    }

    #[test]
    fn statements_longer_than_one_read_survive_chunk_boundaries() {
        // 语句和多字节字符都跨过读缓冲的边界
        let big = "数".repeat(CHUNK);
        let sql = format!("INSERT INTO t VALUES ('{big}');\nSELECT '{big};';\n");
        let v = split(Flavor::Mysql, &sql);
        assert_eq!(v.len(), 2);
        assert_eq!(v[0].chars().count(), CHUNK + 25);
        assert!(v[1].ends_with(";'"));
    }

    #[test]
    fn detects_file_encoding() {
        let dir = tempfile::tempdir().unwrap();
        let write = |name: &str, bytes: &[u8]| {
            let p = dir.path().join(name);
            std::fs::write(&p, bytes).unwrap();
            p
        };
        assert_eq!(detect_encoding(&write("a.sql", "SELECT '中文';".as_bytes())).unwrap().0, UTF_8);
        assert_eq!(detect_encoding(&write("b.sql", b"\xEF\xBB\xBFSELECT 1;")).unwrap().0, UTF_8);
        let (gbk, _, _) = GB18030.encode("SELECT '中文';");
        assert_eq!(detect_encoding(&write("c.sql", &gbk)).unwrap().0, GB18030);
        assert_eq!(detect_encoding(&write("d.sql", b"\xFF\xFES\x00")).unwrap().0, UTF_16LE);
        // 多字节字符正好跨在两次读取之间：仍然是合法的 UTF-8
        let mut long = vec![b' '; CHUNK - 1];
        long.extend_from_slice("中文".as_bytes());
        assert_eq!(detect_encoding(&write("e.sql", &long)).unwrap().0, UTF_8);
        // 半个字符结尾：不是合法的 UTF-8
        assert_eq!(detect_encoding(&write("f.sql", b"abc\xE4\xB8")).unwrap().0, GB18030);
        // UTF-8 的文件里夹着二进制数据（mysqldump 不带 --hex-blob）：既不是 UTF-8 也不是规规矩矩的 GBK——不执行。
        // 原来整个文件按 GBK 读，里面的中文被悄悄存成乱码
        let mut dump = "INSERT INTO t VALUES ('中文', _binary '".as_bytes().to_vec();
        dump.extend_from_slice(&[0x89, b'P', b'N', b'G', 0xFF, 0x00, 0x80, 0xFE, b'\'']);
        dump.extend_from_slice(");\nINSERT INTO t VALUES ('文', NULL);".as_bytes());
        let e = detect_encoding(&write("g.sql", &dump)).unwrap_err();
        assert!(e.to_string().contains("--hex-blob") && e.to_string().contains("没有执行"), "{e}");
        // 只是中文的 UTF-8 文件里坏了一个字节：同样不执行（按 GBK 读会成乱码）
        let mut broken = "INSERT INTO t VALUES ('中文一二三', '四五六七');\n".repeat(50).into_bytes();
        broken[30] = 0xFF;
        assert!(detect_encoding(&write("h.sql", &broken)).is_err());
        // 大的 GBK 文件（跨好几次读取）照常认得
        let text = "INSERT INTO t VALUES ('中文数据');\n".repeat(20_000);
        let (big, _, _) = GB18030.encode(&text);
        assert!(big.len() > CHUNK * 2);
        assert_eq!(detect_encoding(&write("i.sql", &big)).unwrap().0, GB18030);
        // 改客户端编码的语句认得出来；保存 / 恢复变量的、别的 SET 不算
        for yes in ["SET NAMES gbk", "set names 'utf8mb4' collate utf8mb4_general_ci", "/*!40101 SET NAMES gbk */", "/*!50503 SET character_set_client = utf8mb4 */", "SET CHARACTER SET gbk", "SET @@session.character_set_results = NULL", "SET client_encoding = 'GBK'", "SET CLIENT_ENCODING TO 'UTF8'"] {
            assert!(SET_CHARSET.is_match(yes), "{yes}");
        }
        for no in ["/*!40101 SET @OLD_CHARACTER_SET_CLIENT=@@CHARACTER_SET_CLIENT */", "SET sql_mode = ''", "SET NAMESPACE x", "SELECT 'SET NAMES gbk'", "SET foreign_key_checks = 0"] {
            assert!(!SET_CHARSET.is_match(no), "{no}");
        }
        // GBK 文件读出来的是对的字
        let mut sp = Splitter::new(File::open(dir.path().join("c.sql")).unwrap(), GB18030, Rules::of(Flavor::Mysql));
        assert_eq!(sp.next_item().unwrap(), Some(Item::Statement { text: "SELECT '中文'".into(), line: 1 }));
        assert!(detect_encoding(&dir.path().join("nope.sql")).is_err());
    }

    #[test]
    fn previews_and_first_words() {
        assert_eq!(first_word("  /* x */ begin transaction"), "X");
        assert_eq!(first_word("BEGIN;"), "BEGIN");
        assert_eq!(first_word("pragma foreign_keys=OFF"), "PRAGMA");
        assert_eq!(preview("SELECT\n   1,\n 2"), "SELECT 1, 2");
        assert_eq!(preview(&"x".repeat(400)).chars().count(), STMT_PREVIEW + 1);
    }
}
