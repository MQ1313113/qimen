//! A 板（HC32F4A0 传感器采集板）的 0x30 数据帧，和平台 MQTT 报文的 JSON。
//!
//! 帧的每个字节位置都对照 A 板源码 `app_protocol.c` 的 `App_2d2realtime` / `App_2d2Minute_data` /
//! `package_riskreportingdata` 和 `app.c` 里填参数的那几段写的（分析见 `嵌入式A板源码分析.md` 1.5 节）。
//! 报文的 JSON 照 DeskBoxSim（用户给的 Windows 压测工具）里的模板写的：
//! 上行都发到 `/server/4g`，设备订阅 `/sensor/<设备ID>`。
//!
//! 真机上 B 板（ESP32）把 A 板 0x30 帧的数据区（payload）转成十六进制放进 DataSum。
//! **十六进制用大写、Timestamp 用秒——这两点 DeskBoxSim 里看不出来，是按常见写法定的，没有和平台核对过。**

use serde::{Deserialize, Serialize};

/// 实时帧 / 分钟帧 / 报警帧的长度（字节）
pub const REALTIME_LEN: usize = 56;
pub const MINUTE_LEN: usize = 1108;
pub const ALARM_LEN: usize = 1029;
/// 压力矩阵 32×32
pub const MATRIX_LEN: usize = 1024;

/// 设备 ID = 12 位十六进制（压测里就是 MAC），帧里第 7–12 字节放它的 6 个字节
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeviceId(pub [u8; 6]);

impl DeviceId {
    /// 12 位十六进制（可以带 `:` / `-`），大小写都认
    pub fn parse(s: &str) -> Option<Self> {
        let t: String = s.chars().filter(|c| *c != ':' && *c != '-').collect();
        if t.len() != 12 || !t.chars().all(|c| c.is_ascii_hexdigit()) {
            return None;
        }
        let mut b = [0u8; 6];
        for (i, out) in b.iter_mut().enumerate() {
            *out = u8::from_str_radix(&t[i * 2..i * 2 + 2], 16).ok()?;
        }
        Some(Self(b))
    }
    pub fn from_u64(v: u64) -> Self {
        let a = v.to_be_bytes();
        Self([a[2], a[3], a[4], a[5], a[6], a[7]])
    }
    pub fn to_u64(self) -> u64 {
        let b = self.0;
        u64::from_be_bytes([0, 0, b[0], b[1], b[2], b[3], b[4], b[5]])
    }
    /// 第 n 台（从起始 MAC 往后数；超过 FFFFFFFFFFFF 就绕回去）
    pub fn nth(self, n: u64) -> Self {
        Self::from_u64(self.to_u64().wrapping_add(n) & 0xFFFF_FFFF_FFFF)
    }
    pub fn text(self) -> String {
        hex(&self.0)
    }
}

/// 压力矩阵的样子
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum Pattern {
    /// 空床，全 0
    Empty,
    /// 平躺：一个人形（头、躯干、腿）
    #[default]
    Supine,
    /// 侧躺：窄一些、偏到一边
    Side,
}

/// A 板面板上能调的值（都是算法输出强转成的 1 字节）
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Sensor {
    /// 呼吸率 rate
    pub rate: u8,
    /// 卒中风险 stroke_risk
    pub stroke_risk: u8,
    /// 实时压力系数 onbed_ratio
    pub onbed_ratio: u8,
    /// 在床状态 state_in_bed
    pub state_in_bed: u8,
    /// 体动等级 body_movement_data
    pub body_movement: u8,
    /// SOS 标志 sos_flag
    pub sos_flag: u8,
    /// 在离床阈值 current_threshold
    pub current_threshold: u8,
    /// 离床报警灵敏度（帧里是 on_bed_duration_minutes 那一格）
    pub leave_sensitivity: u8,
    /// 坐床边灵敏度（帧里是 sitting_alarm_duration_minutes 那一格）
    pub sitting_sensitivity: u8,
    /// 合并报警 merged_alarm：0 无、10 离床报警、11、13、14 坐床边
    pub merged_alarm: u8,
    /// 预警计数 alarm_counter[0]
    pub alarm_counter: u8,
    /// 算法包运行时长 runtime
    pub runtime: u8,
    /// 大体动标志 body_movement_flag（0 / 1）
    pub body_movement_flag: u8,
    /// 呼吸检测门限 breath_th（参数 0x16，固件把它写进实时帧的 reserved[3]）
    pub breath_th: u8,
    /// 清醒状态 awake_state（分钟帧）
    pub awake_state: u8,
    /// 分钟压力系数 onbed_ratio_minute
    pub onbed_ratio_minute: u8,
    /// 分钟在床状态 onbed_state
    pub onbed_state: u8,
    /// 分钟呼吸率 rate_minute
    pub rate_minute: u8,
    /// 床垫类型：66 = 1024 点，67 = 160 点（矩阵仍按 1024 字节放）
    pub bed_type: u8,
    /// MCU 版本（分钟帧最后 3 字节）
    pub version: [u8; 3],
    pub pattern: Pattern,
}

