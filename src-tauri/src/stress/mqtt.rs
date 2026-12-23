//! 最小的 MQTT 3.1.1 客户端（只要连接、订阅、发布、心跳、断开）。
//!
//! 压测要同时开很多条连接，用不上第三方库（本机离线缓存里也没有）：协议就这几个报文，
//! 按规范自己拼、自己拆。只做明文 TCP（broker 的 1883 端口）；QoS 0 / 1。
//! 拼包 / 拆包是纯函数（有单元测试），`MqttConn` 管一条连接上的读写。

use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::time::{Instant, timeout};

/// 连接时告诉服务器的保活时间（秒）；我们每 30 秒发一次 PINGREQ
pub const KEEP_ALIVE: u16 = 60;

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

/// 读剩余长度（1–4 字节）。不够 4 字节又没结束 → None（还没收全）；超过 4 字节 → Err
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
    out.extend_from_slice(&(s.len() as u16).to_be_bytes());
    out.extend_from_slice(s.as_bytes());
}

fn packet(first: u8, body: &[u8]) -> Vec<u8> {
    let mut v = vec![first];
    encode_len(body.len(), &mut v);
    v.extend_from_slice(body);
    v
}

pub fn connect_packet(client_id: &str, user: Option<&str>, pass: Option<&str>, keep_alive: u16) -> Vec<u8> {
    let mut flags = 0x02u8; // Clean Session
    if user.is_some() {
        flags |= 0x80;
    }
    if pass.is_some() {
        flags |= 0x40;
    }
    let mut body = Vec::new();
    push_str(&mut body, "MQTT");
    body.push(4); // 3.1.1
    body.push(flags);
    body.extend_from_slice(&keep_alive.to_be_bytes());
    push_str(&mut body, client_id);
    if let Some(u) = user {
        push_str(&mut body, u);
    }
    if let Some(p) = pass {
        push_str(&mut body, p);
    }
    packet(0x10, &body)
}

pub fn publish_packet(topic: &str, payload: &[u8], qos: u8, id: u16) -> Vec<u8> {
    let mut body = Vec::with_capacity(topic.len() + payload.len() + 8);
    push_str(&mut body, topic);
    if qos > 0 {
        body.extend_from_slice(&id.to_be_bytes());
    }
    body.extend_from_slice(payload);
    packet(0x30 | ((qos & 3) << 1), &body)
}

pub fn subscribe_packet(id: u16, topic: &str, qos: u8) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(&id.to_be_bytes());
    push_str(&mut body, topic);
    body.push(qos & 3);
    packet(0x82, &body)
}

pub fn puback_packet(id: u16) -> Vec<u8> {
    vec![0x40, 0x02, (id >> 8) as u8, id as u8]
}

pub fn pingreq_packet() -> Vec<u8> {
    vec![0xC0, 0x00]
}

pub fn disconnect_packet() -> Vec<u8> {
    vec![0xE0, 0x00]
}

// ---------------------------------------------------------------- 拆包

#[derive(Debug, Clone, PartialEq)]
pub enum Packet {
    ConnAck { code: u8 },
    Publish { topic: String, payload: Vec<u8>, qos: u8, packet_id: Option<u16>, dup: bool },
    PubAck(u16),
    SubAck { packet_id: u16, codes: Vec<u8> },
    PingResp,
    Other { kind: u8, flags: u8 },
}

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

/// 从缓冲区头部拆出一个报文。数据还不够 → Ok(None)；数据不对 → Err
pub fn parse(buf: &[u8]) -> Result<Option<(Packet, usize)>, String> {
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
            Packet::ConnAck { code: body[1] }
        }
        3 => {
            let (topic, rest) = read_str(body)?;
            let qos = (flags >> 1) & 3;
            let (id, payload) = if qos > 0 {
                if rest.len() < 2 {
                    return Err("PUBLISH 缺报文编号".into());
                }
                (Some(u16::from_be_bytes([rest[0], rest[1]])), &rest[2..])
            } else {
                (None, rest)
            };
            Packet::Publish { topic: topic.to_string(), payload: payload.to_vec(), qos, packet_id: id, dup: flags & 8 != 0 }
        }
        4 => {
            if body.len() < 2 {
                return Err("PUBACK 太短".into());
            }
            Packet::PubAck(u16::from_be_bytes([body[0], body[1]]))
        }
        9 => {
            if body.len() < 2 {
                return Err("SUBACK 太短".into());
            }
            Packet::SubAck { packet_id: u16::from_be_bytes([body[0], body[1]]), codes: body[2..].to_vec() }
        }
        13 => Packet::PingResp,
        _ => Packet::Other { kind, flags },
    };
    Ok(Some((p, total)))
}

