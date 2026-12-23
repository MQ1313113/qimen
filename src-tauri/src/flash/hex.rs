// 固件文件解析：Intel HEX 与 CRC32。规则照搬原烧录工具 src/firmware.ts。

/// 一段连续的地址 + 数据
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Segment {
    pub address: u32,
    pub data: Vec<u8>,
}

/// 解析 Intel HEX 文本。返回按地址排好的连续段；段之间的空隙不补（补了会擦掉不该动的区域）。
pub fn parse_hex(text: &str) -> Result<Vec<Segment>, String> {
    use std::collections::BTreeMap;
    let mut bytes: BTreeMap<u32, u8> = BTreeMap::new();
    let mut base: u32 = 0;
    for (idx, raw) in text.lines().enumerate() {
        let line_no = idx + 1;
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if !line.starts_with(':') {
            return Err(format!("HEX 第 {line_no} 行格式错误"));
        }
        let hex_part = &line[1..];
        if hex_part.len() % 2 != 0 || !hex_part.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(format!("HEX 第 {line_no} 行格式错误"));
        }
        let rec: Vec<u8> = (0..hex_part.len() / 2)
            .map(|i| u8::from_str_radix(&hex_part[i * 2..i * 2 + 2], 16).unwrap_or(0))
            .collect();
        if rec.len() < 5 {
            return Err(format!("HEX 第 {line_no} 行长度错误"));
        }
        let len = rec[0] as usize;
        if rec.len() != len + 5 {
            return Err(format!("HEX 第 {line_no} 行长度错误"));
        }
        let sum = rec.iter().fold(0u8, |a, b| a.wrapping_add(*b));
        if sum != 0 {
            return Err(format!("HEX 第 {line_no} 行校验和错误"));
        }
        let off = ((rec[1] as u32) << 8) | rec[2] as u32;
        let kind = rec[3];
        let d = &rec[4..4 + len];
        match kind {
            0 => {
                for (i, b) in d.iter().enumerate() {
                    bytes.insert(base.wrapping_add(off).wrapping_add(i as u32), *b);
                }
            }
            1 => break,
            2 => {
                if d.len() < 2 {
                    return Err(format!("HEX 第 {line_no} 行格式错误"));
                }
                base = (((d[0] as u32) << 8) | d[1] as u32) * 16;
            }
            4 => {
                if d.len() < 2 {
                    return Err(format!("HEX 第 {line_no} 行格式错误"));
                }
                base = (((d[0] as u32) << 8) | d[1] as u32) << 16;
            }
            // 03 / 05 是起始地址，忽略
            _ => {}
        }
    }
    // 合并为连续段
    let mut segs: Vec<Segment> = Vec::new();
    let mut iter = bytes.into_iter().peekable();
    while let Some((addr, b)) = iter.next() {
        let mut data = vec![b];
        let mut next_addr = addr.wrapping_add(1);
        while let Some(&(a, _)) = iter.peek() {
            if a != next_addr {
                break;
            }
            let (_, nb) = iter.next().unwrap();
            data.push(nb);
            next_addr = next_addr.wrapping_add(1);
        }
        segs.push(Segment { address: addr, data });
    }
    Ok(segs)
}

/// 段的汇总：总字节数、最低地址、最高地址（不含）
pub fn describe(segs: &[Segment]) -> (u64, u32, u32) {
    let total: u64 = segs.iter().map(|s| s.data.len() as u64).sum();
    let lo = segs.iter().map(|s| s.address).min().unwrap_or(0);
    let hi = segs
        .iter()
        .map(|s| s.address.wrapping_add(s.data.len() as u32))
        .max()
        .unwrap_or(0);
    (total, lo, hi)
}

/// IEEE 802.3 CRC32（反射多项式 0xEDB88320）。校验向量：CRC32("123456789") = 0xCBF43926。
pub fn crc32(data: &[u8]) -> u32 {
    let mut c: u32 = !0;
    for &b in data {
        c ^= b as u32;
        for _ in 0..8 {
            c = (c >> 1) ^ (0xedb8_8320 & (0u32.wrapping_sub(c & 1)));
        }
    }
    !c
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex_line(kind: u8, addr: u16, data: &[u8]) -> String {
        let mut rec = vec![data.len() as u8, (addr >> 8) as u8, addr as u8, kind];
        rec.extend_from_slice(data);
        let sum = rec.iter().fold(0u8, |a, b| a.wrapping_add(*b));
        rec.push(sum.wrapping_neg());
        format!(":{}", rec.iter().map(|b| format!("{b:02X}")).collect::<String>())
    }

    #[test]
    fn crc32_vector() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(crc32(b""), 0);
    }

    #[test]
    fn parses_records_and_merges_contiguous_ranges() {
        // 两段：0x0 起 4 字节（分两行写），0x10010 起 2 字节（类型 04 扩展线性地址）
        let text = [
            hex_line(0, 0, &[1, 2]),
            hex_line(0, 2, &[3, 4]),
            hex_line(4, 0, &[0, 1]),
            hex_line(0, 0x0010, &[5, 6]),
            hex_line(1, 0, &[]),
        ]
        .join("\n");
        let segs = parse_hex(&text).unwrap();
        assert_eq!(
            segs,
            vec![
                Segment { address: 0, data: vec![1, 2, 3, 4] },
                Segment { address: 0x10010, data: vec![5, 6] },
            ]
        );
        let (total, lo, hi) = describe(&segs);
        assert_eq!((total, lo, hi), (6, 0, 0x10012));
    }

    #[test]
    fn type02_sets_segment_base() {
        let text = [hex_line(2, 0, &[0x10, 0x00]), hex_line(0, 0x0004, &[9]), hex_line(1, 0, &[])].join("\n");
        let segs = parse_hex(&text).unwrap();
        assert_eq!(segs, vec![Segment { address: 0x10004, data: vec![9] }]);
    }

    #[test]
    fn rejects_bad_lines() {
        assert_eq!(parse_hex("xyz").unwrap_err(), "HEX 第 1 行格式错误");
        assert_eq!(parse_hex(":01000000").unwrap_err(), "HEX 第 1 行长度错误");
        // 一个数据字节 00 的正确校验和是 FF；写成 FE 就不对
        assert!(parse_hex(":0100000000FF").is_ok());
        assert_eq!(parse_hex(":0100000000FE").unwrap_err(), "HEX 第 1 行校验和错误");
        // 空行跳过
        assert!(parse_hex("\n\n:00000001FF\n").unwrap().is_empty());
    }

}