impl Default for Sensor {
    fn default() -> Self {
        Self {
            rate: 16,
            stroke_risk: 0,
            onbed_ratio: 60,
            state_in_bed: 1,
            body_movement: 1,
            sos_flag: 0,
            current_threshold: 30,
            leave_sensitivity: 0,
            sitting_sensitivity: 0,
            merged_alarm: 0,
            alarm_counter: 0,
            runtime: 0,
            body_movement_flag: 0,
            breath_th: 6,
            awake_state: 0,
            onbed_ratio_minute: 60,
            onbed_state: 1,
            rate_minute: 16,
            bed_type: 66,
            version: [5, 1, 2],
            pattern: Pattern::Supine,
        }
    }
}

/// 前 56 字节（实时帧，分钟帧的开头也是它；区别在第 0 字节和 reserved 的哪一格放体动标志）
fn head(s: &Sensor, id: DeviceId, kind: u8) -> [u8; REALTIME_LEN] {
    let mut d = [0u8; REALTIME_LEN];
    d[0] = kind;
    d[1] = s.rate;
    d[2] = s.stroke_risk;
    d[3] = s.onbed_ratio;
    d[4] = s.state_in_bed;
    d[5] = s.body_movement;
    d[6] = s.sos_flag;
    d[7..13].copy_from_slice(&id.0);
    d[13] = s.current_threshold;
    d[14] = s.leave_sensitivity;
    d[15] = s.sitting_sensitivity;
    d[16] = s.merged_alarm;
    d[17] = s.alarm_counter;
    // 18..21 alarm_counter[1..3]、22..30 merged_switch、30..32 sos_coord、32..44 filter / sos 参数、44..46 sitting_area_out：留 0
    d[21] = s.runtime;
    if kind == 0 {
        // 实时帧：reserved[2] = 体动标志，reserved[3] = breath_th（app.c 第 199 行前后）
        d[46 + 2] = s.body_movement_flag;
        d[46 + 3] = s.breath_th;
    } else {
        // 分钟帧：reserved[0] = 体动标志（app.c 第 348 行）
        d[46] = s.body_movement_flag;
    }
    d
}

/// 实时帧（类型 0x00，56 字节）
pub fn realtime(s: &Sensor, id: DeviceId) -> Vec<u8> {
    head(s, id, 0).to_vec()
}

/// 分钟帧（类型 0x01，1108 字节）
pub fn minute(s: &Sensor, id: DeviceId, matrix: &[u8]) -> Vec<u8> {
    let mut d = vec![0u8; MINUTE_LEN];
    d[..REALTIME_LEN].copy_from_slice(&head(s, id, 1));
    d[56] = s.bed_type;
    d[57] = s.awake_state;
    d[58] = s.onbed_ratio_minute;
    d[59] = s.onbed_state;
    d[60..60 + MATRIX_LEN].copy_from_slice(&matrix[..MATRIX_LEN]);
    d[1084] = s.rate_minute;
    // 1085..1105 reserved_bytes20：留 0
    d[1105..1108].copy_from_slice(&s.version);
    d
}

/// 报警帧（类型 0x02，1029 字节）
pub fn alarm(s: &Sensor, matrix: &[u8]) -> Vec<u8> {
    let mut d = vec![0u8; ALARM_LEN];
    d[0] = 2;
    d[1] = s.bed_type;
    d[2..2 + MATRIX_LEN].copy_from_slice(&matrix[..MATRIX_LEN]);
    d[1026] = s.state_in_bed;
    d[1027] = s.merged_alarm;
    d[1028] = s.body_movement_flag;
    d
}

