//! Redis 值解码：把不能直接读的值变成能读的文本。只读，不改服务器上的数据。
//!
//! 支持：gzip / zlib（解压后继续识别里面的内容）、MsgPack（转成 JSON）、Java 序列化（只列出类名和字符串）、
//! JSON 排版、十六进制查看。「自动」按文件头识别，最多套三层（如 gzip 里包着 MsgPack）。
//!
//! MsgPack 是按规范自己实现的（格式很小），不为它引入新依赖。输入来自不可信的服务器数据：
//! 解压有大小上限、嵌套有深度上限、元素个数不能超过剩余字节数——都是为了不让一个恶意的值把内存撑爆。

use std::io::Read;

use serde::Serialize;
use serde_json::{json, Map, Value as J};

use crate::error::{AppError, AppResult};

/// 解压后最多多少字节
const MAX_INFLATED: usize = 16 * 1024 * 1024;
/// 解压最多套几层
const MAX_LAYERS: usize = 3;
/// MsgPack 最多嵌套多少层
const MAX_DEPTH: usize = 64;
/// 十六进制视图最多显示多少字节
const HEX_VIEW_LIMIT: usize = 64 * 1024;

#[derive(Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Decoded {
    /// 依次做了什么，如 ["gzip", "MsgPack"]；为空表示就是普通文本
    pub steps: Vec<String>,
    pub text: String,
    /// json / text / hex / java
    pub kind: String,
    /// 输入有多少字节
    pub bytes: usize,
    /// 要提醒用户的话（内容被截断、只能看个大概…）
    pub note: Option<String>,
}

// ---------------- 输入 ----------------

/// 前端手里的值：普通字符串，或 `{"$binaryHex": "…"}`（不是合法 UTF-8 的值）
pub fn input_bytes(data: &J) -> AppResult<Vec<u8>> {
    match data {
        J::String(s) => Ok(s.as_bytes().to_vec()),
        J::Object(o) => {
            let hex = o.get("$binaryHex").or_else(|| o.get("$hex")).and_then(|h| h.as_str()).ok_or_else(|| AppError::Invalid("无法识别要解码的值".into()))?;
            if hex.len() % 2 != 0 || !hex.bytes().all(|c| c.is_ascii_hexdigit()) {
                return Err(AppError::Invalid("十六进制内容不完整".into()));
            }
            Ok((0..hex.len()).step_by(2).map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap_or(0)).collect())
        }
        _ => Err(AppError::Invalid("无法识别要解码的值".into())),
    }
}

// ---------------- 解压 ----------------

fn read_limited(mut r: impl Read) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut limited = (&mut r).take(MAX_INFLATED as u64 + 1);
    limited.read_to_end(&mut out).map_err(|e| e.to_string())?;
    if out.len() > MAX_INFLATED {
        return Err(format!("解压后超过 {} MB，已停止", MAX_INFLATED / 1024 / 1024));
    }
    Ok(out)
}

fn is_gzip(b: &[u8]) -> bool {
    b.len() >= 10 && b[0] == 0x1f && b[1] == 0x8b && b[2] == 8
}

/// zlib 头：压缩方法是 deflate，且两个字节合起来能被 31 整除
fn is_zlib(b: &[u8]) -> bool {
    b.len() >= 6 && b[0] & 0x0f == 8 && b[0] >> 4 <= 7 && (u16::from(b[0]) << 8 | u16::from(b[1])) % 31 == 0
}

fn gunzip(b: &[u8]) -> Result<Vec<u8>, String> {
    read_limited(flate2::read::MultiGzDecoder::new(b))
}

fn unzlib(b: &[u8]) -> Result<Vec<u8>, String> {
    read_limited(flate2::read::ZlibDecoder::new(b))
}

// ---------------- MsgPack ----------------

struct Mp<'a> {
    b: &'a [u8],
    i: usize,
}

