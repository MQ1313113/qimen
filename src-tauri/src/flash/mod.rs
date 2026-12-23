//! 烧录：MCU（CMSIS-DAP 探针 + SWD + Keil FLM 算法）和 WIFI 模组（乐鑫 ESP，串口）。
//! 从「统一烧录工具」（网页版，WebHID / Web Serial）搬过来：Qimen 的 WebView 没有 WebHID / Web Serial，
//! 所以 USB 和串口都在后端做——探针走 hidapi，ESP 走乐鑫官方的 espflash 库。协议、流程和踩过的坑见
//! 原工具的 docs/设计文档.md；这里的规则（HC32 看门狗冻结、R9、1KB 边界、合并固件放 0x0…）和它一致。
//!
//! 业务逻辑是普通函数，`#[tauri::command]` 只是薄封装。同步的 USB / 串口操作都放在 `spawn_blocking` 里。

pub mod chips;
pub mod dap;
pub mod esp;
pub mod flm;
pub mod hex;
pub mod mcu;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use serde::{Deserialize, Serialize};
use tauri::State;
use tauri::ipc::Channel as IpcChannel;

use crate::error::{AppError, AppResult};

/// 送给界面的进度（每个操作一条通道）
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum FlashEvent {
    /// level：info / ok / error
    Log { text: String, level: &'static str },
    Progress { stage: String, done: u64, total: u64 },
    /// ESP 的阶段：sync / download / erase / finish
    Phase { phase: &'static str },
}

struct McuSession {
    swd: dap::Swd,
}

#[derive(Default)]
pub struct FlashManager {
    mcu: Arc<Mutex<Option<McuSession>>>,
    mcu_busy: Arc<AtomicBool>,
    mcu_cancel: Arc<AtomicBool>,
    esp_busy: Arc<AtomicBool>,
    esp_cancel: Arc<AtomicBool>,
}

impl FlashManager {
    pub fn new() -> Self {
        Self::default()
    }
}

/// 占着「正在做」标志，离开作用域就放开
struct Busy(Arc<AtomicBool>);
impl Busy {
    fn take(flag: &Arc<AtomicBool>, what: &str) -> AppResult<Self> {
        if flag.swap(true, Ordering::SeqCst) {
            return Err(AppError::Invalid(format!("{what}正在进行，等它做完或者先停止")));
        }
        Ok(Busy(flag.clone()))
    }
}
impl Drop for Busy {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T, String> + Send + 'static) -> AppResult<T> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| AppError::Internal(format!("烧录任务异常结束：{e}")))?
        .map_err(|e| if e == "已停止" { AppError::Cancelled } else { AppError::Invalid(e) })
}

fn read_file(path: &str) -> Result<Vec<u8>, String> {
    let meta = std::fs::metadata(path).map_err(|e| format!("找不到文件 {path}：{e}"))?;
    if meta.len() > 64 * 1024 * 1024 {
        return Err(format!("文件太大（{} MB），不像是固件", meta.len() / 1024 / 1024));
    }
    std::fs::read(path).map_err(|e| format!("读不了文件 {path}：{e}"))
}

fn file_name(path: &str) -> String {
    std::path::Path::new(path).file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| path.to_string())
}

// ======================================================================
// MCU
// ======================================================================

#[tauri::command]
pub fn flash_chips() -> Vec<chips::ChipInfo> {
    chips::chip_infos()
}

/// 读算法：给了文件就用文件，否则用芯片内置的
fn load_algo(chip_id: &str, flm_path: Option<&str>) -> Result<(flm::FlashAlgo, String), String> {
    if let Some(p) = flm_path.filter(|p| !p.is_empty()) {
        let buf = read_file(p)?;
        return Ok((flm::parse_flm(&buf).map_err(|e| format!("FLM 解析失败：{e}"))?, file_name(p)));
    }
    let chip = chips::find(chip_id).ok_or("不认识的芯片")?;
    match chip.flm {
        Some(b) => Ok((flm::parse_flm(b)?, format!("{}（内置）", chip.flm_name.unwrap_or("FLM")))),
        None => Err("这个芯片没有内置烧录算法，请加载对应 Pack 里的 .FLM".into()),
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FlmSummary {
    pub file: String,
    #[serde(flatten)]
    pub info: chips::FlmInfo,
}

#[tauri::command]
pub async fn flash_flm_info(chip_id: String, flm_path: Option<String>) -> AppResult<FlmSummary> {
    blocking(move || {
        let (algo, file) = load_algo(&chip_id, flm_path.as_deref())?;
        Ok(FlmSummary { file, info: chips::flm_info(&algo) })
    })
    .await
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProbeEntry {
    pub path: String,
    pub label: String,
    pub vid: u16,
    pub pid: u16,
    pub serial: String,
}

/// macOS 的 hidapi 第一次用的时候，把它的设备管理器挂在**当时那条线程**的 RunLoop 上，之后一直用它。
/// 那条线程要是没了（tokio 的阻塞线程闲 10 秒就回收），下一次列设备时往一个已经释放的 RunLoop 上挂东西，
/// 整个程序直接崩（`CFRunLoopAddSource` 里的 PAC 校验失败，SIGTRAP）——「偶尔点烧录就闪退」就是这个。
/// 所以凡是要建 `HidApi` / 列设备 / 打开设备的，都交给这一条一直活着的线程去做。
fn on_hid_thread<T: Send + 'static>(f: impl FnOnce() -> Result<T, String> + Send + 'static) -> Result<T, String> {
    type Job = Box<dyn FnOnce() + Send>;
    static HID: std::sync::OnceLock<std::sync::Mutex<std::sync::mpsc::Sender<Job>>> = std::sync::OnceLock::new();
    let tx = HID.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel::<Job>();
        std::thread::Builder::new()
            .name("qimen-hid".into())
            .spawn(move || {
                for job in rx {
                    job();
                }
            })
            .expect("起不了 USB HID 线程");
        std::sync::Mutex::new(tx)
    });
    let (back, done) = std::sync::mpsc::channel();
    let job: Job = Box::new(move || {
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).unwrap_or_else(|_| Err("USB HID 操作出错".into()));
        let _ = back.send(r);
    });
    tx.lock().map_err(|_| "内部状态损坏")?.send(job).map_err(|_| "USB HID 线程不在了")?;
    done.recv().map_err(|_| "USB HID 线程不在了".to_string())?
}