/// 固件发报警帧的条件：merged_alarm 是 10 / 14（离床、坐床边）
pub fn alarm_due(s: &Sensor) -> bool {
    s.merged_alarm == 10 || s.merged_alarm == 14
}

/// 压力矩阵。`seed` 每次换一下，图案上有一点起伏（像真的人在呼吸、翻动）
pub fn matrix(p: Pattern, seed: u64) -> Vec<u8> {
    let mut m = vec![0u8; MATRIX_LEN];
    if p == Pattern::Empty {
        return m;
    }
    let mut rng = seed ^ 0x9E37_79B9_7F4A_7C15;
    let mut next = || {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        rng
    };
    // 以 (行, 列) 为中心、(行半径, 列半径) 的椭圆，叠在一起
    let blobs: &[(f32, f32, f32, f32, f32)] = match p {
        // 头、肩背、臀、两条腿
        Pattern::Supine => &[(4.0, 16.0, 3.0, 3.5, 120.0), (11.0, 16.0, 5.0, 7.0, 170.0), (18.0, 16.0, 3.5, 6.0, 200.0), (25.0, 13.0, 5.5, 2.0, 110.0), (25.0, 19.0, 5.5, 2.0, 110.0)],
        Pattern::Side => &[(4.0, 9.0, 3.0, 3.0, 130.0), (11.0, 10.0, 5.0, 3.5, 190.0), (18.0, 10.0, 3.5, 4.0, 220.0), (25.0, 10.0, 5.5, 3.0, 150.0)],
        Pattern::Empty => &[],
    };
    for r in 0..32 {
        for c in 0..32 {
            let mut v = 0f32;
            for &(cr, cc, rr, rc, peak) in blobs {
                let d = ((r as f32 - cr) / rr).powi(2) + ((c as f32 - cc) / rc).powi(2);
                if d < 1.0 {
                    v = v.max(peak * (1.0 - d * 0.6));
                }
            }
            if v > 0.0 {
                let jitter = (next() % 21) as f32 - 10.0;
                m[r * 32 + c] = (v + jitter).clamp(5.0, 255.0) as u8;
            }
        }
    }
    m
}

pub fn hex(b: &[u8]) -> String {
    const H: &[u8; 16] = b"0123456789ABCDEF";
    let mut s = String::with_capacity(b.len() * 2);
    for &x in b {
        s.push(H[(x >> 4) as usize] as char);
        s.push(H[(x & 15) as usize] as char);
    }
    s
}

pub fn unhex(s: &str) -> Option<Vec<u8>> {
    let t: String = s.chars().filter(|c| !c.is_whitespace()).collect();
    if !t.len().is_multiple_of(2) {
        return None;
    }
    (0..t.len()).step_by(2).map(|i| u8::from_str_radix(t.get(i..i + 2)?, 16).ok()).collect()
}

fn js(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| "\"\"".into())
}

/// 上行报文（发到 `/server/4g`）。字段顺序和 DeskBoxSim 的模板一样
pub fn uplink(pkg: &str, command: &str, seq: &str, imei: &str, ts: u64, data: &str) -> String {
    format!(
        "{{\"PkgType\":{},\"Command\":{},\"Seq\":{},\"IMEI\":{},\"Timestamp\":\"{ts}\",\"DataSum\":{}}}",
        js(pkg),
        js(command),
        js(seq),
        js(imei),
        js(data)
    )
}

/// 0x30 透传：DataSum 是 A 板帧数据区的十六进制
pub fn passthrough(imei: &str, ts: u64, payload: &[u8]) -> String {
    uplink("Passthrough", "0x30", "0", imei, ts, &hex(payload))
}

/// 业务心跳（30 秒一次）
pub fn heartbeat(imei: &str, ts: u64) -> String {
    uplink("NonPassthrough", "0x25", "0", imei, ts, "heartbeat")
}

/// 设备信息（0x25）：连上之后报一次，云端来查询时也回它（Seq 回填对方的）
pub fn device_info(imei: &str, ts: u64, seq: &str, version: &str, ip_tail: u32) -> String {
    let inner = format!(
        "{{\"Version\":{},\"IP\":\"192.168.1.{}\",\"RSSI\":\"-55\",\"DeviceID\":{},\"Platform\":\"ESP32-S3\",\"Network\":\"WiFi\"}}",
        js(version),
        ip_tail % 254 + 1,
        js(imei)
    );
    uplink("NonPassthrough", "0x25", seq, imei, ts, &inner)
}