impl<'a> Mp<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], String> {
        let end = self.i.checked_add(n).filter(|e| *e <= self.b.len()).ok_or_else(|| format!("数据不完整：在第 {} 字节处还需要 {n} 字节", self.i))?;
        let s = &self.b[self.i..end];
        self.i = end;
        Ok(s)
    }
    fn uint(&mut self, n: usize) -> Result<u64, String> {
        Ok(self.take(n)?.iter().fold(0u64, |a, x| a << 8 | u64::from(*x)))
    }
    fn len(&mut self, n: usize) -> Result<usize, String> {
        usize::try_from(self.uint(n)?).map_err(|_| "长度超出范围".to_string())
    }
    fn remaining(&self) -> usize {
        self.b.len() - self.i
    }

    fn str(&mut self, n: usize) -> Result<J, String> {
        Ok(J::String(String::from_utf8_lossy(self.take(n)?).into_owned()))
    }
    fn bin(&mut self, n: usize) -> Result<J, String> {
        Ok(json!({ "$hex": hex(self.take(n)?) }))
    }
    fn ext(&mut self, n: usize) -> Result<J, String> {
        let ty = self.take(1)?[0] as i8;
        let data = self.take(n)?;
        // -1 是规范里定义的时间戳
        if ty == -1 {
            let (secs, nanos) = match n {
                4 => (i64::from(u32::from_be_bytes([data[0], data[1], data[2], data[3]])), 0u32),
                8 => {
                    let v = u64::from_be_bytes(data.try_into().unwrap_or([0; 8]));
                    ((v & 0x3_ffff_ffff) as i64, (v >> 34) as u32)
                }
                12 => (i64::from_be_bytes(data[4..12].try_into().unwrap_or([0; 8])), u32::from_be_bytes([data[0], data[1], data[2], data[3]])),
                _ => return Ok(json!({ "$ext": ty, "$hex": hex(data) })),
            };
            return Ok(json!({ "$timestamp": format!("{secs}.{nanos:09}") }));
        }
        Ok(json!({ "$ext": ty, "$hex": hex(data) }))
    }
    fn array(&mut self, n: usize, depth: usize) -> Result<J, String> {
        // 每个元素至少 1 字节：声称的个数比剩下的字节还多，一定是坏数据（也防止按假的个数预分配内存）
        if n > self.remaining() {
            return Err(format!("数组声称有 {n} 个元素，但只剩 {} 字节", self.remaining()));
        }
        let mut v = Vec::with_capacity(n);
        for _ in 0..n {
            v.push(self.value(depth + 1)?);
        }
        Ok(J::Array(v))
    }
    fn map(&mut self, n: usize, depth: usize) -> Result<J, String> {
        if n.saturating_mul(2) > self.remaining() {
            return Err(format!("映射声称有 {n} 对键值，但只剩 {} 字节", self.remaining()));
        }
        let mut m = Map::new();
        for _ in 0..n {
            let k = match self.value(depth + 1)? {
                J::String(s) => s,
                // JSON 的键只能是字符串：其他类型的键写成它的 JSON 文本
                other => other.to_string(),
            };
            let v = self.value(depth + 1)?;
            m.insert(k, v);
        }
        Ok(J::Object(m))
    }

    fn value(&mut self, depth: usize) -> Result<J, String> {
        if depth > MAX_DEPTH {
            return Err(format!("嵌套超过 {MAX_DEPTH} 层"));
        }
        let at = self.i;
        let t = self.take(1)?[0];
        Ok(match t {
            0x00..=0x7f => json!(t),
            0x80..=0x8f => self.map(usize::from(t & 0x0f), depth)?,
            0x90..=0x9f => self.array(usize::from(t & 0x0f), depth)?,
            0xa0..=0xbf => self.str(usize::from(t & 0x1f))?,
            0xc0 => J::Null,
            0xc1 => return Err(format!("第 {at} 字节是 0xc1（MsgPack 里没有这个类型）")),
            0xc2 => J::Bool(false),
            0xc3 => J::Bool(true),
            0xc4 => {
                let n = self.len(1)?;
                self.bin(n)?
            }
            0xc5 => {
                let n = self.len(2)?;
                self.bin(n)?
            }
            0xc6 => {
                let n = self.len(4)?;
                self.bin(n)?
            }
            0xc7 => {
                let n = self.len(1)?;
                self.ext(n)?
            }
            0xc8 => {
                let n = self.len(2)?;
                self.ext(n)?
            }
            0xc9 => {
                let n = self.len(4)?;
                self.ext(n)?
            }
            0xca => float(f64::from(f32::from_bits(self.uint(4)? as u32))),
            0xcb => float(f64::from_bits(self.uint(8)?)),
            0xcc => json!(self.uint(1)?),
            0xcd => json!(self.uint(2)?),
            0xce => json!(self.uint(4)?),
            0xcf => json!(self.uint(8)?),
            0xd0 => json!(self.uint(1)? as u8 as i8),
            0xd1 => json!(self.uint(2)? as u16 as i16),
            0xd2 => json!(self.uint(4)? as u32 as i32),
            0xd3 => json!(self.uint(8)? as i64),
            0xd4 => self.ext(1)?,
            0xd5 => self.ext(2)?,
            0xd6 => self.ext(4)?,
            0xd7 => self.ext(8)?,
            0xd8 => self.ext(16)?,
            0xd9 => {
                let n = self.len(1)?;
                self.str(n)?
            }
            0xda => {
                let n = self.len(2)?;
                self.str(n)?
            }
            0xdb => {
                let n = self.len(4)?;
                self.str(n)?
            }
            0xdc => {
                let n = self.len(2)?;
                self.array(n, depth)?
            }
            0xdd => {
                let n = self.len(4)?;
                self.array(n, depth)?
            }
            0xde => {
                let n = self.len(2)?;
                self.map(n, depth)?
            }
            0xdf => {
                let n = self.len(4)?;
                self.map(n, depth)?
            }
            0xe0..=0xff => json!(t as i8),
        })
    }
}