#[cfg(test)]
fn hid_thread_name() -> Result<String, String> {
    on_hid_thread(|| Ok(std::thread::current().name().unwrap_or("").to_string()))
}

/// 列出 CMSIS-DAP 探针（HID）。不按 VID/PID 过滤，按特征认：产品名里有 CMSIS-DAP，或者是厂商自定义用途页（≥ 0xFF00）
pub fn list_probes() -> Result<Vec<ProbeEntry>, String> {
    on_hid_thread(list_probes_here)
}

fn list_probes_here() -> Result<Vec<ProbeEntry>, String> {
    let api = hidapi::HidApi::new().map_err(|e| format!("打不开 USB HID：{e}"))?;
    let mut out: Vec<ProbeEntry> = Vec::new();
    for d in api.device_list() {
        let product = d.product_string().unwrap_or("").to_string();
        let dap = product.to_uppercase().contains("CMSIS-DAP") || product.to_uppercase().contains("DAPLINK");
        // macOS / Windows 上用途页可靠；Linux hidraw 上常常是 0，只能靠名字
        if !dap && d.usage_page() < 0xFF00 {
            continue;
        }
        if !dap && product.is_empty() {
            continue;
        }
        let path = d.path().to_string_lossy().to_string();
        if out.iter().any(|p| p.path == path) {
            continue;
        }
        let maker = d.manufacturer_string().unwrap_or("").trim().to_string();
        let name = if product.is_empty() { "CMSIS-DAP".to_string() } else { product };
        let label = if maker.is_empty() { format!("{name}（{:04X}:{:04X}）", d.vendor_id(), d.product_id()) } else { format!("{name} · {maker}（{:04X}:{:04X}）", d.vendor_id(), d.product_id()) };
        out.push(ProbeEntry { path, label, vid: d.vendor_id(), pid: d.product_id(), serial: d.serial_number().unwrap_or("").to_string() });
    }
    // 名字里带 CMSIS-DAP 的排前面
    out.sort_by_key(|p| (!p.label.to_uppercase().contains("CMSIS-DAP"), p.label.clone()));
    Ok(out)
}

