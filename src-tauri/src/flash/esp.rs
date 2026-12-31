// 乐鑫模组串口烧录。底层用乐鑫官方的 espflash 库（和 esptool 同一套 ROM 引导协议、同一个 stub）。
// 流程对齐官方 Flash Download Tool 的 START：复位进下载模式并同步 → 读芯片 / Flash 信息 → 压缩写入 + 每段 MD5 校验 → 复位运行。
// 地址识别等规则照搬原烧录工具 src/esp/esp.ts。

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use espflash::connection::{Connection, ResetAfterOperation, ResetBeforeOperation};
use espflash::command::Command;
use espflash::flasher::Flasher;
use espflash::image_format::Segment;
use espflash::target::{Chip, ProgressCallbacks};
use serde::{Deserialize, Serialize};
use serialport::{SerialPortType, UsbPortInfo};

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SerialPortEntry {
    pub path: String,
    /// 给人看的名字：CH340 / CP210x / ESP USB …
    pub label: String,
    pub vid: Option<u16>,
    pub pid: Option<u16>,
}

fn vendor_name(vid: u16) -> &'static str {
    match vid {
        0x1a86 => "CH340/CH343",
        0x10c4 => "CP210x",
        0x0403 => "FTDI",
        0x303a => "ESP USB",
        0x067b => "PL2303",
        _ => "USB 串口",
    }
}

/// macOS 自带的两个虚拟口：蓝牙接入口、内核调试口。不是真的串口设备，列在「串口」里只会让人以为插着东西（还会被自动选中）
fn is_virtual_port(name: &str) -> bool {
    matches!(name.rsplit('/').next().unwrap_or(name), "cu.Bluetooth-Incoming-Port" | "cu.debug-console")
}

/// 把系统列出来的串口整理成给界面用的清单（`list_ports` 和单元测试共用）
fn port_entries(ports: Vec<serialport::SerialPortInfo>) -> Vec<SerialPortEntry> {
    let mut out = Vec::new();
    for p in ports {
        // macOS 上同一个口有 /dev/tty.* 和 /dev/cu.* 两个，只留 cu（打开 tty 会等 DCD 信号卡住）
        if cfg!(target_os = "macos") && p.port_name.starts_with("/dev/tty.") {
            continue;
        }
        if is_virtual_port(&p.port_name) {
            continue;
        }
        let (label, vid, pid) = match &p.port_type {
            SerialPortType::UsbPort(u) => {
                let product = u.product.clone().unwrap_or_default();
                let base = vendor_name(u.vid);
                let name = if product.is_empty() { base.to_string() } else { format!("{base} · {product}") };
                (format!("{name}（{:04X}:{:04X}）", u.vid, u.pid), Some(u.vid), Some(u.pid))
            }
            SerialPortType::BluetoothPort => ("蓝牙串口".into(), None, None),
            SerialPortType::PciPort => ("串口（PCI）".into(), None, None),
            SerialPortType::Unknown => ("串口".into(), None, None),
        };
        out.push(SerialPortEntry { path: p.port_name, label, vid, pid });
    }
    // USB 串口排前面（模组几乎都是 USB 转串口），蓝牙那类排后面
    out.sort_by_key(|e| (e.vid.is_none(), e.path.clone()));
    out
}

/// 把 `extra` 里 `listed` 没有的口补进去（按路径去重）
fn merge_missing(listed: &mut Vec<serialport::SerialPortInfo>, extra: Vec<serialport::SerialPortInfo>) {
    let have: std::collections::HashSet<String> = listed.iter().map(|p| p.port_name.clone()).collect();
    for p in extra {
        if !have.contains(&p.port_name) {
            listed.push(p);
        }
    }
}

/// macOS 的 /dev/cu.*（IOKit 没列出来的口也带上；蓝牙 / 调试口不要）
#[cfg(target_os = "macos")]
fn dev_cu_ports() -> Vec<serialport::SerialPortInfo> {
    let mut out = Vec::new();
    if let Ok(rd) = std::fs::read_dir("/dev") {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with("cu.") {
                let path = format!("/dev/{name}");
                if !is_virtual_port(&path) {
                    out.push(serialport::SerialPortInfo { port_name: path, port_type: SerialPortType::Unknown });
                }
            }
        }
    }
    out
}