fn connack_text(code: u8) -> String {
    match code {
        0 => "成功".into(),
        1 => "服务器不接受 MQTT 3.1.1（协议版本）".into(),
        2 => "客户端 ID 被服务器拒绝".into(),
        3 => "服务不可用".into(),
        4 => "用户名或密码不对".into(),
        5 => "没有权限".into(),
        c => format!("CONNACK 返回 {c}"),
    }
}

// ---------------------------------------------------------------- 一条连接

pub enum Incoming {
    Packet(Packet),
    Timeout,
    Closed(String),
}

pub struct MqttConn {
    reader: OwnedReadHalf,
    writer: OwnedWriteHalf,
    buf: Vec<u8>,
    next_id: u16,
    pub sent_bytes: u64,
    pub recv_bytes: u64,
}

impl MqttConn {
    /// 连上并等到 CONNACK 成功。失败时返回一句中文原因
    pub async fn connect(host: &str, port: u16, client_id: &str, user: Option<&str>, pass: Option<&str>, wait: Duration) -> Result<Self, String> {
        let stream = match timeout(wait, TcpStream::connect((host, port))).await {
            Err(_) => return Err("连接超时".into()),
            Ok(Err(e)) => return Err(format!("连不上：{e}")),
            Ok(Ok(s)) => s,
        };
        let _ = stream.set_nodelay(true);
        let (mut reader, mut writer) = stream.into_split();
        let pkt = connect_packet(client_id, user, pass, KEEP_ALIVE);
        match timeout(wait, writer.write_all(&pkt)).await {
            Err(_) => return Err("发送 CONNECT 超时".into()),
            Ok(Err(e)) => return Err(format!("发送失败：{e}")),
            Ok(Ok(())) => {}
        }
        let mut buf = Vec::new();
        let deadline = Instant::now() + wait;
        loop {
            match parse(&buf) {
                Ok(Some((Packet::ConnAck { code }, used))) => {
                    if code != 0 {
                        return Err(connack_text(code));
                    }
                    buf.drain(..used);
                    return Ok(Self { reader, writer, buf, next_id: 1, sent_bytes: pkt.len() as u64, recv_bytes: 0 });
                }
                Ok(Some((_, used))) => {
                    buf.drain(..used);
                }
                Ok(None) => {}
                Err(e) => return Err(e),
            }
            let rem = deadline.saturating_duration_since(Instant::now());
            if rem.is_zero() {
                return Err("等待 CONNACK 超时".into());
            }
            let mut tmp = [0u8; 512];
            match timeout(rem, reader.read(&mut tmp)).await {
                Err(_) => return Err("等待 CONNACK 超时".into()),
                Ok(Err(e)) => return Err(format!("读取失败：{e}")),
                Ok(Ok(0)) => return Err("服务器关闭了连接".into()),
                Ok(Ok(n)) => buf.extend_from_slice(&tmp[..n]),
            }
        }
    }

    async fn write(&mut self, bytes: &[u8]) -> Result<(), String> {
        timeout(Duration::from_secs(10), self.writer.write_all(bytes)).await.map_err(|_| "发送超时".to_string())?.map_err(|e| format!("发送失败：{e}"))?;
        self.sent_bytes += bytes.len() as u64;
        Ok(())
    }

    fn id(&mut self) -> u16 {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        id
    }

    pub async fn publish(&mut self, topic: &str, payload: &[u8], qos: u8) -> Result<(), String> {
        let id = if qos > 0 { self.id() } else { 0 };
        self.write(&publish_packet(topic, payload, qos, id)).await
    }

    pub async fn subscribe(&mut self, topic: &str) -> Result<(), String> {
        let id = self.id();
        self.write(&subscribe_packet(id, topic, 0)).await
    }

    pub async fn puback(&mut self, id: u16) -> Result<(), String> {
        self.write(&puback_packet(id)).await
    }

    pub async fn ping(&mut self) -> Result<(), String> {
        self.write(&pingreq_packet()).await
    }

    /// 道个别（服务器收不到也没关系）
    pub async fn close(&mut self) {
        let _ = timeout(Duration::from_secs(2), self.writer.write_all(&disconnect_packet())).await;
        let _ = self.writer.shutdown().await;
    }

