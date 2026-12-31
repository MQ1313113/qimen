//! MQTT 3.1.1 / 5.0 报文的拼与拆。
//!
//! 只做 MQ 调试工具用得到的：CONNECT、CONNACK、PUBLISH（QoS 0 / 1 / 2、retain）、
//! PUBACK / PUBREC / PUBREL / PUBCOMP、SUBSCRIBE / SUBACK、UNSUBSCRIBE / UNSUBACK、PING、DISCONNECT。
//! MQTT 5.0 的属性一律不带（发出去的是空属性），收到的一律跳过（调试看的是主题和内容）。
//! 都是纯函数，有单元测试。

pub const PROTOCOL_LEVEL_V3: u8 = 4; // MQTT 3.1.1
pub const PROTOCOL_LEVEL_V5: u8 = 5;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Version {
    V3,
    V5,
}

impl Version {
    pub fn from_level(level: u8) -> Option<Self> {
        match level {
            3 => Some(Version::V3), // 3.1（老古董）：报文和 3.1.1 在这一层一样，按 3.1.1 发
            4 => Some(Version::V3),
            5 => Some(Version::V5),
            _ => None,
        }
    }
    pub fn level(self) -> u8 {
        match self {
            Version::V3 => PROTOCOL_LEVEL_V3,
            Version::V5 => PROTOCOL_LEVEL_V5,
        }
    }
    pub fn is_v5(self) -> bool {
        matches!(self, Version::V5)
    }
    pub fn label(self) -> &'static str {
        match self {
            Version::V3 => "3.1.1",
            Version::V5 => "5.0",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(clippy::enum_variant_names)] // 都是 PUB 开头的确认报文，按 MQTT 的叫法
pub enum AckKind {
    PubAck,
    PubRec,
    PubRel,
    PubComp,
}

impl AckKind {
    fn from_kind(kind: u8) -> Option<Self> {
        match kind {
            4 => Some(AckKind::PubAck),
            5 => Some(AckKind::PubRec),
            6 => Some(AckKind::PubRel),
            7 => Some(AckKind::PubComp),
            _ => None,
        }
    }
    fn first_byte(self) -> u8 {
        match self {
            AckKind::PubAck => 0x40,
            AckKind::PubRec => 0x50,
            AckKind::PubRel => 0x62, // 固定头低 4 位必须是 0010
            AckKind::PubComp => 0x70,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Packet {
    ConnAck { reason: u8, session_present: bool },
    Publish { topic: String, payload: Vec<u8>, qos: u8, retain: bool, dup: bool, packet_id: Option<u16> },
    PubAck { kind: AckKind, id: u16, reason: u8 },
    SubAck { id: u16, codes: Vec<u8> },
    UnsubAck { id: u16, codes: Vec<u8> },
    PingResp,
    Other { kind: u8 },
}

// ---------------------------------------------------------------- 拼包

fn encode_len(mut n: usize, out: &mut Vec<u8>) {
    loop {
        let mut b = (n % 128) as u8;
        n /= 128;
        if n > 0 {
            b |= 0x80;
        }
        out.push(b);
        if n == 0 {
            break;
        }
    }
}

/// 读「剩余长度」/ 属性长度（1–4 字节的可变长度整数）。不够又没结束 → None；超过 4 字节 → Err
pub fn decode_len(buf: &[u8]) -> Result<Option<(usize, usize)>, String> {
    let mut mult = 1usize;
    let mut v = 0usize;
    for (i, &b) in buf.iter().enumerate() {
        if i >= 4 {
            return Err("报文长度字段不对".into());
        }
        v += ((b & 0x7f) as usize) * mult;
        if b & 0x80 == 0 {
            return Ok(Some((v, i + 1)));
        }
        mult *= 128;
    }
    Ok(None)
}

fn push_str(out: &mut Vec<u8>, s: &str) {
    let b = s.as_bytes();
    out.extend_from_slice(&(b.len() as u16).to_be_bytes());
    out.extend_from_slice(b);
}

fn packet(first: u8, body: &[u8]) -> Vec<u8> {
    let mut v = vec![first];
    encode_len(body.len(), &mut v);
    v.extend_from_slice(body);
    v
}

pub struct ConnectOpts<'a> {
    pub client_id: &'a str,
    pub user: Option<&'a str>,
    pub pass: Option<&'a str>,
    pub keep_alive: u16,
    pub clean_session: bool,
    pub version: Version,
}

pub fn connect_packet(o: &ConnectOpts) -> Vec<u8> {
    let mut flags = 0u8;
    if o.clean_session {
        flags |= 0x02;
    }
    if o.user.is_some() {
        flags |= 0x80;
    }
    if o.pass.is_some() {
        flags |= 0x40;
    }
    let mut body = Vec::with_capacity(32 + o.client_id.len());
    push_str(&mut body, "MQTT");
    body.push(o.version.level());
    body.push(flags);
    body.extend_from_slice(&o.keep_alive.to_be_bytes());
    if o.version.is_v5() {
        body.push(0); // 属性长度 = 0
    }
    push_str(&mut body, o.client_id);
    if let Some(u) = o.user {
        push_str(&mut body, u);
    }
    if let Some(p) = o.pass {
        push_str(&mut body, p);
    }
    packet(0x10, &body)
}

pub fn publish_packet(topic: &str, payload: &[u8], qos: u8, id: u16, retain: bool, version: Version) -> Vec<u8> {
    let mut body = Vec::with_capacity(topic.len() + payload.len() + 8);
    push_str(&mut body, topic);
    if qos > 0 {
        body.extend_from_slice(&id.to_be_bytes());
    }
    if version.is_v5() {
        body.push(0); // 属性长度 = 0
    }
    body.extend_from_slice(payload);
    let first = 0x30 | ((qos & 3) << 1) | u8::from(retain);
    packet(first, &body)
}

/// PUBACK / PUBREC / PUBREL / PUBCOMP：只带报文编号（MQTT 5 的 reason = 0 和空属性可以省掉）
pub fn ack_packet(kind: AckKind, id: u16) -> Vec<u8> {
    vec![kind.first_byte(), 0x02, (id >> 8) as u8, id as u8]
}

pub fn subscribe_packet(id: u16, topic: &str, qos: u8, version: Version) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(&id.to_be_bytes());
    if version.is_v5() {
        body.push(0);
    }
    push_str(&mut body, topic);
    body.push(qos & 3);
    packet(0x82, &body)
}

pub fn unsubscribe_packet(id: u16, topic: &str, version: Version) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(&id.to_be_bytes());
    if version.is_v5() {
        body.push(0);
    }
    push_str(&mut body, topic);
    packet(0xA2, &body)
}

pub fn pingreq_packet() -> [u8; 2] {
    [0xC0, 0x00]
}

pub fn disconnect_packet() -> [u8; 2] {
    [0xE0, 0x00]
}

// ---------------------------------------------------------------- 拆包

fn read_str(b: &[u8]) -> Result<(&str, &[u8]), String> {
    if b.len() < 2 {
        return Err("报文太短".into());
    }
    let n = u16::from_be_bytes([b[0], b[1]]) as usize;
    if b.len() < 2 + n {
        return Err("报文里的字符串长度不对".into());
    }
    let s = std::str::from_utf8(&b[2..2 + n]).map_err(|_| "报文里的字符串不是 UTF-8".to_string())?;
    Ok((s, &b[2 + n..]))
}

/// 跳过 MQTT 5 的属性（长度 + 内容）
fn skip_props(b: &[u8]) -> Result<&[u8], String> {
    match decode_len(b)? {
        Some((n, used)) => {
            if b.len() < used + n {
                return Err("报文里的属性长度不对".into());
            }
            Ok(&b[used + n..])
        }
        None => Err("报文里的属性不完整".into()),
    }
}

fn read_id(b: &[u8]) -> Result<(u16, &[u8]), String> {
    if b.len() < 2 {
        return Err("报文太短".into());
    }
    Ok((u16::from_be_bytes([b[0], b[1]]), &b[2..]))
}

/// 从缓冲区头部拆出一个报文。数据还不够 → Ok(None)；数据不对 → Err。
/// `version` 只要是用来认 MQTT 5 的 PUBLISH / SUBACK / UNSUBACK 里有没有属性段
pub fn parse(buf: &[u8], version: Version) -> Result<Option<(Packet, usize)>, String> {
    if buf.is_empty() {
        return Ok(None);
    }
    let kind = buf[0] >> 4;
    let flags = buf[0] & 0x0f;
    let Some((len, n)) = decode_len(&buf[1..])? else {
        return Ok(None);
    };
    let total = 1 + n + len;
    if buf.len() < total {
        return Ok(None);
    }
    let body = &buf[1 + n..total];
    let p = match kind {
        2 => {
            if body.len() < 2 {
                return Err("CONNACK 太短".into());
            }
            Packet::ConnAck { session_present: body[0] & 1 != 0, reason: body[1] }
        }
        3 => {
            let (topic, rest) = read_str(body)?;
            let qos = (flags >> 1) & 3;
            if qos == 3 {
                return Err("PUBLISH 的 QoS 不对".into());
            }
            let (packet_id, rest) = if qos > 0 {
                let (id, rest) = read_id(rest)?;
                (Some(id), rest)
            } else {
                (None, rest)
            };
            let payload = if version.is_v5() { skip_props(rest)? } else { rest };
            Packet::Publish { topic: topic.to_string(), payload: payload.to_vec(), qos, retain: flags & 1 != 0, dup: flags & 8 != 0, packet_id }
        }
        4..=7 => {
            let (id, rest) = read_id(body)?;
            let reason = if version.is_v5() && !rest.is_empty() { rest[0] } else { 0 };
            Packet::PubAck { kind: AckKind::from_kind(kind).ok_or("确认报文类型不对")?, id, reason }
        }
        9 => {
            let (id, rest) = read_id(body)?;
            let rest = if version.is_v5() { skip_props(rest)? } else { rest };
            Packet::SubAck { id, codes: rest.to_vec() }
        }
        11 => {
            let (id, rest) = read_id(body)?;
            if version.is_v5() {
                let rest = skip_props(rest)?;
                Packet::UnsubAck { id, codes: rest.to_vec() }
            } else {
                Packet::UnsubAck { id, codes: Vec::new() }
            }
        }
        13 => Packet::PingResp,
        _ => Packet::Other { kind },
    };
    Ok(Some((p, total)))
}

// ---------------------------------------------------------------- 中文说明

/// 订阅 / 取消订阅的结果码是不是失败
pub fn is_failure(code: u8) -> bool {
    code >= 0x80
}

/// 订阅结果码：成功时是授予的 QoS，失败时是 MQTT 5 的原因码（前端 subackError 是同一套文字）
#[cfg(test)]
pub fn suback_text(code: u8) -> String {
    match code {
        0 => "QoS 0".into(),
        1 => "QoS 1".into(),
        2 => "QoS 2".into(),
        0x80 => "服务器没有给出原因（未指定错误）".into(),
        0x83 => "服务器内部实现有问题".into(),
        0x87 => "没有权限订阅这个主题".into(),
        0x8F => "主题过滤写法不对".into(),
        0x91 => "报文编号不对".into(),
        0x97 => "超出配额".into(),
        0x9E => "服务器不支持这种通配符".into(),
        0xA1 => "服务器不支持订阅".into(),
        0xA2 => "服务器不支持这个订阅选项".into(),
        c => format!("结果码 0x{c:02X}"),
    }
}

/// 发布确认（PUBACK / PUBREC / PUBCOMP）的失败原因码
pub fn ack_reason_text(code: u8) -> String {
    match code {
        0x10 => "没有匹配的订阅者".into(),
        0x11 => "没有匹配的订阅".into(),
        0x80 => "服务器没有给出原因（未指定错误）".into(),
        0x87 => "没有权限发布到这个主题".into(),
        0x90 => "主题名不对".into(),
        0x91 => "报文编号不对".into(),
        0x97 => "超出配额".into(),
        0x99 => "有效载荷格式不对".into(),
        c => format!("原因码 0x{c:02X}"),
    }
}

/// 连接被拒绝（CONNACK 的返回码）的中文说明
pub fn connack_text(reason: u8, version: Version) -> String {
    if reason == 0 {
        return "成功".into();
    }
    if version.is_v5() {
        return match reason {
            0x80 => "服务器没有给出原因（未指定错误）".into(),
            0x81 => "报文格式不对".into(),
            0x82 => "不支持的协议版本".into(),
            0x83 => "客户端 ID 被服务器拒绝".into(),
            0x84 => "用户名或密码格式不对".into(),
            0x85 => "没有权限（用户名或密码不对）".into(),
            0x86 => "服务器不可用".into(),
            0x87 => "服务不可用（服务器可能正在重启）".into(),
            0x88 => "服务器不支持这个协议版本".into(),
            0x89 => "服务器忙".into(),
            0x8A => "服务器已停用".into(),
            0x8C => "报文内容是错的".into(),
            0x90 => "主题名不对".into(),
            0x95 => "数据包太大".into(),
            0x97 => "超出配额".into(),
            0x9C => "不支持的主题过滤".into(),
            0x9E => "服务器不支持这种通配符".into(),
            0x9F => "连接太频繁，被服务器限流".into(),
            0xA0 => "超出服务器限制".into(),
            0x28 => "服务器要求认证".into(),
            c => format!("CONNACK 返回 0x{c:02X}"),
        };
    }
    match reason {
        1 => "服务器不接受这个协议版本".into(),
        2 => "客户端 ID 被服务器拒绝".into(),
        3 => "服务器不可用".into(),
        4 => "用户名或密码不对".into(),
        5 => "没有权限".into(),
        c => format!("CONNACK 返回 {c}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remaining_length_round_trips_and_handles_long_packets() {
        for n in [0usize, 1, 127, 128, 16383, 16384, 2_097_151, 268_435_455] {
            let mut v = Vec::new();
            encode_len(n, &mut v);
            assert_eq!(decode_len(&v), Ok(Some((n, v.len()))), "n={n}");
        }
        assert_eq!(decode_len(&[0x80]), Ok(None));
        assert!(decode_len(&[0x80, 0x80, 0x80, 0x80, 0x01]).is_err());
    }

    #[test]
    fn connect_packets_v3_and_v5() {
        let o = ConnectOpts { client_id: "A1B2", user: Some("admin"), pass: Some("public"), keep_alive: 60, clean_session: true, version: Version::V3 };
        let p = connect_packet(&o);
        let mut want = vec![0x10, 31, 0, 4, b'M', b'Q', b'T', b'T', 4, 0xC2, 0, 60, 0, 4, b'A', b'1', b'B', b'2'];
        want.extend_from_slice(&[0, 5, b'a', b'd', b'm', b'i', b'n', 0, 6, b'p', b'u', b'b', b'l', b'i', b'c']);
        assert_eq!(p, want);

        // 5.0：协议级别 5，keep alive 后多一个属性长度 0
        let v5 = connect_packet(&ConnectOpts { version: Version::V5, ..o });
        assert_eq!(&v5[2..12], &[0, 4, b'M', b'Q', b'T', b'T', 5, 0xC2, 0, 60]);
        assert_eq!(v5[12], 0);
        assert_eq!(v5[13..], want[12..]);

        // 没有用户名密码：flags 只有 clean session；clean_session = false 时连它也没有
        let q = connect_packet(&ConnectOpts { client_id: "x", user: None, pass: None, keep_alive: 30, clean_session: false, version: Version::V3 });
        assert_eq!(q[9], 0x00);
        assert_eq!(q.len(), 2 + 10 + 3);
    }

    #[test]
    fn publish_subscribe_unsubscribe_bytes() {
        let s = subscribe_packet(5, "/sensor/AA", 0, Version::V3);
        assert_eq!(s, vec![0x82, 0x0f, 0, 5, 0, 10, b'/', b's', b'e', b'n', b's', b'o', b'r', b'/', b'A', b'A', 0]);
        let s5 = subscribe_packet(5, "/t", 1, Version::V5);
        assert_eq!(s5, vec![0x82, 0x08, 0, 5, 0, 0, 2, b'/', b't', 1]);

        let u = unsubscribe_packet(5, "t/x", Version::V3);
        assert_eq!(u, vec![0xA2, 0x07, 0, 5, 0, 3, b't', b'/', b'x']);
        let u5 = unsubscribe_packet(5, "t/x", Version::V5);
        assert_eq!(u5, vec![0xA2, 0x08, 0, 5, 0, 0, 3, b't', b'/', b'x']);

        let p1 = publish_packet("t/x", b"hi", 1, 9, false, Version::V3);
        assert_eq!(p1[0], 0x32);
        assert_eq!(&p1[p1.len() - 4..], &[0, 9, b'h', b'i']);
        // retain 是固定头的最低位
        assert_eq!(publish_packet("a", b"b", 0, 0, true, Version::V3)[0], 0x31);
        // 5.0 的发布在主题（和编号）之后多一个属性长度 0
        let p5 = publish_packet("t/x", b"hi", 1, 9, false, Version::V5);
        assert_eq!(&p5[..], &[0x32, 0x0a, 0, 3, b't', b'/', b'x', 0, 9, 0, b'h', b'i']);
        assert_eq!(publish_packet("t", b"", 2, 7, false, Version::V5)[0], 0x34);

        assert_eq!(ack_packet(AckKind::PubAck, 9), vec![0x40, 2, 0, 9]);
        assert_eq!(ack_packet(AckKind::PubRec, 9), vec![0x50, 2, 0, 9]);
        assert_eq!(ack_packet(AckKind::PubRel, 9), vec![0x62, 2, 0, 9]);
        assert_eq!(ack_packet(AckKind::PubComp, 9), vec![0x70, 2, 0, 9]);
        assert_eq!(pingreq_packet(), [0xC0, 0]);
        assert_eq!(disconnect_packet(), [0xE0, 0]);
    }

    #[test]
    fn packets_parse_back_v3() {
        let p1 = publish_packet("t/x", b"hi", 1, 9, false, Version::V3);
        assert_eq!(parse(&p1, Version::V3).unwrap().unwrap().0, Packet::Publish { topic: "t/x".into(), payload: b"hi".to_vec(), qos: 1, retain: false, dup: false, packet_id: Some(9) });
        assert_eq!(parse(&[0x20, 2, 0, 0], Version::V3), Ok(Some((Packet::ConnAck { reason: 0, session_present: false }, 4))));
        assert_eq!(parse(&[0x20, 2, 0, 5], Version::V3), Ok(Some((Packet::ConnAck { reason: 5, session_present: false }, 4))));
        assert_eq!(parse(&[0x20, 2, 1, 0], Version::V3), Ok(Some((Packet::ConnAck { reason: 0, session_present: true }, 4))));
        assert_eq!(parse(&[0x40, 2, 0, 9], Version::V3), Ok(Some((Packet::PubAck { kind: AckKind::PubAck, id: 9, reason: 0 }, 4))));
        assert_eq!(parse(&[0x62, 2, 0, 9], Version::V3), Ok(Some((Packet::PubAck { kind: AckKind::PubRel, id: 9, reason: 0 }, 4))));
        assert_eq!(parse(&[0x90, 3, 0, 5, 0], Version::V3), Ok(Some((Packet::SubAck { id: 5, codes: vec![0] }, 5))));
        assert_eq!(parse(&[0xB0, 2, 0, 5], Version::V3), Ok(Some((Packet::UnsubAck { id: 5, codes: vec![] }, 4))));
        assert_eq!(parse(&[0xD0, 0], Version::V3), Ok(Some((Packet::PingResp, 2))));
        assert_eq!(parse(&[0xE0, 0], Version::V5), Ok(Some((Packet::Other { kind: 14 }, 2))));
    }

    #[test]
    fn packets_parse_back_v5_with_properties() {
        // 服务器发来的 PUBLISH：属性长度 5，里面 3 字节属性 + 2 字节内容（随便），后面才是正文
        let mut p = vec![0x30, 0, 0, 1, b't', 0x05, 0x01, 0x00, 0x02, 0xAA, 0xBB];
        p.extend_from_slice(b"body");
        let n = p.len() - 2;
        p[1] = n as u8;
        assert_eq!(parse(&p, Version::V5).unwrap().unwrap().0, Packet::Publish { topic: "t".into(), payload: b"body".to_vec(), qos: 0, retain: false, dup: false, packet_id: None });
        // MQTT 5 的 CONNACK：标志、原因码、属性长度 0 + 内容
        assert_eq!(parse(&[0x20, 0x05, 0, 0x87, 0x02, 0x00, 0x01], Version::V5), Ok(Some((Packet::ConnAck { reason: 0x87, session_present: false }, 7))));
        // SUBACK：编号、属性长度 0、结果码
        assert_eq!(parse(&[0x90, 0x05, 0, 5, 0, 0x01, 0x87], Version::V5), Ok(Some((Packet::SubAck { id: 5, codes: vec![1, 0x87] }, 7))));
        // UNSUBACK：编号、属性长度 0、结果码
        assert_eq!(parse(&[0xB0, 0x05, 0, 5, 0, 0x00, 0x11], Version::V5), Ok(Some((Packet::UnsubAck { id: 5, codes: vec![0, 0x11] }, 7))));
        // PUBACK 带原因码
        assert_eq!(parse(&[0x40, 3, 0, 9, 0x87], Version::V5), Ok(Some((Packet::PubAck { kind: AckKind::PubAck, id: 9, reason: 0x87 }, 5))));
    }

    #[test]
    fn partial_packets_wait_for_more_bytes() {
        for v in [Version::V3, Version::V5] {
            let p = publish_packet("/sensor/X", b"{\"a\":1}", 0, 0, true, v);
            for cut in 0..p.len() {
                assert_eq!(parse(&p[..cut], v), Ok(None), "cut={cut} v={v:?}");
            }
            assert!(parse(&p, v).unwrap().is_some());
        }
        assert!(parse(&[0x30, 0x03, 0x00, 0x05, b'a'], Version::V3).is_err());
        assert!(parse(&[0x30, 0x02, 0x00, 0x00], Version::V5).is_err()); // 缺属性长度
    }

    #[test]
    fn reason_codes_read_as_chinese() {
        assert!(connack_text(4, Version::V3).contains("用户名或密码"));
        assert!(connack_text(9, Version::V3).contains("9"));
        assert!(connack_text(0x87, Version::V5).contains("重启"));
        assert!(suback_text(0x87).contains("没有权限"));
        assert!(ack_reason_text(0x87).contains("没有权限"));
        assert!(is_failure(0x80) && !is_failure(2));
    }
}