/// 列出串口
pub fn list_ports() -> Result<Vec<SerialPortEntry>, String> {
    let mut ports = match serialport::available_ports() {
        Ok(p) => p,
        Err(e) => {
            // macOS 上 IOKit 枚举出错时退回看 /dev/cu.*，总比一个口都列不出来强
            #[cfg(target_os = "macos")]
            {
                let extra = dev_cu_ports();
                if !extra.is_empty() {
                    return Ok(port_entries(extra));
                }
            }
            return Err(format!("列不出串口：{e}"));
        }
    };
    // macOS 上 IOKit 没列出来、但 /dev/cu.* 确实存在的口也带上（用户报「读不到我的串口」时的兜底）
    #[cfg(target_os = "macos")]
    merge_missing(&mut ports, dev_cu_ports());
    Ok(port_entries(ports))
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EspInfo {
    /// ESP32 / ESP32-C3 …（地址识别按它）
    pub chip_name: String,
    /// 含版本的完整描述
    pub chip: String,
    pub mac: String,
    pub features: String,
    pub crystal: String,
    pub flash_size: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EspFile {
    pub name: String,
    pub path: String,
    pub address: u32,
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EspOptions {
    pub baud: u32,
    /// None = 按固件里的设置（DoNotChgBin）
    pub flash_mode: Option<u8>,
    pub flash_freq: Option<u8>,
    pub erase_all: bool,
}

/// 文件内容：ESP 镜像头 0xE9 且 0x8000 处有分区表（0xAA50）→ 合并好的完整固件，烧到 0x0
pub fn is_merged_image(d: &[u8]) -> bool {
    d.len() > 0x8002 && d[0] == 0xe9 && d[0x8000] == 0xaa && d[0x8001] == 0x50
}

/// 分区表本身（以 0xAA50 开头，不超过 4KB）
pub fn is_partition_table(d: &[u8]) -> bool {
    d.len() >= 32 && d.len() <= 0x1000 && d[0] == 0xaa && d[1] == 0x50
}

/// 推断烧录地址：先看文件内容，再看文件名（ESP-IDF 默认布局）。
/// 只有经典 ESP32（含 SOLO-1 用的 ESP32-S0WD）bootloader 在 0x1000，C3 / S3 等在 0x0
pub fn guess_address(name: &str, chip_name: &str, data: Option<&[u8]>) -> Option<u32> {
    let n = name.to_lowercase();
    if let Some(d) = data {
        if is_merged_image(d) {
            return Some(0);
        }
        if is_partition_table(d) {
            return Some(0x8000);
        }
    }
    if n.contains("bootloader") {
        return Some(if chip_name == "ESP32" { 0x1000 } else { 0x0 });
    }
    if n.contains("partition") {
        return Some(0x8000);
    }
    if n.contains("ota_data") || n.contains("otadata") {
        return Some(0xd000);
    }
    if ["merged", "factory", "combined", "flash_image", "full"].iter().any(|k| n.contains(k)) {
        return Some(0);
    }
    if n.ends_with(".bin") {
        return Some(0x10000);
    }
    None
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EspFileProbe {
    pub size: u64,
    pub merged: bool,
    pub partition_table: bool,
    pub guess: Option<u32>,
    pub md5: String,
}

pub fn probe_file(path: &str, chip_name: &str) -> Result<EspFileProbe, String> {
    let data = std::fs::read(path).map_err(|e| format!("读不了文件 {path}：{e}"))?;
    let name = std::path::Path::new(path).file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    Ok(EspFileProbe {
        size: data.len() as u64,
        merged: is_merged_image(&data),
        partition_table: is_partition_table(&data),
        guess: guess_address(&name, chip_name, Some(&data)),
        md5: md5_hex(&data),
    })
}

fn md5_bytes(d: &[u8]) -> [u8; 16] {
    use md5::{Digest, Md5};
    let mut h = Md5::new();
    h.update(d);
    h.finalize().into()
}

fn md5_hex(d: &[u8]) -> String {
    md5_bytes(d).iter().map(|b| format!("{b:02x}")).collect()
}


fn chip_name(c: Chip) -> String {
    match c {
        Chip::Esp32 => "ESP32",
        Chip::Esp32c2 => "ESP32-C2",
        Chip::Esp32c3 => "ESP32-C3",
        Chip::Esp32c5 => "ESP32-C5",
        Chip::Esp32c6 => "ESP32-C6",
        Chip::Esp32c61 => "ESP32-C61",
        Chip::Esp32h2 => "ESP32-H2",
        Chip::Esp32h4 => "ESP32-H4",
        Chip::Esp32p4 => "ESP32-P4",
        Chip::Esp32s2 => "ESP32-S2",
        Chip::Esp32s3 => "ESP32-S3",
        Chip::Esp32s31 => "ESP32-S31",
        other => return format!("{other:?}"),
    }
    .into()
}

/// 出错时在做哪一步：同一句底层报错（超时、串口读写出错）在不同阶段的意思不一样
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Stage {
    /// 复位进下载模式、同步、加载 stub、提速
    Connect,
    /// 已经连上之后读芯片信息、擦除、写入、复位
    Working,
}

/// 把报错连同它的原因一层层拼出来。espflash 最外层只有一句 "Error while connecting to device"，
/// 真正的原因（哪条命令超时、串口读写出了什么错）在 source 里，不带上就没法判断
pub fn error_chain(e: &dyn std::error::Error) -> String {
    let mut s = e.to_string();
    let mut cur = e.source();
    while let Some(c) = cur {
        let t = c.to_string();
        if !t.is_empty() && !s.contains(&t) {
            s.push_str(" ← ");
            s.push_str(&t);
        }
        cur = c.source();
    }
    s
}

/// espflash 的报错翻成能照着做的话
pub fn explain(e: &espflash::Error, stage: Stage) -> String {
    explain_text(&error_chain(e), matches!(e, espflash::Error::VerifyFailed), stage)
}

fn explain_text(raw: &str, verify_failed: bool, stage: Stage) -> String {
    let low = raw.to_lowercase();
    if low.contains("permission denied") || low.contains("access is denied") || low.contains("resource busy") || low.contains("device or resource busy") {
        return format!("串口被占用或无法打开，请关闭其他串口软件（含官方烧录工具、串口助手）后重试。（{raw}）");
    }
    if verify_failed || low.contains("md5") || low.contains("verif") {
        return format!("写入后 MD5 校验不一致：地址可能填错、Flash 容量不够或线路干扰，可以降低波特率重试。（{raw}）");
    }
    if stage == Stage::Connect {
        if low.contains("connect") || low.contains("timeout") || low.contains("timed out") || low.contains("sync") || low.contains("boot mode") {
            return format!(
                "同步失败：请确认串口选对了、模组已上电；没有自动下载电路时先按住 BOOT（C3 为 IO9，ESP32 为 IO0）再上电或按 EN。必要时把 BAUD 降到 115200。（{raw}）"
            );
        }
        return raw.to_string();
    }
    // 已经连上了（芯片信息都读出来了）之后断的：不是 BOOT 键的问题，是通信中途断了
    let why = if low.contains("serial port not found") || low.contains("no such device") || low.contains("not configured") || low.contains("device not configured") {
        "串口在途中消失了（USB 断开过一下：线、接口或扩展坞接触不良，或者模组供电不够被复位）"
    } else if low.contains("timeout") || low.contains("timed out") {
        "模组在规定时间内没有回应（常见原因：供电不够、模组被复位、线太长 / 经过扩展坞时丢数据）"
    } else if low.contains("slip") || low.contains("framing") || low.contains("too large") {
        "收到的数据是乱的（线路干扰或丢数据）"
    } else {
        "和模组的通信中途断了"
    };
    format!(
        "{why}。模组的 Flash 现在可能只写了一部分，重新烧一次即可。可以先试：换一根短一点的数据线、直接插电脑（不经过扩展坞 / Hub）、关掉其他串口软件；用的是外接电源的板子要确认电源够。（{raw}）"
    )
}

/// 不是 USB 串口（或者查不到）：按普通 USB 转串口处理。
/// （serialport 的 usbportinfo-* 特性会给这个结构加字段；现在依赖树里没人打开它们，打开了这里会编译报错，到时补上）
fn unknown_usb() -> UsbPortInfo {
    UsbPortInfo { vid: 0, pid: 0, serial_number: None, manufacturer: None, product: None }
}

/// ESP 芯片自带的 USB 口（USB-Serial-JTAG）的 PID（VID 0x303A）
const USB_SERIAL_JTAG_PID: u16 = 0x1001;

/// 校验时每次让模组算多大一块的 MD5：块小进度才走得动，也不会像整段一次算那样等太久
const VERIFY_CHUNK: usize = 128 * 1024;
/// 一块的 MD5 最多等多久（128 KB 正常一秒内就回来）
const VERIFY_CHUNK_TIMEOUT: Duration = Duration::from_secs(20);

/// 一段数据按 VERIFY_CHUNK 切成 (段内偏移, 长度)
fn verify_chunks(len: usize) -> Vec<(usize, usize)> {
    (0..len).step_by(VERIFY_CHUNK).map(|o| (o, VERIFY_CHUNK.min(len - o))).collect()
}

pub struct Session {
    flasher: Flasher,
}

/// 打开串口、复位进下载模式、同步、加载 stub、（需要时）提速
pub fn open(path: &str, baud: u32) -> Result<Session, String> {
    let port = serialport::new(path, 115_200)
        .timeout(Duration::from_secs(3))
        .open_native()
        .map_err(|e| {
            let s = e.to_string();
            if s.to_lowercase().contains("busy") || s.to_lowercase().contains("denied") {
                format!("串口 {path} 被占用或无法打开，请关闭其他串口软件（含官方烧录工具）后重试")
            } else {
                format!("打不开串口 {path}：{s}")
            }
        })?;
    // espflash 按 USB 的 PID 选复位方式（ESP 原生 USB 口和 USB 转串口不一样），所以把系统报的 USB 信息原样交给它
    let info = serialport::available_ports()
        .ok()
        .and_then(|ps| ps.into_iter().find(|p| p.port_name == path))
        .and_then(|p| match p.port_type {
            SerialPortType::UsbPort(u) => Some(u),
            _ => None,
        })
        .unwrap_or_else(unknown_usb);
    // 写完之后不让 espflash 自己复位（NoResetNoStub），由 Session::reset 来做：
    // ESP 原生 USB 口（USB-Serial-JTAG，比如 C3 / S3 直接插 USB）一复位，系统里的串口就消失、重新出现，
    // espflash 的复位动作分几步拉 DTR / RTS，后几步碰到串口已经没了就报 "Error while connecting to device"——
    // 那时候数据早就写完、MD5 也对过了，页面却显示失败（2026-12-21 真机遇到）
    let conn = Connection::new(port, info, ResetAfterOperation::NoResetNoStub, ResetBeforeOperation::DefaultReset, 115_200);
    // verify = false：写完之后的 MD5 校验由 Session::verify 分块自己做（能报进度；库自己那次对 4 MB 只等约 33 秒，真机上等不到）
    let flasher = Flasher::connect(conn, true, false, false, None, Some(baud)).map_err(|e| explain(&e, Stage::Connect))?;
    Ok(Session { flasher })
}

impl Session {
    pub fn info(&mut self) -> Result<EspInfo, String> {
        let chip = self.flasher.chip();
        let d = self.flasher.device_info().map_err(|e| explain(&e, Stage::Working))?;
        let rev = d.revision.map(|(a, b)| format!("（revision v{a}.{b}）")).unwrap_or_default();
        Ok(EspInfo {
            chip_name: chip_name(chip),
            chip: format!("{}{rev}", chip_name(chip)),
            mac: d.mac_address.unwrap_or_default(),
            features: d.features.join(", "),
            crystal: d.crystal_frequency.to_string(),
            flash_size: d.flash_size.to_string().trim_start_matches('_').replace("MB", " MB").replace("KB", " KB"),
        })
    }

    pub fn erase_all(&mut self) -> Result<(), String> {
        self.flasher.erase_flash().map_err(|e| explain(&e, Stage::Working))
    }

    /// 写入、逐块校验 MD5、复位运行。返回要额外告诉用户的话（写入时报过错但校验全对之类）。
    /// `progress(第几个文件, 完成, 总数)` 是写入进度；`checking(第几个文件, 已校验字节, 这个文件的字节数)` 是校验进度
    pub fn write(
        &mut self,
        segs: &[(String, u32, Vec<u8>)],
        opts: EspOptions,
        cancel: Arc<AtomicBool>,
        progress: &mut dyn FnMut(usize, u64, u64),
        checking: &mut dyn FnMut(usize, u64, u64),
    ) -> Result<Vec<String>, String> {
        let boot = self.flasher.chip().boot_address();
        let segments: Vec<Segment<'_>> = segs
            .iter()
            .map(|(_, addr, data)| {
                let mut d = data.clone();
                if *addr == boot {
                    patch_header(&mut d, opts.flash_mode, opts.flash_freq);
                }
                // 长度补到 4 字节对齐，补 0xFF
                while d.len() % 4 != 0 {
                    d.push(0xff);
                }
                Segment { addr: *addr, data: d.into() }
            })
            .collect();
        struct Cb<'a> {
            idx: usize,
            total: u64,
            f: &'a mut dyn FnMut(usize, u64, u64),
        }
        impl ProgressCallbacks for Cb<'_> {
            fn init(&mut self, _addr: u32, total: usize) {
                self.total = total as u64;
                (self.f)(self.idx, 0, self.total);
            }
            fn update(&mut self, current: usize) {
                (self.f)(self.idx, current as u64, self.total);
            }
            fn verifying(&mut self) {}
            fn finish(&mut self, _skipped: bool) {
                (self.f)(self.idx, self.total, self.total);
                self.idx += 1;
            }
        }
        // 所有段在一次调用里写完：espflash 每次写完都会复位芯片，分几次写的话第二次就连不上了。
        // 所以「停止」只在开始写之前有效；写的途中停不下来（和官方工具一样，中途拔线会留下写了一半的 Flash）
        if cancel.load(Ordering::Relaxed) {
            return Err("已停止".into());
        }
        let mut cb = Cb { idx: 0, total: 0, f: progress };
        let written = self.flasher.write_bins_to_flash(&segments, &mut cb);
        let done = cb.idx;
        // 写入报了错（真机上见过：数据其实写完了，是收尾时串口断开 / 没等到回复）：连接还在的话照样校验一遍，
        // 全对就算写好了；校验不了、对不上，报的是写入时那个错
        let checked = self.verify(segs, &segments, checking);
        match (written, checked) {
            (Ok(()), Ok(())) => Ok(self.reset().into_iter().collect()),
            (Err(e), Ok(())) => {
                let note = format!("写入时报了错（{}），但逐块读回校验，每个文件的 MD5 都一致，内容已经写好", error_chain(&e));
                Ok(std::iter::once(note).chain(self.reset()).collect())
            }
            (Err(e), Err(_)) => {
                let which = segs.get(done).map(|s| format!("{}：", s.0)).unwrap_or_default();
                Err(format!("{which}{}", explain(&e, Stage::Working)))
            }
            (Ok(()), Err(why)) => Err(why),
        }
    }

    /// 逐块让模组算 MD5，和本地的比。第一处不对 / 问不出来就停下，返回要给用户看的话
    fn verify(&mut self, segs: &[(String, u32, Vec<u8>)], segments: &[Segment<'_>], checking: &mut dyn FnMut(usize, u64, u64)) -> Result<(), String> {
        for (i, seg) in segments.iter().enumerate() {
            let name = segs.get(i).map(|s| s.0.as_str()).unwrap_or("");
            let total = seg.data.len() as u64;
            checking(i, 0, total);
            for (off, len) in verify_chunks(seg.data.len()) {
                let addr = seg.addr + off as u32;
                let want = u128::from_be_bytes(md5_bytes(&seg.data[off..off + len]));
                let got: Result<u128, espflash::Error> = self.flasher.connection().with_timeout(VERIFY_CHUNK_TIMEOUT, |c| {
                    c.command(Command::FlashMd5 { offset: addr, size: len as u32 })?.try_into()
                });
                match got {
                    Ok(v) if v == want => checking(i, (off + len) as u64, total),
                    Ok(_) => {
                        return Err(format!(
                            "{name}：写入后 MD5 校验不一致（0x{addr:X} 起的 {} KB）：地址可能填错、Flash 容量不够或线路干扰，可以降低波特率重试",
                            len / 1024
                        ))
                    }
                    Err(e) => return Err(format!("{name}：校验时{}", explain(&e, Stage::Working))),
                }
            }
        }
        Ok(())
    }

    /// 复位运行（hard reset）。不会失败：命令都做完了，复位不成只是要用户自己按一下 EN / 重新上电。
    /// 返回要告诉用户的话（复位时串口断开是 ESP 原生 USB 口的正常现象，这种不说）
    pub fn reset(&mut self) -> Option<String> {
        let native_usb = self.flasher.connection().usb_pid() == USB_SERIAL_JTAG_PID;
        match self.flasher.connection().reset() {
            Ok(()) => None,
            Err(_) if native_usb => None,
            Err(e) => Some(format!("复位运行没有成功（{}），请按一下模组的 EN 键或重新上电", error_chain(&e))),
        }
    }
}

/// DoNotChgBin 不勾时：只改写 bootloader 地址处镜像头的第 2 字节（SPI 模式）和第 3 字节的低 4 位（频率）。
/// 镜像带 SHA256（第 23 字节为 1）时改了就对不上了，这种情况不改并保留原样（和官方工具 / esptool 不同：它们会重算哈希）。
pub fn patch_header(d: &mut [u8], mode: Option<u8>, freq: Option<u8>) -> bool {
    if d.len() < 24 || d[0] != 0xe9 || (mode.is_none() && freq.is_none()) {
        return false;
    }
    if d[23] == 1 {
        return false;
    }
    if let Some(m) = mode {
        d[2] = m;
    }
    if let Some(f) = freq {
        d[3] = (d[3] & 0xf0) | (f & 0x0f);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merged_image_goes_to_zero() {
        let mut d = vec![0xffu8; 0x9000];
        d[0] = 0xe9;
        d[0x8000] = 0xaa;
        d[0x8001] = 0x50;
        assert!(is_merged_image(&d));
        // 名字像 app，也按内容放 0x0（初版按文件名放到 0x10000 是第一次真机失败的原因）
        assert_eq!(guess_address("iflash-juqiao-c3-3.0.1.bin", "ESP32-C3", Some(&d)), Some(0));
    }

    #[test]
    fn virtual_ports_are_not_listed_as_serial_ports() {
        let info = |name: &str, kind: SerialPortType| serialport::SerialPortInfo { port_name: name.into(), port_type: kind };
        let usb = |vid: u16, pid: u16, product: &str| {
            SerialPortType::UsbPort(UsbPortInfo { vid, pid, serial_number: None, manufacturer: None, product: Some(product.into()) })
        };
        let listed = port_entries(vec![
            info("/dev/cu.Bluetooth-Incoming-Port", SerialPortType::BluetoothPort),
            info("/dev/cu.debug-console", SerialPortType::Unknown),
            info("/dev/cu.usbserial-110", usb(0x10c4, 0xea60, "CP2102")),
            info("/dev/tty.usbserial-110", usb(0x10c4, 0xea60, "CP2102")),
            info("/dev/cu.usbmodem1101", usb(0x303a, 0x1001, "USB JTAG/serial debug unit")),
            info("/dev/ttyS0", SerialPortType::Unknown),
        ]);
        let names: Vec<&str> = listed.iter().map(|p| p.path.as_str()).collect();
        // 蓝牙 / 调试口不列出来：不然没插设备时会被自动选中（macOS 上就一直是「蓝牙串口」），用户以为读不到自己的口
        assert!(!names.iter().any(|n| n.contains("Bluetooth-Incoming-Port") || n.contains("debug-console")), "{names:?}");
        // macOS 只留 cu.，tty. 不要
        assert!(!names.iter().any(|n| n.starts_with("/dev/tty.")), "{names:?}");
        assert!(names.contains(&"/dev/cu.usbserial-110") && names.contains(&"/dev/cu.usbmodem1101"), "{names:?}");
        // USB 串口排前面
        assert_eq!(&names[..2], &["/dev/cu.usbmodem1101", "/dev/cu.usbserial-110"], "{names:?}");
        assert_eq!(listed[1].label, "CP210x · CP2102（10C4:EA60）");
        assert_eq!((listed[1].vid, listed[1].pid), (Some(0x10c4), Some(0xea60)));
        if !cfg!(target_os = "macos") {
            assert!(names.contains(&"/dev/ttyS0"), "{names:?}");
        }
    }

    #[test]
    fn dev_scan_only_adds_what_iokit_missed() {
        let info = |name: &str| serialport::SerialPortInfo { port_name: name.into(), port_type: SerialPortType::Unknown };
        let mut listed = vec![info("/dev/cu.usbserial-110")];
        merge_missing(&mut listed, vec![info("/dev/cu.usbserial-110"), info("/dev/cu.usbmodem1101")]);
        let names: Vec<&str> = listed.iter().map(|p| p.port_name.as_str()).collect();
        assert_eq!(names, ["/dev/cu.usbserial-110", "/dev/cu.usbmodem1101"]);
    }

    #[test]
    fn a_drop_while_writing_is_not_called_a_sync_failure() {
        // 真机（2026-12-21）：芯片信息都读出来了，写到中途报 "Error while connecting to device"，原来被说成「同步失败，按住 BOOT」
        let raw = "Error while connecting to device ← Timeout while running FlashDeflData command";
        let during = explain_text(raw, false, Stage::Working);
        assert!(!during.contains("同步失败") && !during.contains("BOOT"), "{during}");
        assert!(during.contains("没有回应") && during.contains("重新烧一次") && during.contains(raw), "{during}");
        let gone = explain_text("Error while connecting to device ← Serial port not found", false, Stage::Working);
        assert!(gone.contains("串口在途中消失"), "{gone}");
        // 连接阶段还是原来那句
        assert!(explain_text("Error while connecting to device ← Failed to connect to the device", false, Stage::Connect).contains("同步失败"));
        assert!(explain_text("x", true, Stage::Working).contains("MD5"));
        assert!(explain_text("Resource busy", false, Stage::Working).contains("被占用"));
    }

    #[test]
    fn verification_goes_in_small_pieces() {
        // 4 MB 合并固件：32 块，进度条才走得动，每块也不会等太久
        let c = verify_chunks(4 * 1024 * 1024);
        assert_eq!(c.len(), 32);
        assert_eq!(c[1], (VERIFY_CHUNK, VERIFY_CHUNK));
        // 不整除的最后一块是剩下的那点，整段一个字节不漏、不重
        let c = verify_chunks(VERIFY_CHUNK * 2 + 12);
        assert_eq!(c, vec![(0, VERIFY_CHUNK), (VERIFY_CHUNK, VERIFY_CHUNK), (VERIFY_CHUNK * 2, 12)]);
        assert!(verify_chunks(0).is_empty());
    }

    #[test]
    fn the_cause_is_spelled_out() {
        let e = espflash::Error::from(std::io::Error::new(std::io::ErrorKind::TimedOut, "Operation timed out"));
        let s = error_chain(&e);
        assert_eq!(s, "Error while connecting to device ← Operation timed out");
    }

    #[test]
    fn guesses_by_name_and_chip() {
        assert_eq!(guess_address("bootloader.bin", "ESP32", None), Some(0x1000));
        assert_eq!(guess_address("bootloader.bin", "ESP32-C3", None), Some(0));
        assert_eq!(guess_address("partition-table.bin", "ESP32-C3", None), Some(0x8000));
        assert_eq!(guess_address("ota_data_initial.bin", "ESP32", None), Some(0xd000));
        assert_eq!(guess_address("app.bin", "ESP32", None), Some(0x10000));
        assert_eq!(guess_address("readme.txt", "ESP32", None), None);
        let mut pt = vec![0u8; 0xC00];
        pt[0] = 0xaa;
        pt[1] = 0x50;
        assert_eq!(guess_address("whatever.bin", "ESP32", Some(&pt)), Some(0x8000));
    }

    #[test]
    fn header_patch_only_touches_spi_bytes() {
        let mut d = vec![0u8; 64];
        d[0] = 0xe9;
        d[2] = 2;
        d[3] = 0x2f;
        assert!(patch_header(&mut d, Some(0), Some(0)));
        assert_eq!((d[2], d[3]), (0, 0x20));
        let mut sha = d.clone();
        sha[23] = 1;
        assert!(!patch_header(&mut sha, Some(3), None));
        assert!(!patch_header(&mut d, None, None));
    }
}
