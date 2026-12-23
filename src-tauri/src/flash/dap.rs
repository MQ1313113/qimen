// CMSIS-DAP（v1，USB HID）+ SWD：探针命令、ADI（DP/AP、MEM-AP）、Cortex-M 调试寄存器。
// 协议细节见原烧录工具 docs/设计文档.md §3；这里和原工具用的 dapjs 行为一致，另外补了两处：
// ①传输出错时把 ack（WAIT/FAULT/NO_ACK）和完成个数一起报出来（dapjs 只报 count mismatch，现场看不出原因）；
// ②读请求后面不带数据字节（照 CMSIS-DAP 规范）。

use std::time::{Duration, Instant};

/// 和探针之间的一问一答：发一个命令包，收一个回应包。真探针是 HID，测试里是假的。
pub trait Probe: Send {
    /// 一个包最多多少字节（不含 HID 的 Report ID）
    fn packet_size(&self) -> usize;
    fn set_packet_size(&mut self, n: usize);
    fn exchange(&mut self, req: &[u8]) -> Result<Vec<u8>, String>;
}

// ---------- 真探针：hidapi ----------

pub struct HidProbe {
    dev: hidapi::HidDevice,
    packet: usize,
}

impl HidProbe {
    pub fn open(api: &hidapi::HidApi, path: &std::ffi::CStr) -> Result<Self, String> {
        let dev = api.open_path(path).map_err(|e| format!("打不开探针：{e}（被别的程序占用时请先关掉它，例如 Keil、浏览器里的烧录页面）"))?;
        let _ = dev.set_blocking_mode(true);
        let mut p = HidProbe { dev, packet: 64 };
        // 丢掉上一次没读走的回应（上一个程序中途退出时会留下）
        let mut junk = [0u8; 1100];
        while let Ok(n) = p.dev.read_timeout(&mut junk, 0) {
            if n == 0 {
                break;
            }
        }
        p.packet = 64;
        Ok(p)
    }
}

impl Probe for HidProbe {
    fn packet_size(&self) -> usize {
        self.packet
    }
    fn set_packet_size(&mut self, n: usize) {
        self.packet = n;
    }
    fn exchange(&mut self, req: &[u8]) -> Result<Vec<u8>, String> {
        // 写报告时第一个字节是 Report ID（CMSIS-DAP 不用编号报告，填 0），后面补满一个包
        let mut buf = vec![0u8; self.packet + 1];
        let n = req.len().min(self.packet);
        buf[1..1 + n].copy_from_slice(&req[..n]);
        self.dev.write(&buf).map_err(|e| format!("探针写入失败：{e}（探针被拔掉了？）"))?;
        let mut rsp = vec![0u8; self.packet.max(64) + 64];
        let got = self.dev.read_timeout(&mut rsp, 3000).map_err(|e| format!("探针读取失败：{e}"))?;
        if got == 0 {
            return Err("探针无响应（HID 读超时）".into());
        }
        rsp.truncate(got);
        Ok(rsp)
    }
}

// ---------- CMSIS-DAP 命令 ----------

const DAP_INFO: u8 = 0x00;
const DAP_CONNECT: u8 = 0x02;
const DAP_DISCONNECT: u8 = 0x03;
const DAP_TRANSFER_CONFIGURE: u8 = 0x04;
const DAP_TRANSFER: u8 = 0x05;
const DAP_TRANSFER_BLOCK: u8 = 0x06;
const DAP_WRITE_ABORT: u8 = 0x08;
const DAP_SWJ_CLOCK: u8 = 0x11;
const DAP_SWJ_SEQUENCE: u8 = 0x12;

// DP / AP 寄存器（地址的 A[3:2]）
const DP_DPIDR: u8 = 0x0;
const DP_ABORT: u8 = 0x0;
const DP_CTRL_STAT: u8 = 0x4;
const DP_SELECT: u8 = 0x8;
const AP_CSW: u8 = 0x0;
const AP_TAR: u8 = 0x4;
const AP_DRW: u8 = 0xC;

const PORT_DP: u8 = 0;
const PORT_AP: u8 = 1;
const READ: u8 = 2;
const WRITE: u8 = 0;

/// 32 位访问 + 单次自增 + DbgSwEnable + HPROT1 + MasterType
const CSW_WORD: u32 = 0x2300_0052;

