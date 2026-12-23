//! 发送内容的拼装：HEX 解析、转义符解析、结尾符。和原工具（Go 的 util.go / capture.go）一致。

use super::logger::hex_spaced;

/// 解析 "41 54 0D 0A" / "0x41,0x54" / "41540D0A"
pub fn parse_hex(s: &str) -> Result<Vec<u8>, String> {
    let t: String = s
        .replace("0x", "")
        .replace("0X", "")
        .chars()
        .filter(|c| !matches!(c, ' ' | ',' | '\t' | '\r' | '\n'))
        .collect();
    if t.len() % 2 == 1 {
        return Err("HEX 字符个数应该是偶数".into());
    }
    hex::decode(&t).map_err(|_| "HEX 里有不是 0-9 / A-F 的字符".into())
}

/// 解析 \r \n \t \0 \\ \xHH 转义（和常见串口助手的「转义符解析」一致），普通文字按设备编码转换。
/// 在 UTF-8 文本上解析，GBK 汉字的第二个字节不会被当成反斜杠
pub fn unescape_encode(s: &str, enc: impl Fn(&str) -> Vec<u8>) -> Vec<u8> {
    let mut out = Vec::new();
    let mut lit = String::new();
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] != b'\\' || i + 1 >= b.len() {
            // 按字符推进（不能把多字节字符拆开）
            let ch = s[i..].chars().next().unwrap();
            lit.push(ch);
            i += ch.len_utf8();
            continue;
        }
        let (bytes, skip): (Option<Vec<u8>>, usize) = match b[i + 1] {
            b'r' => (Some(vec![b'\r']), 2),
            b'n' => (Some(vec![b'\n']), 2),
            b't' => (Some(vec![b'\t']), 2),
            b'0' => (Some(vec![0]), 2),
            b'\\' => (Some(vec![b'\\']), 2),
            b'x' | b'X' if i + 3 < b.len() => match hex::decode(&s[i + 2..i + 4]) {
                Ok(v) => (Some(v), 4),
                Err(_) => (None, 1),
            },
            _ => (None, 1),
        };
        match bytes {
            Some(v) => {
                if !lit.is_empty() {
                    out.extend(enc(&lit));
                    lit.clear();
                }
                out.extend(v);
                i += skip;
            }
            None => {
                lit.push('\\');
                i += 1;
            }
        }
    }
    if !lit.is_empty() {
        out.extend(enc(&lit));
    }
    out
}

/// 把输入框里的文字拼成要发的字节。返回（字节，记进日志 / 显示的写法）。
/// HEX 模式不加结尾符（和原工具一样）；输入为空什么都不发。
pub fn build_send(text: &str, hex: bool, eol: &str, escape: bool, enc: impl Fn(&str) -> Vec<u8>) -> Result<(Vec<u8>, String), String> {
    if text.is_empty() {
        return Ok((Vec::new(), String::new()));
    }
    if hex {
        let data = parse_hex(text).map_err(|e| format!("HEX 格式不对（{e}），示例：41 54 0D 0A"))?;
        if data.is_empty() {
            return Err("HEX 格式不对，示例：41 54 0D 0A".into());
        }
        let show = format!("HEX {}", hex_spaced(&data));
        return Ok((data, show));
    }
    let mut data = if escape { unescape_encode(text, enc) } else { enc(text) };
    let eolb: &[u8] = match eol {
        "cr" => b"\r",
        "lf" => b"\n",
        "none" => b"",
        _ => b"\r\n",
    };
    data.extend_from_slice(eolb);
    Ok((data, text.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use encoding_rs::GB18030;

    #[test]
    fn hex_and_escape_parsing() {
        assert_eq!(parse_hex("41 54 0D 0A").unwrap(), b"AT\r\n");
        assert_eq!(parse_hex("0x41,0x54").unwrap(), b"AT");
        assert!(parse_hex("415").is_err());
        assert!(parse_hex("4G").is_err());
        let gbk = |s: &str| GB18030.encode(s).0.into_owned();
        assert_eq!(unescape_encode(r"AT\r\n", gbk), b"AT\r\n");
        assert_eq!(unescape_encode(r"\x41\x5", gbk), b"A\\x5");
        let mut want = gbk("中");
        want.push(0x0d);
        assert_eq!(unescape_encode(r"中\r", gbk), want);
        assert_eq!(unescape_encode(r"a\qb\\", gbk), b"a\\qb\\");
    }

    #[test]
    fn send_assembly() {
        let utf8 = |s: &str| s.as_bytes().to_vec();
        let (d, show) = build_send("AT", false, "crlf", false, utf8).unwrap();
        assert_eq!(d, b"AT\r\n");
        assert_eq!(show, "AT");
        let (d, _) = build_send("AT", false, "lf", true, utf8).unwrap();
        assert_eq!(d, b"AT\n");
        let (d, show) = build_send("41 54", true, "crlf", false, utf8).unwrap();
        assert_eq!(d, b"AT");
        assert_eq!(show, "HEX 41 54");
        assert!(build_send("4", true, "crlf", false, utf8).is_err());
        assert_eq!(build_send("", false, "crlf", false, utf8).unwrap().0.len(), 0);
        // 非转义模式下文字也按 GBK 编码
        let gbk = |s: &str| GB18030.encode(s).0.into_owned();
        let (d, _) = build_send("中", false, "none", false, gbk).unwrap();
        assert_eq!(d, GB18030.encode("中").0.into_owned());
    }
}