/// 云端下行（`/sensor/<设备ID>`）里设备要处理的几种
#[derive(Debug, Clone, PartialEq)]
pub enum Downlink {
    /// 查询设备信息（NonPassthrough 0x25）
    Query { seq: String },
    /// 参数下发：透传的数据是 `FC id val`
    Param { id: u8, value: u8 },
    /// 别的透传（原样转给 A 板）
    Passthrough { command: String, seq: String, data: Vec<u8> },
    /// 认不出来的
    Other(String),
}

pub fn parse_downlink(payload: &[u8]) -> Downlink {
    let text = String::from_utf8_lossy(payload);
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else {
        return Downlink::Other("不是 JSON".into());
    };
    let get = |k: &str| match v.get(k) {
        Some(serde_json::Value::String(s)) => s.clone(),
        Some(serde_json::Value::Null) | None => String::new(),
        Some(x) => x.to_string(),
    };
    let pkg = get("PkgType");
    let cmd = get("Command");
    let seq = get("Seq");
    if pkg == "NonPassthrough" && cmd.eq_ignore_ascii_case("0x25") {
        return Downlink::Query { seq };
    }
    if pkg == "Passthrough" {
        let data = unhex(&get("DataSum")).unwrap_or_default();
        if data.len() == 3 && data[0] == 0xFC {
            return Downlink::Param { id: data[1], value: data[2] };
        }
        return Downlink::Passthrough { command: cmd, seq, data };
    }
    Downlink::Other(format!("PkgType={pkg} Command={cmd}"))
}