/// JSON 没有 NaN / 无穷大：写成字符串
fn float(f: f64) -> J {
    serde_json::Number::from_f64(f).map_or_else(|| J::String(f.to_string()), J::Number)
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// 整段数据必须恰好是一个 MsgPack 值（后面不能有多余字节）
pub fn msgpack_to_json(b: &[u8]) -> Result<J, String> {
    let mut p = Mp { b, i: 0 };
    let v = p.value(0)?;
    if p.i != b.len() {
        return Err(format!("解出一个值之后还剩 {} 字节，这不像是 MsgPack", b.len() - p.i));
    }
    Ok(v)
}

/// 自动识别时：开头是映射或数组，才当作 MsgPack 去试。
/// （任何小于 0x80 的字节本身都是一个合法的 MsgPack 整数，不设这个门槛会把普通文本误认成 MsgPack）
fn looks_like_msgpack(b: &[u8]) -> bool {
    matches!(b.first(), Some(0x80..=0x9f | 0xdc..=0xdf))
}

// ---------------- Java 序列化 ----------------

fn is_java(b: &[u8]) -> bool {
    b.starts_with(&[0xac, 0xed, 0x00, 0x05])
}

/// 不还原对象，只把流里的类名和字符串找出来（够判断「这里面存的是什么」）
fn java_summary(b: &[u8]) -> String {
    let mut classes: Vec<String> = Vec::new();
    let mut strings: Vec<String> = Vec::new();
    let mut i = 4;
    while i + 3 <= b.len() {
        let tag = b[i];
        let len = usize::from(u16::from_be_bytes([b[i + 1], b[i + 2]]));
        let body = b.get(i + 3..i + 3 + len);
        match (tag, body) {
            // TC_CLASSDESC：类名 + 8 字节 serialVersionUID
            (0x72, Some(name)) if len > 0 && b.len() >= i + 3 + len + 8 && name.iter().all(|c| c.is_ascii_alphanumeric() || b"._$[;/".contains(c)) => {
                let n = String::from_utf8_lossy(name).into_owned();
                if !classes.contains(&n) {
                    classes.push(n);
                }
                i += 3 + len + 8;
            }
            // TC_STRING
            (0x74, Some(s)) if len > 0 => match std::str::from_utf8(s) {
                Ok(t) if !t.chars().any(|c| c.is_control() && c != '\n' && c != '\t') => {
                    strings.push(t.to_string());
                    i += 3 + len;
                }
                _ => i += 1,
            },
            _ => i += 1,
        }
    }
    let mut out = String::from("Java 序列化对象（只能列出里面的类名和字符串，不能完整还原）\n");
    out.push_str("\n类：\n");
    if classes.is_empty() {
        out.push_str("  （没有找到）\n");
    }
    for c in &classes {
        out.push_str(&format!("  {c}\n"));
    }
    out.push_str("\n字符串：\n");
    if strings.is_empty() {
        out.push_str("  （没有找到）\n");
    }
    for s in &strings {
        out.push_str(&format!("  {}\n", J::String(s.clone())));
    }
    out
}

// ---------------- 输出 ----------------

/// 经典的十六进制视图：偏移 + 16 个字节 + 可打印字符
fn hex_view(b: &[u8]) -> (String, Option<String>) {
    let shown = &b[..b.len().min(HEX_VIEW_LIMIT)];
    let mut out = String::with_capacity(shown.len() * 4);
    for (row, chunk) in shown.chunks(16).enumerate() {
        out.push_str(&format!("{:08x}  ", row * 16));
        for k in 0..16 {
            match chunk.get(k) {
                Some(x) => out.push_str(&format!("{x:02x} ")),
                None => out.push_str("   "),
            }
            if k == 7 {
                out.push(' ');
            }
        }
        out.push(' ');
        out.extend(chunk.iter().map(|x| if (0x20..0x7f).contains(x) { *x as char } else { '.' }));
        out.push('\n');
    }
    let note = (b.len() > shown.len()).then(|| format!("共 {} 字节，只显示了前 {} 字节", b.len(), shown.len()));
    (out, note)
}

fn pretty(v: &J) -> String {
    serde_json::to_string_pretty(v).unwrap_or_else(|_| v.to_string())
}

/// 文本：是 JSON（对象或数组）就排版
fn text_or_json(s: &str, steps: &mut Vec<String>) -> (String, &'static str) {
    let t = s.trim();
    if (t.starts_with('{') || t.starts_with('['))
        && let Ok(v) = serde_json::from_str::<J>(t)
    {
        steps.push("JSON".into());
        return (pretty(&v), "json");
    }
    (s.to_string(), "text")
}

/// 最里面那层内容：Java / MsgPack / 文本 / 十六进制
fn leaf(b: &[u8], steps: &mut Vec<String>) -> (String, &'static str, Option<String>) {
    if is_java(b) {
        steps.push("Java 序列化".into());
        return (java_summary(b), "java", None);
    }
    if looks_like_msgpack(b)
        && let Ok(v) = msgpack_to_json(b)
    {
        steps.push("MsgPack".into());
        return (pretty(&v), "json", None);
    }
    match std::str::from_utf8(b) {
        Ok(s) => {
            let (text, kind) = text_or_json(s, steps);
            (text, kind, None)
        }
        Err(_) => {
            let (text, note) = hex_view(b);
            (text, "hex", note)
        }
    }
}

/// `format`：auto / gzip / msgpack / java / json / text / hex
pub fn decode(input: &[u8], format: &str) -> AppResult<Decoded> {
    let bytes = input.len();
    let done = |steps: Vec<String>, text: String, kind: &str, note: Option<String>| Decoded { steps, text, kind: kind.to_string(), bytes, note };
    let bad = |m: String| AppError::Invalid(m);
    let mut steps: Vec<String> = Vec::new();
    match format {
        "hex" => {
            let (text, note) = hex_view(input);
            Ok(done(steps, text, "hex", note))
        }
        "text" => {
            let lossy = String::from_utf8_lossy(input);
            let note = matches!(lossy, std::borrow::Cow::Owned(_)).then(|| "里面有不是 UTF-8 的字节，已用 � 代替".to_string());
            Ok(done(steps, lossy.into_owned(), "text", note))
        }
        "json" => {
            let s = std::str::from_utf8(input).map_err(|_| bad("这个值不是文本，不能当 JSON 看".into()))?;
            let v: J = serde_json::from_str(s.trim()).map_err(|e| bad(format!("不是合法的 JSON：{e}")))?;
            Ok(done(vec!["JSON".into()], pretty(&v), "json", None))
        }
        "msgpack" => {
            let v = msgpack_to_json(input).map_err(|e| bad(format!("不能按 MsgPack 解码：{e}")))?;
            Ok(done(vec!["MsgPack".into()], pretty(&v), "json", None))
        }
        "java" => {
            if !is_java(input) {
                return Err(bad("开头不是 Java 序列化的标记（AC ED 00 05）".into()));
            }
            Ok(done(vec!["Java 序列化".into()], java_summary(input), "java", None))
        }
        "gzip" | "auto" => {
            let mut cur: Vec<u8> = input.to_vec();
            for layer in 0..MAX_LAYERS {
                let unpacked = if is_gzip(&cur) {
                    Some(("gzip", gunzip(&cur)))
                } else if is_zlib(&cur) {
                    Some(("zlib", unzlib(&cur)))
                } else {
                    None
                };
                match unpacked {
                    Some((name, Ok(inner))) => {
                        steps.push(name.to_string());
                        cur = inner;
                    }
                    // 自动识别：文件头像压缩数据但解不开，就当它不是，继续按别的看
                    Some((_, Err(_))) if format == "auto" && layer == 0 => break,
                    Some((name, Err(e))) => return Err(bad(format!("{name} 解压失败：{e}"))),
                    None => break,
                }
            }
            if format == "gzip" && steps.is_empty() {
                return Err(bad("开头不是 gzip（1F 8B）也不是 zlib 的标记，不能解压".into()));
            }
            let (text, kind, note) = leaf(&cur, &mut steps);
            Ok(done(steps, text, kind, note))
        }
        other => Err(bad(format!("不支持的解码方式 {other}"))),
    }
}

/// 解码一个值。纯计算，不访问服务器
#[tauri::command]
pub async fn redis_decode(data: J, format: Option<String>) -> AppResult<Decoded> {
    let bytes = input_bytes(&data)?;
    let format = format.unwrap_or_else(|| "auto".into());
    tokio::task::spawn_blocking(move || decode(&bytes, &format)).await.map_err(|e| AppError::Internal(format!("解码任务失败：{e}")))?
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn gz(b: &[u8]) -> Vec<u8> {
        let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        e.write_all(b).unwrap();
        e.finish().unwrap()
    }
    fn zl(b: &[u8]) -> Vec<u8> {
        let mut e = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        e.write_all(b).unwrap();
        e.finish().unwrap()
    }
    fn mp(b: &[u8]) -> J {
        msgpack_to_json(b).unwrap()
    }

    #[test]
    fn msgpack_covers_every_type() {
        // 规范里的例子：{"compact": true, "schema": 0}
        assert_eq!(mp(&[0x82, 0xa7, b'c', b'o', b'm', b'p', b'a', b'c', b't', 0xc3, 0xa6, b's', b'c', b'h', b'e', b'm', b'a', 0x00]), json!({"compact": true, "schema": 0}));
        assert_eq!(mp(&[0xc0]), J::Null);
        assert_eq!(mp(&[0xc2]), json!(false));
        assert_eq!((mp(&[0x7f]), mp(&[0xff]), mp(&[0xe0])), (json!(127), json!(-1), json!(-32)));
        assert_eq!((mp(&[0xcc, 0xff]), mp(&[0xcd, 0x01, 0x00]), mp(&[0xce, 0xff, 0xff, 0xff, 0xff])), (json!(255), json!(256), json!(4_294_967_295u64)));
        // 64 位整数不丢精度
        assert_eq!(mp(&[0xcf, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff]), json!(u64::MAX));
        assert_eq!(mp(&[0xd3, 0x80, 0, 0, 0, 0, 0, 0, 0]), json!(i64::MIN));
        assert_eq!((mp(&[0xd0, 0x80]), mp(&[0xd1, 0xff, 0x00]), mp(&[0xd2, 0xff, 0xff, 0xff, 0xfe])), (json!(-128), json!(-256), json!(-2)));
        assert_eq!(mp(&[0xcb, 0x3f, 0xf8, 0, 0, 0, 0, 0, 0]), json!(1.5));
        assert_eq!(mp(&[0xca, 0x3f, 0xc0, 0, 0]), json!(1.5));
        assert_eq!(mp(&[0xcb, 0x7f, 0xf8, 0, 0, 0, 0, 0, 0]), json!("NaN"), "JSON 没有 NaN，写成字符串");
        // 字符串：fixstr / str8 / 中文
        assert_eq!(mp(&[0xa2, b'h', b'i']), json!("hi"));
        let mut s8 = vec![0xd9, 6];
        s8.extend("中文".as_bytes());
        assert_eq!(mp(&s8), json!("中文"));
        // 二进制、数组、嵌套、非字符串的键
        assert_eq!(mp(&[0xc4, 2, 0xde, 0xad]), json!({"$hex": "dead"}));
        assert_eq!(mp(&[0x93, 1, 0xa1, b'a', 0x91, 0xc0]), json!([1, "a", [null]]));
        assert_eq!(mp(&[0x82, 1, 0xa1, b'x', 0xc3, 0xa1, b'y']), json!({"1": "x", "true": "y"}));
        assert_eq!(mp(&[0xdc, 0, 2, 1, 2]), json!([1, 2]));
        assert_eq!(mp(&[0xde, 0, 1, 0xa1, b'k', 0xc0]), json!({"k": null}));
        // 扩展类型：-1 是时间戳（32 位秒 / 64 位秒+纳秒），其他原样给出
        assert_eq!(mp(&[0xd6, 0xff, 0x65, 0x53, 0xf1, 0x00]), json!({"$timestamp": "1700000000.000000000"}));
        let ts64 = ((500_000_000u64 << 34) | 1_700_000_000u64).to_be_bytes();
        let mut e = vec![0xd7, 0xff];
        e.extend(ts64);
        assert_eq!(mp(&e), json!({"$timestamp": "1700000000.500000000"}));
        assert_eq!(mp(&[0xd4, 5, 0xab]), json!({"$ext": 5, "$hex": "ab"}));
        assert_eq!(mp(&[0xc7, 2, 0x10, 1, 2]), json!({"$ext": 16, "$hex": "0102"}));
    }

    #[test]
    fn msgpack_rejects_bad_or_hostile_input() {
        let err = |b: &[u8]| msgpack_to_json(b).unwrap_err();
        assert!(err(&[]).contains("不完整"));
        assert!(err(&[0xa5, b'a']).contains("不完整"), "字符串说有 5 字节但只有 1 字节");
        assert!(err(&[0xc1]).contains("0xc1"));
        assert!(err(&[0x01, 0x02]).contains("还剩 1 字节"), "后面有多余的字节");
        // 声称有 40 亿个元素：必须立刻拒绝，不能照着去分配内存
        assert!(err(&[0xdd, 0xff, 0xff, 0xff, 0xff]).contains("只剩"));
        assert!(err(&[0xdf, 0xff, 0xff, 0xff, 0xff]).contains("只剩"));
        // 嵌套过深
        let deep: Vec<u8> = std::iter::repeat_n(0x91, MAX_DEPTH + 5).chain([0xc0]).collect();
        assert!(err(&deep).contains("嵌套"));
        // 刚好不超过上限的可以
        let ok: Vec<u8> = std::iter::repeat_n(0x91, MAX_DEPTH).chain([0xc0]).collect();
        assert!(msgpack_to_json(&ok).is_ok());
    }

    #[test]
    fn auto_detects_and_unwraps_layers() {
        // 普通文本原样；JSON 自动排版
        let d = decode("你好".as_bytes(), "auto").unwrap();
        assert_eq!((d.steps.len(), d.text.as_str(), d.kind.as_str(), d.bytes), (0, "你好", "text", 6));
        let d = decode(br#"{"b":1,"a":[1,2]}"#, "auto").unwrap();
        assert_eq!((d.steps, d.kind.as_str()), (vec!["JSON".to_string()], "json"));
        assert!(d.text.contains("\"b\": 1") && d.text.contains('\n'));
        // 普通英文不能被当成 MsgPack（'h' 本身是个合法的 MsgPack 整数）
        assert_eq!(decode(b"hello", "auto").unwrap().kind, "text");
        // gzip 里的 JSON；zlib 里的文本
        let d = decode(&gz(br#"{"k":"v"}"#), "auto").unwrap();
        assert_eq!(d.steps, ["gzip", "JSON"]);
        assert_eq!(serde_json::from_str::<J>(&d.text).unwrap(), json!({"k": "v"}));
        let d = decode(&zl("压缩的文本".as_bytes()), "auto").unwrap();
        assert_eq!((d.steps, d.text.as_str()), (vec!["zlib".to_string()], "压缩的文本"));
        // gzip 里包着 MsgPack；两层 gzip
        let d = decode(&gz(&[0x81, 0xa1, b'n', 0x2a]), "auto").unwrap();
        assert_eq!((d.steps, serde_json::from_str::<J>(&d.text).unwrap()), (vec!["gzip".to_string(), "MsgPack".to_string()], json!({"n": 42})));
        assert_eq!(decode(&gz(&gz(b"inner")), "auto").unwrap().steps, ["gzip", "gzip"]);
        // 单独的 MsgPack 映射
        let d = decode(&[0x81, 0xa2, b'i', b'd', 0xcd, 0x03, 0xe8], "auto").unwrap();
        assert_eq!((d.steps, d.kind.as_str()), (vec!["MsgPack".to_string()], "json"));
        assert!(d.text.contains("\"id\": 1000"));
        // 认不出来的二进制：十六进制视图
        let d = decode(&[0xff, 0x00, 0x41, 0x42], "auto").unwrap();
        assert_eq!((d.kind.as_str(), d.text.as_str()), ("hex", "00000000  ff 00 41 42                                       ..AB\n"));
        // 文件头像 gzip 但其实不是：自动模式不报错，按二进制显示
        let fake = [0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 0, 0xff, 0xff, 0xff];
        assert_eq!(decode(&fake, "auto").unwrap().kind, "hex");
        // 开头像 MsgPack 数组但整体不是：不误报
        assert_eq!(decode(&[0x92, 0x01], "auto").unwrap().kind, "hex");
    }

    #[test]
    fn explicit_formats_report_why_they_fail() {
        let e = |b: &[u8], f: &str| decode(b, f).unwrap_err().to_string();
        assert!(e(b"plain", "gzip").contains("不是 gzip"));
        assert!(e(&[0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 0, 1, 2, 3], "gzip").contains("解压失败"));
        assert!(e(b"hello", "msgpack").contains("不能按 MsgPack 解码"));
        assert!(e(b"{bad", "json").contains("不是合法的 JSON"));
        assert!(e(&[0xff], "json").contains("不是文本"));
        assert!(e(b"abc", "java").contains("AC ED 00 05"));
        assert!(e(b"abc", "nope").contains("不支持"));
        // 强制按文本看二进制：给出提醒
        assert!(decode(&[b'a', 0xff], "text").unwrap().note.unwrap().contains("UTF-8"));
        // 强制 MsgPack：标量也行（自动模式不会这么认）
        assert_eq!(decode(&[0x2a], "msgpack").unwrap().text, "42");
        // 十六进制视图分行、截断提醒
        let big = vec![0u8; HEX_VIEW_LIMIT + 20];
        let d = decode(&big, "hex").unwrap();
        assert_eq!(d.text.lines().count(), HEX_VIEW_LIMIT / 16);
        assert!(d.note.unwrap().contains("只显示了前"));
        assert_eq!(decode(&(0u8..20).collect::<Vec<_>>(), "hex").unwrap().text.lines().nth(1).unwrap(), "00000010  10 11 12 13                                       ....");
    }

    #[test]
    fn inflate_is_bounded() {
        // 压缩炸弹：很小的输入解出超过上限的数据，必须停下
        let bomb = gz(&vec![0u8; MAX_INFLATED + 1024]);
        assert!(bomb.len() < 64 * 1024);
        let e = decode(&bomb, "gzip").unwrap_err().to_string();
        assert!(e.contains("超过") && e.contains("已停止"), "{e}");
        // 刚好在上限内的可以
        assert!(decode(&gz(&vec![b'a'; 1024 * 1024]), "gzip").is_ok());
    }

    #[test]
    fn java_streams_are_summarised() {
        // new String[]{"张三"} 这类流的最小模拟：头 + 类描述 + 字符串
        let mut b = vec![0xac, 0xed, 0x00, 0x05, 0x73, 0x72];
        let name = b"com.example.User";
        b.extend((name.len() as u16).to_be_bytes());
        b.extend(name);
        b.extend([0u8; 8]); // serialVersionUID
        b.extend([0x02, 0x00, 0x01, 0x74]);
        let s = "张三".as_bytes();
        b.extend((s.len() as u16).to_be_bytes());
        b.extend(s);
        let d = decode(&b, "auto").unwrap();
        assert_eq!((d.steps, d.kind.as_str()), (vec!["Java 序列化".to_string()], "java"));
        assert!(d.text.contains("com.example.User") && d.text.contains("\"张三\"") && d.text.contains("不能完整还原"), "{}", d.text);
        // 只有文件头：不崩，说明没找到
        assert!(decode(&[0xac, 0xed, 0x00, 0x05], "java").unwrap().text.contains("没有找到"));
    }

    #[test]
    fn reads_input_from_frontend_shapes() {
        assert_eq!(input_bytes(&json!("中")).unwrap(), "中".as_bytes());
        assert_eq!(input_bytes(&json!({"$binaryHex": "1f8b00FF"})).unwrap(), [0x1f, 0x8b, 0x00, 0xff]);
        assert_eq!(input_bytes(&json!({"$hex": ""})).unwrap(), Vec::<u8>::new());
        assert!(input_bytes(&json!({"$binaryHex": "abc"})).is_err());
        assert!(input_bytes(&json!({"$binaryHex": "zz"})).is_err());
        assert!(input_bytes(&json!(12)).is_err());
        assert!(input_bytes(&json!({"x": 1})).is_err());
    }
}