#[tauri::command]
pub async fn flash_probes() -> AppResult<Vec<ProbeEntry>> {
    blocking(list_probes).await
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct McuConnected {
    pub probe: String,
    pub core: String,
    pub cpuid: u32,
    pub firmware: String,
    pub packet_size: usize,
    pub dpidr: u32,
}

#[tauri::command]
pub async fn flash_mcu_connect(mgr: State<'_, FlashManager>, path: String, clock_hz: u32) -> AppResult<McuConnected> {
    let _busy = Busy::take(&mgr.mcu_busy, "MCU 操作")?;
    let slot = mgr.mcu.clone();
    blocking(move || {
        let mut guard = slot.lock().map_err(|_| "内部状态损坏")?;
        if let Some(mut old) = guard.take() {
            old.swd.disconnect();
        }
        // 建 HidApi、找设备、打开设备都在 HID 专用线程上做（见 on_hid_thread）；打开之后的读写在哪条线程上都行
        let (label, probe) = on_hid_thread(move || {
            let api = hidapi::HidApi::new().map_err(|e| format!("打不开 USB HID：{e}"))?;
            let entry = api.device_list().find(|d| d.path().to_string_lossy() == path).ok_or("探针不见了（被拔掉了？），请刷新列表")?;
            let label = entry.product_string().unwrap_or("CMSIS-DAP").to_string();
            let cpath = std::ffi::CString::new(path.as_bytes()).map_err(|_| "探针路径不对")?;
            Ok((label, dap::HidProbe::open(&api, &cpath)?))
        })?;
        let mut swd = dap::Swd::new(Box::new(probe), clock_hz.clamp(100_000, 50_000_000));
        swd.connect().map_err(|e| format!("连接失败：{e}"))?;
        let cpuid = swd.read32(mcu::CPUID).map_err(|e| format!("读 CPUID 失败：{e}"))?;
        let info = McuConnected {
            probe: label,
            core: dap::core_name(cpuid),
            cpuid,
            firmware: swd.info.firmware.clone(),
            packet_size: swd.info.packet_size,
            dpidr: swd.info.dpidr,
        };
        *guard = Some(McuSession { swd });
        Ok(info)
    })
    .await
}

#[tauri::command]
pub async fn flash_mcu_disconnect(mgr: State<'_, FlashManager>) -> AppResult<()> {
    let slot = mgr.mcu.clone();
    mgr.mcu_cancel.store(true, Ordering::SeqCst);
    blocking(move || {
        if let Ok(mut g) = slot.lock()
            && let Some(mut s) = g.take()
        {
            s.swd.disconnect();
        }
        Ok(())
    })
    .await
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SegmentInfo {
    pub address: u32,
    pub size: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FirmwareInfo {
    pub name: String,
    /// hex / bin
    pub kind: &'static str,
    pub segments: Vec<SegmentInfo>,
    pub total: u64,
    pub lo: u32,
    pub hi: u32,
    pub crc: u32,
}

/// 读固件：.hex / .ihex 按 Intel HEX，别的按 BIN（BIN 从 `bin_address` 起）
fn load_firmware(path: &str, bin_address: u32) -> Result<(Vec<hex::Segment>, &'static str), String> {
    let lower = path.to_lowercase();
    if lower.ends_with(".hex") || lower.ends_with(".ihex") {
        let raw = read_file(path)?;
        let text = String::from_utf8_lossy(&raw);
        let segs = hex::parse_hex(&text)?;
        if segs.is_empty() {
            return Err("HEX 里没有数据".into());
        }
        Ok((segs, "hex"))
    } else {
        let data = read_file(path)?;
        if data.is_empty() {
            return Err("文件是空的".into());
        }
        Ok((vec![hex::Segment { address: bin_address, data }], "bin"))
    }
}

#[tauri::command]
pub async fn flash_firmware_info(path: String, bin_address: Option<u32>) -> AppResult<FirmwareInfo> {
    blocking(move || {
        let (segs, kind) = load_firmware(&path, bin_address.unwrap_or(0))?;
        let (total, lo, hi) = hex::describe(&segs);
        let all: Vec<u8> = segs.iter().flat_map(|s| s.data.iter().copied()).collect();
        Ok(FirmwareInfo {
            name: file_name(&path),
            kind,
            segments: segs.iter().map(|s| SegmentInfo { address: s.address, size: s.data.len() as u64 }).collect(),
            total,
            lo,
            hi,
            crc: hex::crc32(&all),
        })
    })
    .await
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McuRequest {
    /// program / erase / reset
    pub op: String,
    pub chip_id: String,
    pub flm_path: Option<String>,
    pub ram_base: u32,
    pub ram_size: u32,
    pub firmware_path: Option<String>,
    pub bin_address: Option<u32>,
    #[serde(default)]
    pub chip_erase: bool,
    #[serde(default)]
    pub verify: bool,
    #[serde(default)]
    pub run_after: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct McuOutcome {
    pub seconds: f64,
    pub crc: Option<u32>,
}

#[tauri::command]
pub async fn flash_mcu_run(mgr: State<'_, FlashManager>, request: McuRequest, events: IpcChannel<FlashEvent>) -> AppResult<McuOutcome> {
    let _busy = Busy::take(&mgr.mcu_busy, "MCU 操作")?;
    mgr.mcu_cancel.store(false, Ordering::SeqCst);
    let slot = mgr.mcu.clone();
    let cancel = mgr.mcu_cancel.clone();
    blocking(move || run_mcu(&slot, &cancel, request, &events)).await
}

fn run_mcu(slot: &Mutex<Option<McuSession>>, cancel: &AtomicBool, req: McuRequest, events: &IpcChannel<FlashEvent>) -> Result<McuOutcome, String> {
    let t0 = Instant::now();
    let send = |e: FlashEvent| {
        let _ = events.send(e);
    };
    let log = |text: String, level: &'static str| {
        let _ = events.send(FlashEvent::Log { text, level });
    };
    let mut guard = slot.lock().map_err(|_| "内部状态损坏")?;
    let sess = guard.as_mut().ok_or("还没有连接探针")?;
    let chip = chips::find(&req.chip_id).ok_or("不认识的芯片")?;
    let target = mcu::McuTarget { ram_base: req.ram_base, ram_size: req.ram_size, halt_writes: chip.halt_writes.clone() };
    let mut f = mcu::McuFlasher::new(&mut sess.swd, cancel);
    let ev = events.clone();
    f.log = Box::new(move |m| {
        let _ = ev.send(FlashEvent::Log { text: m, level: "info" });
    });
    let mut last = Instant::now() - std::time::Duration::from_secs(1);
    let mut last_stage = String::new();
    let mut progress = |stage: &str, done: u64, total: u64| {
        // 进度最多 20 次 / 秒，换阶段和做完的那一下一定发
        if stage != last_stage || done >= total || last.elapsed().as_millis() >= 50 {
            last = Instant::now();
            last_stage = stage.to_string();
            send(FlashEvent::Progress { stage: stage.to_string(), done, total });
        }
    };
    let mut crc = None;
    match req.op.as_str() {
        "program" => {
            let fw = req.firmware_path.as_deref().ok_or("还没有选固件")?;
            let (algo, algo_name) = load_algo(&req.chip_id, req.flm_path.as_deref())?;
            let (segs, _) = load_firmware(fw, req.bin_address.unwrap_or(algo.device.dev_adr))?;
            let all: Vec<u8> = segs.iter().flat_map(|s| s.data.iter().copied()).collect();
            crc = Some(hex::crc32(&all));
            log(format!("开始烧录 {}（{}，算法 {algo_name}）", file_name(fw), chip.name), "info");
            f.program(&algo, &target, &segs, mcu::ProgramOptions { chip_erase: req.chip_erase, verify: req.verify }, &mut progress)?;
            if req.run_after {
                f.reset_run()?;
                log("已复位运行".into(), "info");
            }
        }
        "erase" => {
            let (algo, _) = load_algo(&req.chip_id, req.flm_path.as_deref())?;
            log(format!("整片擦除（{}）", chip.name), "info");
            f.erase_chip(&algo, &target, &mut progress)?;
        }
        "reset" => {
            f.reset_run()?;
        }
        other => return Err(format!("不认识的操作 {other}")),
    }
    Ok(McuOutcome { seconds: t0.elapsed().as_secs_f64(), crc })
}

#[tauri::command]
pub fn flash_cancel(mgr: State<'_, FlashManager>, which: String) {
    match which.as_str() {
        "mcu" => mgr.mcu_cancel.store(true, Ordering::SeqCst),
        _ => mgr.esp_cancel.store(true, Ordering::SeqCst),
    }
}

// ======================================================================
// WIFI 模组（ESP）
// ======================================================================

#[tauri::command]
pub async fn flash_serial_ports() -> AppResult<Vec<esp::SerialPortEntry>> {
    blocking(esp::list_ports).await
}

#[tauri::command]
pub async fn flash_esp_probe_file(path: String, chip_name: String) -> AppResult<esp::EspFileProbe> {
    blocking(move || esp::probe_file(&path, &chip_name)).await
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EspRequest {
    /// write / erase / info
    pub op: String,
    pub port: String,
    pub options: esp::EspOptions,
    #[serde(default)]
    pub files: Vec<esp::EspFile>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EspOutcome {
    pub seconds: f64,
    pub info: esp::EspInfo,
}

/// 勾选的文件读出来、按地址排好，检查有没有重叠、有没有超出 Flash
fn load_esp_files(files: &[esp::EspFile]) -> Result<Vec<(String, u32, Vec<u8>)>, String> {
    if files.is_empty() {
        return Err("请至少勾选一个文件".into());
    }
    let mut out = Vec::new();
    for f in files {
        out.push((f.name.clone(), f.address, read_file(&f.path)?));
    }
    out.sort_by_key(|x| x.1);
    for w in out.windows(2) {
        let (a, b) = (&w[0], &w[1]);
        if a.1 as u64 + a.2.len() as u64 > b.1 as u64 {
            return Err(format!("{}（0x{:X}，{} 字节）与 {}（0x{:X}）地址重叠", a.0, a.1, a.2.len(), b.0, b.1));
        }
    }
    Ok(out)
}

fn flash_bytes(size: &str) -> Option<u64> {
    let s = size.replace(' ', "").to_uppercase();
    if let Some(n) = s.strip_suffix("MB") {
        return n.parse::<u64>().ok().map(|v| v * 1024 * 1024);
    }
    if let Some(n) = s.strip_suffix("KB") {
        return n.parse::<u64>().ok().map(|v| v * 1024);
    }
    None
}

#[tauri::command]
pub async fn flash_esp_run(mgr: State<'_, FlashManager>, request: EspRequest, events: IpcChannel<FlashEvent>) -> AppResult<EspOutcome> {
    let _busy = Busy::take(&mgr.esp_busy, "WIFI 模组操作")?;
    mgr.esp_cancel.store(false, Ordering::SeqCst);
    let cancel = mgr.esp_cancel.clone();
    blocking(move || run_esp(cancel, request, &events)).await
}

fn run_esp(cancel: Arc<AtomicBool>, req: EspRequest, events: &IpcChannel<FlashEvent>) -> Result<EspOutcome, String> {
    let t0 = Instant::now();
    let log = |text: String, level: &'static str| {
        let _ = events.send(FlashEvent::Log { text, level });
    };
    let phase = |p: &'static str| {
        let _ = events.send(FlashEvent::Phase { phase: p });
    };
    // 文件先读好、检查好，有问题不用去碰串口
    let files = if req.op == "write" { load_esp_files(&req.files)? } else { Vec::new() };
    if cancel.load(Ordering::Relaxed) {
        return Err("已停止".into());
    }
    phase("sync");
    let _ = events.send(FlashEvent::Progress { stage: "同步中…".into(), done: 0, total: 1 });
    log(format!("打开 {}，复位进下载模式并同步…", req.port), "info");
    let mut s = esp::open(&req.port, req.options.baud)?;
    let info = s.info()?;
    log(format!("芯片 {}，MAC {}，Flash {}", info.chip, info.mac, info.flash_size), "ok");
    if cancel.load(Ordering::Relaxed) {
        let _ = s.reset();
        return Err("已停止".into());
    }
    match req.op.as_str() {
        "info" => {
            if let Some(n) = s.reset() {
                log(n, "error");
            }
        }
        "erase" => {
            phase("erase");
            log("整片擦除…（2～4 MB 大约要十几秒到半分钟）".into(), "info");
            s.erase_all()?;
            if let Some(n) = s.reset() {
                log(n, "error");
            }
        }
        "write" => {
            if let Some(cap) = flash_bytes(&info.flash_size) {
                for (name, addr, data) in &files {
                    if *addr as u64 + data.len() as u64 > cap {
                        let _ = s.reset();
                        return Err(format!("{name} 写到 0x{:X} 为止，超出了这颗模组的 Flash 容量（{}）", *addr as u64 + data.len() as u64, info.flash_size));
                    }
                }
            }
            for (name, addr, _) in &files {
                if info.chip_name == "ESP32" && *addr == 0 && name.to_lowercase().contains("bootloader") {
                    log(format!("注意：{name} 放在 0x0，而 ESP32（含 SOLO-1）的 bootloader 应该在 0x1000"), "error");
                }
            }
            if req.options.erase_all {
                phase("erase");
                log("烧录前整片擦除…".into(), "info");
                s.erase_all()?;
            }
            phase("download");
            let sizes: Vec<u64> = files.iter().map(|f| f.2.len() as u64).collect();
            let sum: u64 = sizes.iter().sum::<u64>().max(1);
            let names: Vec<String> = files.iter().map(|f| f.0.clone()).collect();
            let mut last = Instant::now() - std::time::Duration::from_secs(1);
            // 写到哪了：失败时告诉用户断在多少（刚开始就断、快写完才断，原因往往不一样）
            let reached = std::cell::Cell::new(0u64);
            let started = Instant::now();
            let mut progress = |idx: usize, done: u64, total: u64| {
                let before: u64 = sizes[..idx.min(sizes.len())].iter().sum();
                let cur = sizes.get(idx).copied().unwrap_or(0);
                let frac = if total == 0 { 0.0 } else { done as f64 / total as f64 };
                let at = before + (frac * cur as f64) as u64;
                reached.set(reached.get().max(at));
                if done < total && last.elapsed().as_millis() < 50 {
                    return;
                }
                last = Instant::now();
                let name = names.get(idx).cloned().unwrap_or_default();
                let _ = events.send(FlashEvent::Progress { stage: format!("写入 {name}"), done: at, total: sum });
            };
            log(format!("开始下载：{}，BAUD {}", files.iter().map(|f| format!("{}@0x{:X}", f.0, f.1)).collect::<Vec<_>>().join("，"), req.options.baud), "info");
            // 校验进度：写完之后整条进度条从头再走一遍
            let verifying = std::cell::Cell::new(false);
            let mut last_check = Instant::now() - std::time::Duration::from_secs(1);
            let mut checking = |idx: usize, done: u64, total: u64| {
                if !verifying.get() {
                    verifying.set(true);
                    phase("verify");
                    log("写入完成，逐块读回校验 MD5…".into(), "info");
                }
                if done < total && last_check.elapsed().as_millis() < 50 {
                    return;
                }
                last_check = Instant::now();
                let before: u64 = sizes[..idx.min(sizes.len())].iter().sum();
                let name = names.get(idx).cloned().unwrap_or_default();
                let _ = events.send(FlashEvent::Progress { stage: format!("校验 {name}"), done: before + done.min(total), total: sum });
            };
            let notes = match s.write(&files, req.options, cancel.clone(), &mut progress, &mut checking) {
                Ok(n) => n,
                Err(e) => {
                    if !verifying.get() {
                        let pct = reached.get() as f64 * 100.0 / sum as f64;
                        log(format!("写到大约 {pct:.0}% 时出错（开始写之后 {:.0} 秒）", started.elapsed().as_secs_f64()), "error");
                    }
                    return Err(e);
                }
            };
            log("每个文件都逐块校验了 MD5，全部一致；已复位运行".into(), "ok");
            for n in notes {
                log(n, "info");
            }
        }
        other => return Err(format!("不认识的操作 {other}")),
    }
    phase("finish");
    Ok(EspOutcome { seconds: t0.elapsed().as_secs_f64(), info })
}

/// CombineBin：把勾选的文件按地址合成一个 bin（从 0x0 开始，空隙填 0xFF）
#[tauri::command]
pub async fn flash_esp_combine(files: Vec<esp::EspFile>, out_path: String) -> AppResult<u64> {
    blocking(move || {
        let loaded = load_esp_files(&files)?;
        let end = loaded.iter().map(|f| f.1 as u64 + f.2.len() as u64).max().unwrap_or(0);
        if end > 64 * 1024 * 1024 {
            return Err("合并后超过 64 MB，地址是不是填错了".into());
        }
        let mut out = vec![0xffu8; end as usize];
        for (_, addr, data) in &loaded {
            out[*addr as usize..*addr as usize + data.len()].copy_from_slice(data);
        }
        std::fs::write(&out_path, &out).map_err(|e| format!("写不了 {out_path}：{e}"))?;
        Ok(end)
    })
    .await
}

/// 烧录记录导出成 CSV（内容由界面拼好；这里只负责写文件，UTF-8 带 BOM，Excel 打开才不乱码）
#[tauri::command]
pub async fn flash_save_text(path: String, text: String) -> AppResult<()> {
    blocking(move || {
        let mut bytes = vec![0xEF, 0xBB, 0xBF];
        bytes.extend_from_slice(text.as_bytes());
        std::fs::write(&path, bytes).map_err(|e| format!("写不了 {path}：{e}"))
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_hid_call_runs_on_one_long_lived_thread() {
        // 从好几条先后结束的线程调用，干活的始终是同一条
        for _ in 0..3 {
            let name = std::thread::spawn(hid_thread_name).join().unwrap().unwrap();
            assert_eq!(name, "qimen-hid");
        }
        // 里面出了 panic 也不会把这条线程带走
        assert!(on_hid_thread::<()>(|| panic!("boom")).is_err());
        assert_eq!(hid_thread_name().unwrap(), "qimen-hid");
    }

    #[test]
    fn esp_files_overlap_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a.bin");
        let b = dir.path().join("b.bin");
        std::fs::write(&a, vec![1u8; 0x2000]).unwrap();
        std::fs::write(&b, vec![2u8; 0x10]).unwrap();
        let f = |p: &std::path::Path, addr| esp::EspFile { name: file_name(p.to_str().unwrap()), path: p.to_str().unwrap().into(), address: addr };
        let e = load_esp_files(&[f(&b, 0x1000), f(&a, 0)]).unwrap_err();
        assert!(e.contains("地址重叠"), "{e}");
        let ok = load_esp_files(&[f(&b, 0x2000), f(&a, 0)]).unwrap();
        assert_eq!(ok[0].1, 0);
        assert!(load_esp_files(&[]).is_err());
    }

    #[test]
    fn flash_size_text() {
        assert_eq!(flash_bytes("4 MB"), Some(4 * 1024 * 1024));
        assert_eq!(flash_bytes("512KB"), Some(512 * 1024));
        assert_eq!(flash_bytes("?"), None);
    }

    #[test]
    fn firmware_kinds() {
        let dir = tempfile::tempdir().unwrap();
        let h = dir.path().join("x.HEX");
        std::fs::write(&h, ":0400000001020304F2\n:00000001FF\n").unwrap();
        let (segs, kind) = load_firmware(h.to_str().unwrap(), 0).unwrap();
        assert_eq!(kind, "hex");
        assert_eq!(segs[0].data, vec![1, 2, 3, 4]);
        let b = dir.path().join("x.bin");
        std::fs::write(&b, [9u8; 3]).unwrap();
        let (segs, kind) = load_firmware(b.to_str().unwrap(), 0x8000).unwrap();
        assert_eq!((kind, segs[0].address), ("bin", 0x8000));
    }
}