/// 参数下发表（`FC id val`）的名字，id 0x00–0x16
pub fn param_name(id: u8) -> &'static str {
    const N: [&str; 23] = [
        "离床阈值 threshold_factor",
        "持续在床时长 continuous_on_bed_duration_minutes",
        "解除坐床边报警时长 unlock_sitting_alarm_duration_minutes",
        "SOS 峰值门限 sos_peak_threshold",
        "上床点数门限 points_threshold_in",
        "最少 SOS 序列 min_sos_sequence",
        "呼吸检测模式 breath_detect_mode",
        "形态学开关 strel_switch",
        "滤波开关 filter_switch",
        "体动门限 body_movement_threshold",
        "离床触发步数 step_leavebed_trigger",
        "SOS 屏蔽区 sos_disable_area[0]",
        "SOS 屏蔽区 sos_disable_area[1]",
        "坐床边区域 sitting_area[0]",
        "坐床边区域 sitting_area[1]",
        "离床屏蔽区 leave_bed_disable_area[0]",
        "离床屏蔽区 leave_bed_disable_area[1]",
        "小物体尺寸 small_object_size[0]",
        "小物体尺寸 small_object_size[1]",
        "头脚区域 head_foot_area[0]",
        "头脚区域 head_foot_area[1]",
        "边缘对齐比例 edge_align_ratio",
        "呼吸门限 breath_th",
    ];
    N.get(id as usize).copied().unwrap_or("（表里没有的参数）")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id() -> DeviceId {
        DeviceId::parse("A1B2C3D4E5F6").unwrap()
    }

    #[test]
    fn device_ids_parse_and_count_up() {
        assert_eq!(id().text(), "A1B2C3D4E5F6");
        assert_eq!(DeviceId::parse("a1:b2:c3:d4:e5:f6"), Some(id()));
        assert!(DeviceId::parse("A1B2C3D4E5").is_none());
        assert!(DeviceId::parse("A1B2C3D4E5FG").is_none());
        let z = DeviceId::parse("0000000000FF").unwrap();
        assert_eq!(z.nth(1).text(), "000000000100");
        assert_eq!(DeviceId::parse("FFFFFFFFFFFF").unwrap().nth(1).text(), "000000000000");
    }

    #[test]
    fn realtime_frame_puts_every_field_where_the_firmware_does() {
        let s = Sensor { rate: 17, stroke_risk: 2, onbed_ratio: 70, state_in_bed: 1, body_movement: 3, sos_flag: 1, current_threshold: 31, leave_sensitivity: 4, sitting_sensitivity: 5, merged_alarm: 10, alarm_counter: 6, runtime: 7, body_movement_flag: 1, breath_th: 8, ..Sensor::default() };
        let f = realtime(&s, id());
        assert_eq!(f.len(), 56);
        assert_eq!(&f[..7], &[0, 17, 2, 70, 1, 3, 1]);
        assert_eq!(&f[7..13], &[0xA1, 0xB2, 0xC3, 0xD4, 0xE5, 0xF6]);
        assert_eq!(&f[13..18], &[31, 4, 5, 10, 6]);
        assert_eq!(f[21], 7);
        assert_eq!(f[46], 0);
        assert_eq!(f[48], 1, "实时帧的体动标志在 reserved[2]");
        assert_eq!(f[49], 8, "breath_th 在 reserved[3]");
    }

    #[test]
    fn minute_and_alarm_frames_carry_the_matrix() {
        let s = Sensor { body_movement_flag: 1, rate_minute: 15, awake_state: 2, onbed_ratio_minute: 61, onbed_state: 1, merged_alarm: 14, state_in_bed: 0, ..Sensor::default() };
        let m = matrix(Pattern::Supine, 1);
        let f = minute(&s, id(), &m);
        assert_eq!(f.len(), 1108);
        assert_eq!(f[0], 1);
        assert_eq!(f[46], 1, "分钟帧的体动标志在 reserved[0]");
        assert_eq!(f[48], 0);
        assert_eq!(&f[56..60], &[66, 2, 61, 1]);
        assert_eq!(&f[60..1084], &m[..]);
        assert_eq!(f[1084], 15);
        assert_eq!(&f[1105..], &[5, 1, 2]);
        let a = alarm(&s, &m);
        assert_eq!(a.len(), 1029);
        assert_eq!(&a[..2], &[2, 66]);
        assert_eq!(&a[2..1026], &m[..]);
        assert_eq!(&a[1026..], &[0, 14, 1]);
        assert!(alarm_due(&s));
        assert!(!alarm_due(&Sensor { merged_alarm: 11, ..s }));
    }

    #[test]
    fn matrices_look_like_a_person_and_wiggle() {
        assert!(matrix(Pattern::Empty, 3).iter().all(|&x| x == 0));
        let a = matrix(Pattern::Supine, 1);
        let b = matrix(Pattern::Supine, 2);
        assert!(a.iter().filter(|&&x| x > 0).count() > 150);
        assert_ne!(a, b);
        // 中间（躯干）比角落重
        assert!(a[18 * 32 + 16] > 100 && a[0] == 0);
    }

    #[test]
    fn messages_match_the_templates() {
        assert_eq!(heartbeat("A1B2C3D4E5F6", 1700000000), r#"{"PkgType":"NonPassthrough","Command":"0x25","Seq":"0","IMEI":"A1B2C3D4E5F6","Timestamp":"1700000000","DataSum":"heartbeat"}"#);
        assert_eq!(passthrough("X", 5, &[0, 0xAB]), r#"{"PkgType":"Passthrough","Command":"0x30","Seq":"0","IMEI":"X","Timestamp":"5","DataSum":"00AB"}"#);
        let info = device_info("X", 5, "7", "0.3.1", 0);
        let v: serde_json::Value = serde_json::from_str(&info).unwrap();
        assert_eq!(v["Seq"], "7");
        let inner: serde_json::Value = serde_json::from_str(v["DataSum"].as_str().unwrap()).unwrap();
        assert_eq!(inner["DeviceID"], "X");
        assert_eq!(inner["IP"], "192.168.1.1");
    }

    #[test]
    fn downlinks_are_recognised() {
        assert_eq!(parse_downlink(br#"{"PkgType":"NonPassthrough","Command":"0x25","Seq":"1","DataSum":""}"#), Downlink::Query { seq: "1".into() });
        assert_eq!(parse_downlink(br#"{"PkgType":"Passthrough","Command":"0x30","Seq":"1","DataSum":"FC1606"}"#), Downlink::Param { id: 0x16, value: 6 });
        assert_eq!(
            parse_downlink(br#"{"PkgType":"Passthrough","Command":"0x60","Seq":"1","DataSum":"0102030405"}"#),
            Downlink::Passthrough { command: "0x60".into(), seq: "1".into(), data: vec![1, 2, 3, 4, 5] }
        );
        assert!(matches!(parse_downlink(b"nope"), Downlink::Other(_)));
        assert_eq!(param_name(0x16), "呼吸门限 breath_th");
        assert_eq!(unhex("0a ff"), Some(vec![10, 255]));
        assert_eq!(unhex("0"), None);
    }
}