    /// 读一个报文。`wait` 内没有完整的报文 → Incoming::Timeout；连接断了 → Incoming::Closed
    pub async fn read(&mut self, wait: Duration) -> Incoming {
        loop {
            match parse(&self.buf) {
                Ok(Some((p, used))) => {
                    self.buf.drain(..used);
                    return Incoming::Packet(p);
                }
                Ok(None) => {}
                Err(e) => return Incoming::Closed(e),
            }
            let mut tmp = [0u8; 8192];
            match timeout(wait, self.reader.read(&mut tmp)).await {
                Err(_) => return Incoming::Timeout,
                Ok(Err(e)) => return Incoming::Closed(format!("读取失败：{e}")),
                Ok(Ok(0)) => return Incoming::Closed("服务器断开了连接".into()),
                Ok(Ok(n)) => {
                    self.recv_bytes += n as u64;
                    self.buf.extend_from_slice(&tmp[..n]);
                }
            }
        }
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
        // 1108 字节的帧 + 主题，超过 127，长度字段两字节
        let p = publish_packet("/server/4g", &vec![7u8; 1108], 0, 0);
        assert_eq!(p[1], 0x80 | (((1108 + 12) % 128) as u8));
        assert!(parse(&p).unwrap().unwrap().0 == Packet::Publish { topic: "/server/4g".into(), payload: vec![7; 1108], qos: 0, packet_id: None, dup: false });
    }

    #[test]
    fn connect_packet_bytes() {
        let p = connect_packet("A1B2", Some("admin"), Some("public"), 60);
        let mut want = vec![0x10, 31, 0, 4, b'M', b'Q', b'T', b'T', 4, 0xC2, 0, 60, 0, 4, b'A', b'1', b'B', b'2'];
        want.extend_from_slice(&[0, 5, b'a', b'd', b'm', b'i', b'n', 0, 6, b'p', b'u', b'b', b'l', b'i', b'c']);
        assert_eq!(p, want);
        // 没用户名密码时 flags 只有 Clean Session，不带用户名 / 密码字段
        let q = connect_packet("x", None, None, 60);
        assert_eq!(q.len(), 2 + 10 + 3);
        assert_eq!(q[9], 0x02);
    }

    #[test]
    fn packets_parse_back() {
        let c = connect_packet("dev1", Some("u"), None, 60);
        assert_eq!(c[0], 0x10);
        // 固定头 + 可变头 10 字节 + client_id 2+4 + user 2+1
        assert_eq!(c[1] as usize, 10 + 6 + 3);
        assert_eq!(&c[2..12], &[0, 4, b'M', b'Q', b'T', b'T', 4, 0x82, 0, 60]);

        let s = subscribe_packet(5, "/sensor/AA", 0);
        assert_eq!(s, vec![0x82, 0x0f, 0, 5, 0, 10, b'/', b's', b'e', b'n', b's', b'o', b'r', b'/', b'A', b'A', 0]);

        let p1 = publish_packet("t/x", b"hi", 1, 9);
        assert_eq!(p1[0], 0x32);
        assert_eq!(&p1[p1.len() - 4..], &[0, 9, b'h', b'i']);
        assert_eq!(parse(&p1).unwrap().unwrap().0, Packet::Publish { topic: "t/x".into(), payload: b"hi".to_vec(), qos: 1, packet_id: Some(9), dup: false });

        assert_eq!(parse(&[0x20, 2, 0, 0]), Ok(Some((Packet::ConnAck { code: 0 }, 4))));
        assert_eq!(parse(&[0x20, 2, 0, 5]), Ok(Some((Packet::ConnAck { code: 5 }, 4))));
        assert_eq!(parse(&[0x40, 2, 0, 9]), Ok(Some((Packet::PubAck(9), 4))));
        assert_eq!(parse(&[0x90, 3, 0, 5, 0]), Ok(Some((Packet::SubAck { packet_id: 5, codes: vec![0] }, 5))));
        assert_eq!(parse(&[0xD0, 0]), Ok(Some((Packet::PingResp, 2))));
        assert_eq!(parse(&[0xE0, 0]), Ok(Some((Packet::Other { kind: 14, flags: 0 }, 2))));
    }

    #[test]
    fn partial_packets_wait_for_more_bytes() {
        let p = publish_packet("/sensor/X", b"{\"a\":1}", 0, 0);
        for cut in 0..p.len() {
            assert_eq!(parse(&p[..cut]), Ok(None), "cut={cut}");
        }
        assert!(parse(&p).unwrap().is_some());
        assert!(parse(&[0x30, 0x02, 0x00]).is_ok());
        assert!(parse(&[0x30, 0x03, 0x00, 0x05, b'a']).is_err()); // 主题长度超出报文
    }

    #[test]
    fn connack_codes_read_as_chinese() {
        assert!(connack_text(4).contains("用户名或密码"));
        assert!(connack_text(9).contains("9"));
    }
}