// Cortex-M 调试寄存器
pub const DHCSR: u32 = 0xE000_EDF0;
const DCRSR: u32 = 0xE000_EDF4;
const DCRDR: u32 = 0xE000_EDF8;
const S_REGRDY: u32 = 1 << 16;

#[derive(Clone, Copy)]
struct Op {
    port: u8,
    mode: u8,
    reg: u8,
    value: u32,
}

fn ack_name(ack: u8) -> String {
    match ack & 0x7 {
        1 => "OK".into(),
        2 => "WAIT（目标忙）".into(),
        4 => "FAULT（访问出错）".into(),
        7 => "NO_ACK（目标没有应答：没电 / 接线松了 / 芯片被复位了）".into(),
        other => format!("0x{other:x}"),
    }
}

/// 一个连上了的 SWD 目标（AP#0 是 MEM-AP）
pub struct Swd {
    probe: Box<dyn Probe>,
    clock_hz: u32,
    csw: Option<u32>,
    select: Option<u32>,
    /// 探针报的包大小、固件版本（给界面看）
    pub info: ProbeDetails,
}

#[derive(Debug, Clone, Default, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProbeDetails {
    pub packet_size: usize,
    pub packet_count: u32,
    pub firmware: String,
    pub dpidr: u32,
}

impl Swd {
    pub fn new(probe: Box<dyn Probe>, clock_hz: u32) -> Self {
        Swd { probe, clock_hz, csw: None, select: None, info: ProbeDetails::default() }
    }

    fn send(&mut self, cmd: u8, data: &[u8]) -> Result<Vec<u8>, String> {
        let mut req = Vec::with_capacity(data.len() + 1);
        req.push(cmd);
        req.extend_from_slice(data);
        let rsp = self.probe.exchange(&req)?;
        if rsp.first() != Some(&cmd) {
            return Err(format!("探针回应不对：发的命令 0x{cmd:02x}，回的是 0x{:02x}", rsp.first().copied().unwrap_or(0)));
        }
        Ok(rsp)
    }

    fn send_ok(&mut self, cmd: u8, data: &[u8]) -> Result<(), String> {
        let rsp = self.send(cmd, data)?;
        if rsp.get(1) != Some(&0) {
            return Err(format!("探针命令 0x{cmd:02x} 执行失败（状态 0x{:02x}）", rsp.get(1).copied().unwrap_or(0xff)));
        }
        Ok(())
    }

    fn dap_info(&mut self, id: u8) -> Result<Vec<u8>, String> {
        let rsp = self.send(DAP_INFO, &[id])?;
        let len = rsp.get(1).copied().unwrap_or(0) as usize;
        Ok(rsp.get(2..2 + len).map(|s| s.to_vec()).unwrap_or_default())
    }

    fn clear_abort(&mut self) {
        let _ = self.send(DAP_WRITE_ABORT, &[0, 0x1E, 0, 0, 0]);
    }

    fn swj_sequence(&mut self, bits: u8, data: &[u8]) -> Result<(), String> {
        let mut d = vec![bits];
        d.extend_from_slice(data);
        self.send_ok(DAP_SWJ_SEQUENCE, &d)
    }

    /// 握手：设时钟、进 SWD、线路复位、读 DPIDR、上电调试域
    pub fn connect(&mut self) -> Result<(), String> {
        if let Ok(v) = self.dap_info(0xFF)
            && v.len() >= 2
        {
            let n = u16::from_le_bytes([v[0], v[1]]) as usize;
            if (64..=1024).contains(&n) {
                self.probe.set_packet_size(n);
            }
        }
        self.info.packet_size = self.probe.packet_size();
        if let Ok(v) = self.dap_info(0xFE)
            && let Some(&c) = v.first()
        {
            self.info.packet_count = c as u32;
        }
        if let Ok(v) = self.dap_info(0x04) {
            self.info.firmware = String::from_utf8_lossy(&v).trim_end_matches('\0').to_string();
        }
        self.reconnect()
    }

    /// 重新握手（复位后 SWD 掉线时用），不重新问探针信息
    pub fn reconnect(&mut self) -> Result<(), String> {
        self.csw = None;
        self.select = None;
        self.send_ok(DAP_SWJ_CLOCK, &self.clock_hz.to_le_bytes())?;
        let rsp = self.send(DAP_CONNECT, &[1])?;
        if rsp.get(1) != Some(&1) {
            return Err("探针不支持 SWD 模式（DAP_Connect 失败）".into());
        }
        self.send_ok(DAP_TRANSFER_CONFIGURE, &[0, 100, 0, 0, 0])?;
        // 线路复位并切到 SWD：56 个 1 → 0xE79E（低位先发）→ 56 个 1 → 8 个 0
        self.swj_sequence(56, &[0xFF; 7])?;
        self.swj_sequence(16, &[0x9E, 0xE7])?;
        self.swj_sequence(56, &[0xFF; 7])?;
        self.swj_sequence(8, &[0x00])?;
        let dpidr = self
            .transfer(&[Op { port: PORT_DP, mode: READ, reg: DP_DPIDR, value: 0 }])
            .map_err(|e| format!("读不到 DPIDR，目标没有应答：{e}。请检查 SWDIO / SWCLK / GND 接线和目标板供电，或者把 SWD 时钟降到 1 MHz"))?[0];
        self.info.dpidr = dpidr;
        self.transfer(&[
            Op { port: PORT_DP, mode: WRITE, reg: DP_ABORT, value: 0x1E },
            Op { port: PORT_DP, mode: WRITE, reg: DP_SELECT, value: 0 },
            Op { port: PORT_DP, mode: WRITE, reg: DP_CTRL_STAT, value: 0x5000_0000 },
        ])?;
        self.select = Some(0);
        let t0 = Instant::now();
        loop {
            let s = self.transfer(&[Op { port: PORT_DP, mode: READ, reg: DP_CTRL_STAT, value: 0 }])?[0];
            if s & 0xA000_0000 == 0xA000_0000 {
                break;
            }
            if t0.elapsed() > Duration::from_secs(1) {
                return Err("调试域上电超时（CTRL/STAT 没有回 ACK）".into());
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        Ok(())
    }

    pub fn disconnect(&mut self) {
        let _ = self.send(DAP_DISCONNECT, &[]);
    }

    /// DAP_Transfer：一批读写，返回读到的值。出错时报 ack 和完成个数，并清除粘滞错误。
    fn transfer(&mut self, ops: &[Op]) -> Result<Vec<u32>, String> {
        let mut out = Vec::new();
        let cap = self.probe.packet_size();
        let mut i = 0;
        while i < ops.len() {
            // 一个包里放得下几个：请求 3 字节头；写 5 字节、读 1 字节。回应 3 字节头，每个读 4 字节
            let mut req_len = 3;
            let mut rsp_len = 3;
            let mut j = i;
            while j < ops.len() && j - i < 255 {
                let (rq, rs) = if ops[j].mode == READ { (1, 4) } else { (5, 0) };
                if req_len + rq > cap || rsp_len + rs > cap {
                    break;
                }
                req_len += rq;
                rsp_len += rs;
                j += 1;
            }
            let batch = &ops[i..j];
            let mut data = vec![0u8, batch.len() as u8];
            for op in batch {
                data.push(op.port | op.mode | (op.reg & 0x0C));
                if op.mode != READ {
                    data.extend_from_slice(&op.value.to_le_bytes());
                }
            }
            let rsp = self.send(DAP_TRANSFER, &data)?;
            let done = rsp.get(1).copied().unwrap_or(0) as usize;
            let ack = rsp.get(2).copied().unwrap_or(0);
            if done != batch.len() || ack & 0x7 != 1 || ack & 0x8 != 0 {
                self.clear_abort();
                let proto = if ack & 0x8 != 0 { "，协议错误" } else { "" };
                return Err(format!("SWD 传输失败：ack={}{proto}（完成 {done}/{}）", ack_name(ack), batch.len()));
            }
            let reads = batch.iter().filter(|o| o.mode == READ).count();
            for k in 0..reads {
                let o = 3 + k * 4;
                let w = rsp.get(o..o + 4).ok_or("探针回应太短")?;
                out.push(u32::from_le_bytes([w[0], w[1], w[2], w[3]]));
            }
            i = j;
        }
        Ok(out)
    }

    fn ap_setup(&mut self, addr: u32) -> Vec<Op> {
        let mut ops = Vec::new();
        if self.select != Some(0) {
            ops.push(Op { port: PORT_DP, mode: WRITE, reg: DP_SELECT, value: 0 });
            self.select = Some(0);
        }
        if self.csw != Some(CSW_WORD) {
            ops.push(Op { port: PORT_AP, mode: WRITE, reg: AP_CSW, value: CSW_WORD });
            self.csw = Some(CSW_WORD);
        }
        ops.push(Op { port: PORT_AP, mode: WRITE, reg: AP_TAR, value: addr });
        ops
    }

    fn transfer_reset_cache(&mut self, ops: &[Op]) -> Result<Vec<u32>, String> {
        let r = self.transfer(ops);
        if r.is_err() {
            // 出错之后 CSW / SELECT 的实际值不一定是缓存的那个，下次重新写
            self.csw = None;
            self.select = None;
        }
        r
    }

    pub fn read32(&mut self, addr: u32) -> Result<u32, String> {
        let mut ops = self.ap_setup(addr);
        ops.push(Op { port: PORT_AP, mode: READ, reg: AP_DRW, value: 0 });
        Ok(self.transfer_reset_cache(&ops)?[0])
    }

    pub fn write32(&mut self, addr: u32, value: u32) -> Result<(), String> {
        let mut ops = self.ap_setup(addr);
        ops.push(Op { port: PORT_AP, mode: WRITE, reg: AP_DRW, value });
        self.transfer_reset_cache(&ops).map(|_| ())
    }

    /// 连续读 `words` 个字。调用方保证不跨 1KB 边界（TAR 自增在 1KB 回绕）
    pub fn read_block(&mut self, addr: u32, words: usize) -> Result<Vec<u32>, String> {
        let setup = self.ap_setup(addr);
        self.transfer_reset_cache(&setup)?;
        let per = ((self.probe.packet_size() - 5) / 4).max(1);
        let mut out = Vec::with_capacity(words);
        while out.len() < words {
            let n = (words - out.len()).min(per);
            let mut d = vec![0u8];
            d.extend_from_slice(&(n as u16).to_le_bytes());
            d.push(PORT_AP | READ | AP_DRW);
            let rsp = self.send(DAP_TRANSFER_BLOCK, &d)?;
            let done = u16::from_le_bytes([rsp.get(1).copied().unwrap_or(0), rsp.get(2).copied().unwrap_or(0)]) as usize;
            let ack = rsp.get(3).copied().unwrap_or(0);
            if done != n || ack & 0x7 != 1 {
                self.clear_abort();
                self.csw = None;
                self.select = None;
                return Err(format!("SWD 块读取失败：ack={}（完成 {done}/{n}）@0x{addr:08x}", ack_name(ack)));
            }
            for k in 0..n {
                let o = 4 + k * 4;
                let w = rsp.get(o..o + 4).ok_or("探针回应太短")?;
                out.push(u32::from_le_bytes([w[0], w[1], w[2], w[3]]));
            }
        }
        Ok(out)
    }

    /// 连续写。调用方保证不跨 1KB 边界
    pub fn write_block(&mut self, addr: u32, values: &[u32]) -> Result<(), String> {
        let setup = self.ap_setup(addr);
        self.transfer_reset_cache(&setup)?;
        let per = ((self.probe.packet_size() - 5) / 4).max(1);
        for chunk in values.chunks(per) {
            let mut d = vec![0u8];
            d.extend_from_slice(&(chunk.len() as u16).to_le_bytes());
            d.push(PORT_AP | WRITE | AP_DRW);
            for w in chunk {
                d.extend_from_slice(&w.to_le_bytes());
            }
            let rsp = self.send(DAP_TRANSFER_BLOCK, &d)?;
            let done = u16::from_le_bytes([rsp.get(1).copied().unwrap_or(0), rsp.get(2).copied().unwrap_or(0)]) as usize;
            let ack = rsp.get(3).copied().unwrap_or(0);
            if done != chunk.len() || ack & 0x7 != 1 {
                self.clear_abort();
                self.csw = None;
                self.select = None;
                return Err(format!("SWD 块写入失败：ack={}（完成 {done}/{}）@0x{addr:08x}", ack_name(ack), chunk.len()));
            }
        }
        Ok(())
    }

    pub fn read_reg(&mut self, reg: u32) -> Result<u32, String> {
        self.write32(DCRSR, reg)?;
        for _ in 0..10 {
            if self.read32(DHCSR)? & S_REGRDY != 0 {
                return self.read32(DCRDR);
            }
        }
        Err(format!("读内核寄存器 {reg} 超时（S_REGRDY 不置位）"))
    }

    pub fn write_reg(&mut self, reg: u32, value: u32) -> Result<(), String> {
        self.write32(DCRDR, value)?;
        self.write32(DCRSR, reg | (1 << 16))?;
        for _ in 0..10 {
            if self.read32(DHCSR)? & S_REGRDY != 0 {
                return Ok(());
            }
        }
        Err(format!("写内核寄存器 {reg} 超时（S_REGRDY 不置位）"))
    }
}

/// CPUID 的 PartNo → 内核名
pub fn core_name(cpuid: u32) -> String {
    let part = (cpuid >> 4) & 0xfff;
    match part {
        0xc20 => "Cortex-M0".into(),
        0xc60 => "Cortex-M0+".into(),
        0xc23 => "Cortex-M3".into(),
        0xc24 => "Cortex-M4".into(),
        0xc27 => "Cortex-M7".into(),
        0xd20 => "Cortex-M23".into(),
        0xd21 => "Cortex-M33".into(),
        _ => format!("未知内核（0x{part:x}）"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    /// 假探针：记下每个请求，按脚本回应
    type Reply = Box<dyn FnMut(&[u8]) -> Vec<u8> + Send>;
    struct Fake {
        sent: Arc<Mutex<Vec<Vec<u8>>>>,
        reply: Reply,
    }
    impl Probe for Fake {
        fn packet_size(&self) -> usize {
            64
        }
        fn set_packet_size(&mut self, _n: usize) {}
        fn exchange(&mut self, req: &[u8]) -> Result<Vec<u8>, String> {
            self.sent.lock().unwrap().push(req.to_vec());
            Ok((self.reply)(req))
        }
    }

    #[test]
    fn read_requests_carry_no_data_bytes() {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let fake = Fake {
            sent: sent.clone(),
            reply: Box::new(|req| {
                // 两个写 + 一个读 → 回 3 个完成、ack OK、一个字
                let count = req[2];
                let mut r = vec![DAP_TRANSFER, count, 1];
                r.extend_from_slice(&0x1234_5678u32.to_le_bytes());
                r
            }),
        };
        let mut swd = Swd::new(Box::new(fake), 1_000_000);
        let v = swd.read32(0x2000_0000).unwrap();
        assert_eq!(v, 0x1234_5678);
        let req = sent.lock().unwrap()[0].clone();
        // [05, idx, count=4 (SELECT, CSW, TAR, DRW 读), ...]
        assert_eq!(req[0], DAP_TRANSFER);
        assert_eq!(req[2], 4);
        // 3 个写各 5 字节 + 1 个读 1 字节 = 16，加头 3
        assert_eq!(req.len(), 3 + 16);
        assert_eq!(*req.last().unwrap(), PORT_AP | READ | AP_DRW);
        // 第二次读同一类地址：SELECT、CSW 已缓存，只写 TAR + 读 DRW
        swd.read32(0x2000_0004).unwrap();
        let req = sent.lock().unwrap()[1].clone();
        assert_eq!(req[2], 2);
    }

    #[test]
    fn transfer_errors_name_the_ack() {
        let fake = Fake {
            sent: Arc::new(Mutex::new(Vec::new())),
            reply: Box::new(|req| if req[0] == DAP_TRANSFER { vec![DAP_TRANSFER, 2, 7] } else { vec![req[0], 0] }),
        };
        let mut swd = Swd::new(Box::new(fake), 1_000_000);
        let e = swd.read32(0).unwrap_err();
        assert!(e.contains("NO_ACK"), "{e}");
        assert!(e.contains("完成 2/4"), "{e}");
    }

    #[test]
    fn core_names() {
        assert_eq!(core_name(0x410F_C241), "Cortex-M4");
        assert_eq!(core_name(0x410C_C601), "Cortex-M0+");
    }
}
