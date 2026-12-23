// 用 FLM 烧录算法经 SWD 给 Cortex-M 芯片烧录。
// 流程与 Keil / pyOCD 相同：复位暂停（含 HC32 看门狗冻结）→ 把算法拷进 RAM → Init/EraseSector/ProgramPage →
// 校验（优先芯片端 CRC32，失败退回逐字节回读）→ 复位运行。照搬原烧录工具 src/mcu/flasher.ts。

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use super::dap::{DHCSR, Swd};
use super::flm::{FlashAlgo, sector_map};
use super::hex::{Segment, crc32};

const DEMCR: u32 = 0xE000_EDFC;
const AIRCR: u32 = 0xE000_ED0C;
pub const CPUID: u32 = 0xE000_ED00;
const DBGKEY: u32 = 0xA05F_0000;
const S_HALT: u32 = 1 << 17;

const R0: u32 = 0;
const R1: u32 = 1;
const R9: u32 = 9;
const SP: u32 = 13;
const LR: u32 = 14;
const PC: u32 = 15;
const XPSR: u32 = 16;

/// 烧录器对目标的全部要求：读写内存和内核寄存器。真目标是 SWD，测试里是模拟内核。
pub trait Target {
    fn read32(&mut self, addr: u32) -> Result<u32, String>;
    fn write32(&mut self, addr: u32, value: u32) -> Result<(), String>;
    /// 不跨 1KB 边界
    fn read_block(&mut self, addr: u32, words: usize) -> Result<Vec<u32>, String>;
    /// 不跨 1KB 边界
    fn write_block(&mut self, addr: u32, values: &[u32]) -> Result<(), String>;
    fn read_reg(&mut self, reg: u32) -> Result<u32, String>;
    fn write_reg(&mut self, reg: u32, value: u32) -> Result<(), String>;
    /// 复位让 SWD 掉线后重新握手
    fn reconnect(&mut self) -> Result<(), String>;
}

impl Target for Swd {
    fn read32(&mut self, a: u32) -> Result<u32, String> {
        Swd::read32(self, a)
    }
    fn write32(&mut self, a: u32, v: u32) -> Result<(), String> {
        Swd::write32(self, a, v)
    }
    fn read_block(&mut self, a: u32, n: usize) -> Result<Vec<u32>, String> {
        Swd::read_block(self, a, n)
    }
    fn write_block(&mut self, a: u32, v: &[u32]) -> Result<(), String> {
        Swd::write_block(self, a, v)
    }
    fn read_reg(&mut self, r: u32) -> Result<u32, String> {
        Swd::read_reg(self, r)
    }
    fn write_reg(&mut self, r: u32, v: u32) -> Result<(), String> {
        Swd::write_reg(self, r, v)
    }
    fn reconnect(&mut self) -> Result<(), String> {
        Swd::reconnect(self)
    }
}

/// 芯片配置里烧录要用的部分
#[derive(Debug, Clone)]
pub struct McuTarget {
    /// 算法与缓冲区放置的 RAM 起点
    pub ram_base: u32,
    pub ram_size: u32,
    /// 复位暂停后要写的寄存器（HC32 的 DBGC：让看门狗在调试暂停时停止计数）
    pub halt_writes: Vec<(u32, u32)>,
}

#[derive(Debug, Clone, Copy)]
pub struct ProgramOptions {
    pub chip_erase: bool,
    pub verify: bool,
}

/// 进度：阶段名、已完成、总数
pub type Progress<'a> = &'a mut dyn FnMut(&str, u64, u64);

// Thumb-16：movs r2,#0; mvns r2,r2; ldr r4,=0xEDB88320; 逐字节 eor + 8 次右移 / 条件异或; mvns r0,r2; bx lr
const CRC32_THUMB: [u32; 10] = [
    0x43d2_2200, 0x2900_4c07, 0x7803_d00a, 0x405a_3001, 0x0852_2508, 0x4062_d300, 0xd1fa_3d01, 0xd1f4_3901, 0x4770_43d0, 0xedb8_8320,
];

const CRC_FALLBACK: &str = "\u{1}CRC_FALLBACK";

pub struct McuFlasher<'a, T: Target> {
    pub t: &'a mut T,
    cancel: &'a AtomicBool,
    algo_base: u32,
    sb: u32,
    buf: u32,
    sp: u32,
    ret: u32,
    pub log: Box<dyn FnMut(String) + 'a>,
}

fn sleep(ms: u64) {
    std::thread::sleep(Duration::from_millis(ms));
}

impl<'a, T: Target> McuFlasher<'a, T> {
    pub fn new(t: &'a mut T, cancel: &'a AtomicBool) -> Self {
        McuFlasher { t, cancel, algo_base: 0, sb: 0, buf: 0, sp: 0, ret: 0, log: Box::new(|_| {}) }
    }

    fn check_cancel(&self) -> Result<(), String> {
        if self.cancel.load(Ordering::Relaxed) { Err("已停止".into()) } else { Ok(()) }
    }

    /// 读任意字节（按 1KB 边界切分，每段重新设 TAR）
    pub fn read_bytes(&mut self, addr: u32, len: usize, mut on_chunk: Option<&mut dyn FnMut(u64)>) -> Result<Vec<u8>, String> {
        let mut out = vec![0u8; len];
        let start = addr & !3;
        let end = (addr as u64 + len as u64 + 3) & !3;
        let mut p = start as u64;
        while p < end {
            self.check_cancel()?;
            let n = (end - p).min(0x400 - (p & 0x3ff));
            let words = self.t.read_block(p as u32, (n / 4) as usize)?;
            for (wi, w) in words.iter().enumerate() {
                for (bi, b) in w.to_le_bytes().iter().enumerate() {
                    let a = p + (wi * 4 + bi) as u64;
                    if a >= addr as u64 && a < addr as u64 + len as u64 {
                        out[(a - addr as u64) as usize] = *b;
                    }
                }
            }
            p += n;
            if let Some(f) = on_chunk.as_deref_mut() {
                f((p.saturating_sub(addr as u64)).min(len as u64));
            }
        }
        Ok(out)
    }

    pub fn write_bytes(&mut self, addr: u32, data: &[u8]) -> Result<(), String> {
        if addr & 3 != 0 || data.len() & 3 != 0 {
            return Err("写 RAM 需要 4 字节对齐".into());
        }
        let mut off = 0usize;
        while off < data.len() {
            let a = addr + off as u32;
            let n = (data.len() - off).min((0x400 - (a & 0x3ff)) as usize);
            let words: Vec<u32> = data[off..off + n].chunks(4).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect();
            self.t.write_block(a, &words)?;
            off += n;
        }
        Ok(())
    }

    fn wait_halt(&mut self, timeout_ms: u64) -> Result<(), String> {
        let t0 = Instant::now();
        loop {
            // 复位期间 SWD 可能短暂出错，继续重试
            if let Ok(d) = self.t.read32(DHCSR)
                && d & S_HALT != 0
            {
                return Ok(());
            }
            if t0.elapsed() > Duration::from_millis(timeout_ms) {
                return Err("等待内核暂停超时".into());
            }
            self.check_cancel()?;
            sleep(5);
        }
    }

    /// 复位并停在复位向量处（VC_CORERESET），然后写芯片专属的看门狗冻结寄存器
    pub fn reset_halt(&mut self, target: &McuTarget) -> Result<(), String> {
        // 上一次烧完「复位运行」之后，芯片复位会让 SWD 线路掉线，探针那边不知道——接着烧第二块时第一笔就是 NO_ACK
        // （原来要点断开再连接才行）。所以第一笔不通就重新握手一次再来
        if self.t.write32(DHCSR, DBGKEY | 0x3).is_err() {
            (self.log)("SWD 线路掉了（多半是上次复位运行 / 换了板子），重新握手".into());
            self.t.reconnect()?;
            self.t.write32(DHCSR, DBGKEY | 0x3)?; // C_DEBUGEN | C_HALT
        }
        self.wait_halt(1000)?;
        self.t.write32(DEMCR, (1 << 24) | 1)?; // TRCENA | VC_CORERESET
        let _ = self.t.write32(AIRCR, 0x05FA_0004); // SYSRESETREQ；芯片复位会让这次写报错，忽略
        sleep(50);
        if self.wait_halt(1500).is_err() {
            // 少数芯片复位会让 SWD 掉线，重新握手后再等
            self.t.reconnect()?;
            self.wait_halt(2000)?;
        }
        self.t.read32(DHCSR)?; // 清 S_RESET_ST
        self.t.write32(DEMCR, 1 << 24)?;
        for &(a, v) in &target.halt_writes {
            self.t.write32(a, v)?;
        }
        Ok(())
    }

    /// 复位运行：关调试后发系统复位
    pub fn reset_run(&mut self) -> Result<(), String> {
        if self.t.write32(DEMCR, 0).is_err() {
            // 线路掉了（上次复位过）：重新握手再来
            self.t.reconnect()?;
            self.t.write32(DEMCR, 0)?;
        }
        self.t.write32(DHCSR, DBGKEY)?;
        let _ = self.t.write32(AIRCR, 0x05FA_0004);
        Ok(())
    }

    /// RAM 布局：[BKPT 返回桩 0x20] [算法 PrgCode+PrgData] [页缓冲] [栈 4KB]
    pub fn load_algo(&mut self, algo: &FlashAlgo, target: &McuTarget) -> Result<(), String> {
        let align = |v: u32, a: u32| (v + a - 1) & !(a - 1);
        self.algo_base = target.ram_base + 0x20;
        self.sb = self.algo_base + algo.data_offset;
        self.buf = align(self.algo_base + algo.image.len() as u32, 0x100);
        let stack_top = align(self.buf + algo.device.sz_page.max(CRC32_THUMB.len() as u32 * 4) + 0x1000, 8);
        if stack_top as u64 > target.ram_base as u64 + target.ram_size as u64 {
            return Err("目标 RAM 不足以放下烧录算法（检查高级设置里的 RAM 起始和大小）".into());
        }
        self.sp = stack_top;
        let mut stub = vec![0u8; 0x20];
        stub[..4].copy_from_slice(&[0x00, 0xbe, 0x00, 0xbe]); // BKPT #0; BKPT #0
        self.write_bytes(target.ram_base, &stub)?;
        self.write_bytes(self.algo_base, &algo.image)?;
        // 回读确认算法拷贝正确
        let back = self.read_bytes(self.algo_base, algo.image.len(), None)?;
        if let Some(i) = back.iter().zip(&algo.image).position(|(a, b)| a != b) {
            return Err(format!("算法写入 RAM 校验失败 @0x{:x}，请检查 RAM 起始地址", self.algo_base + i as u32));
        }
        self.ret = target.ram_base | 1;
        Ok(())
    }

    fn run_until_bkpt(&mut self, pc: u32, regs: &[(u32, u32)], timeout_ms: u64) -> Result<u32, String> {
        for &(r, v) in regs {
            self.t.write_reg(r, v)?;
        }
        self.t.write_reg(SP, self.sp)?;
        self.t.write_reg(LR, self.ret)?;
        self.t.write_reg(PC, pc & !1)?;
        self.t.write_reg(XPSR, 0x0100_0000)?; // Thumb
        self.t.write32(DHCSR, DBGKEY | 0x1 | 0x2 | 0x8)?; // 暂停状态下先置 C_MASKINTS（架构要求）
        self.t.write32(DHCSR, DBGKEY | 0x1 | 0x8)?; // 运行，屏蔽中断
        self.wait_halt(timeout_ms)?;
        self.t.read_reg(PC)
    }

    /// 调用算法函数，返回 R0
    pub fn call(&mut self, fn_offset: u32, args: &[u32], timeout_ms: u64) -> Result<u32, String> {
        let mut regs: Vec<(u32, u32)> = args.iter().enumerate().map(|(i, v)| (i as u32, *v)).collect();
        regs.push((R9, self.sb)); // static base：FLM 是 RWPI 编译，必须设
        let pc = self.run_until_bkpt(self.algo_base + fn_offset, &regs, timeout_ms)?;
        if (pc & !1) != (self.ret & !1) {
            return Err(format!("算法未正常返回（PC=0x{pc:x}）：R9 / 栈 / 算法文件和芯片对不上"));
        }
        self.t.read_reg(R0)
    }

    pub fn program(&mut self, algo: &FlashAlgo, target: &McuTarget, segs: &[Segment], opts: ProgramOptions, progress: Progress<'_>) -> Result<(), String> {
        let dev = &algo.device;
        let fill = dev.val_empty;
        let sectors = sector_map(dev);
        let flash_end = dev.dev_adr as u64 + dev.sz_dev as u64;
        if dev.sz_page == 0 {
            return Err("FLM 的页大小为 0".into());
        }
        for s in segs {
            let end = s.address as u64 + s.data.len() as u64;
            if (s.address < dev.dev_adr) || end > flash_end {
                return Err(format!("数据 0x{:x}–0x{end:x} 超出 Flash 范围 0x{:x}–0x{flash_end:x}", s.address, dev.dev_adr));
            }
        }

        // 1) 把所有段按页铺开，记录被覆盖的页和扇区
        let mut pages: std::collections::BTreeMap<u32, Vec<u8>> = std::collections::BTreeMap::new();
        for s in segs {
            let mut i = 0usize;
            while i < s.data.len() {
                let a = s.address + i as u32;
                let pa = a - ((a - dev.dev_adr) % dev.sz_page);
                let pg = pages.entry(pa).or_insert_with(|| vec![fill; dev.sz_page as usize]);
                let n = (s.data.len() - i).min((pa + dev.sz_page - a) as usize);
                let off = (a - pa) as usize;
                pg[off..off + n].copy_from_slice(&s.data[i..i + n]);
                i += n;
            }
        }
        let page_addrs: Vec<u32> = pages.keys().copied().collect();
        let touched: Vec<(u32, u32)> = sectors
            .iter()
            .copied()
            .filter(|&(sa, ss)| page_addrs.iter().any(|&p| (p as u64) < sa as u64 + ss as u64 && p as u64 + dev.sz_page as u64 > sa as u64))
            .collect();

        self.reset_halt(target)?;
        self.load_algo(algo, target)?;
        let fns = algo.fns.clone();
        let erase_to = (dev.to_erase.max(500) as u64) * 4;

        // 2) 擦除
        if let Some(init) = fns.init
            && self.call(init, &[dev.dev_adr, 0, 1], 5000)? != 0
        {
            return Err("Init（擦除）失败".into());
        }
        match (opts.chip_erase, fns.erase_chip) {
            (true, Some(ec)) => {
                progress("整片擦除", 0, 1);
                if self.call(ec, &[], 120_000)? != 0 {
                    return Err("整片擦除失败".into());
                }
                progress("整片擦除", 1, 1);
            }
            _ => {
                for (i, &(sa, _)) in touched.iter().enumerate() {
                    self.check_cancel()?;
                    progress("擦除扇区", i as u64, touched.len() as u64);
                    let r = self.call(fns.erase_sector, &[sa], erase_to)?;
                    if r != 0 {
                        return Err(format!("擦除扇区 0x{sa:x} 失败（返回 {r}）"));
                    }
                }
                progress("擦除扇区", touched.len() as u64, touched.len() as u64);
            }
        }
        if let Some(u) = fns.un_init {
            self.call(u, &[1], 5000)?;
        }

        // 3) 编程（跳过全空页）
        if let Some(init) = fns.init
            && self.call(init, &[dev.dev_adr, 0, 2], 5000)? != 0
        {
            return Err("Init（编程）失败".into());
        }
        let prog_to = (dev.to_prog.max(100) as u64) * 10;
        for (i, pa) in page_addrs.iter().enumerate() {
            self.check_cancel()?;
            progress("编程", i as u64, page_addrs.len() as u64);
            let pg = &pages[pa];
            if pg.iter().all(|b| *b == fill) {
                continue;
            }
            let pg = pg.clone();
            self.write_bytes(self.buf, &pg)?;
            let r = self.call(fns.program_page, &[*pa, dev.sz_page, self.buf], prog_to)?;
            if r != 0 {
                return Err(format!("编程 0x{pa:x} 失败（返回 {r}）"));
            }
        }
        progress("编程", page_addrs.len() as u64, page_addrs.len() as u64);
        if let Some(u) = fns.un_init {
            self.call(u, &[2], 5000)?;
        }

        // 4) 校验
        if opts.verify {
            self.verify(segs, progress)?;
        }
        Ok(())
    }

    /// 在目标 RAM 里跑 40 字节的 CRC32 小程序：R0=地址 R1=长度 → R0=CRC32(IEEE)
    fn crc_on_chip(&mut self, addr: u32, len: u32) -> Result<u32, String> {
        let pc = self.run_until_bkpt(self.buf, &[(R0, addr), (R1, len)], 10_000)?;
        if (pc & !1) != (self.ret & !1) {
            return Err(CRC_FALLBACK.into());
        }
        self.t.read_reg(R0)
    }

    pub fn verify(&mut self, segs: &[Segment], progress: Progress<'_>) -> Result<(), String> {
        let total: u64 = segs.iter().map(|s| s.data.len() as u64).sum();
        let code: Vec<u8> = CRC32_THUMB.iter().flat_map(|w| w.to_le_bytes()).collect();
        // 算法还没装进 RAM（页缓冲地址未定）时不跑小程序，直接读回比对
        let on_chip = self.buf != 0 && self.write_bytes(self.buf, &code).is_ok() && self.read_bytes(self.buf, code.len(), None).map(|b| b == code).unwrap_or(false);
        if on_chip {
            match self.verify_crc(segs, total, progress) {
                Ok(()) => {
                    (self.log)("芯片端 CRC32 校验通过".into());
                    return Ok(());
                }
                Err(e) if e == CRC_FALLBACK => (self.log)("芯片端 CRC32 不可用，改为逐字节读回校验".into()),
                Err(e) => return Err(e),
            }
        }
        let mut done = 0u64;
        for s in segs {
            let base = done;
            let mut cb = |n: u64| progress("校验", base + n, total);
            let back = self.read_bytes(s.address, s.data.len(), Some(&mut cb))?;
            if let Some(i) = back.iter().zip(&s.data).position(|(a, b)| a != b) {
                return Err(format!("校验失败 @0x{:x}：期望 0x{:02X}，读到 0x{:02X}", s.address + i as u32, s.data[i], back[i]));
            }
            done += s.data.len() as u64;
        }
        progress("校验", total, total);
        Ok(())
    }

    fn verify_crc(&mut self, segs: &[Segment], total: u64, progress: Progress<'_>) -> Result<(), String> {
        const CH: usize = 0x8000;
        let mut done = 0u64;
        for s in segs {
            let mut off = 0usize;
            while off < s.data.len() {
                self.check_cancel()?;
                let part = &s.data[off..(off + CH).min(s.data.len())];
                let at = s.address + off as u32;
                let got = self.crc_on_chip(at, part.len() as u32)?;
                if got != crc32(part) {
                    // CRC 不一致：读回这一块定位具体字节
                    let back = self.read_bytes(at, part.len(), None)?;
                    let i = back.iter().zip(part).position(|(a, b)| a != b).unwrap_or(0);
                    return Err(format!("校验失败 @0x{:x}：期望 0x{:02X}，读到 0x{:02X}", at + i as u32, part[i], back[i]));
                }
                done += part.len() as u64;
                progress("校验", done, total);
                off += CH;
            }
        }
        Ok(())
    }

    pub fn erase_chip(&mut self, algo: &FlashAlgo, target: &McuTarget, progress: Progress<'_>) -> Result<(), String> {
        self.reset_halt(target)?;
        self.load_algo(algo, target)?;
        let fns = algo.fns.clone();
        if let Some(init) = fns.init {
            self.call(init, &[algo.device.dev_adr, 0, 1], 5000)?;
        }
        if let Some(ec) = fns.erase_chip {
            progress("整片擦除", 0, 1);
            if self.call(ec, &[], 120_000)? != 0 {
                return Err("整片擦除失败".into());
            }
            progress("整片擦除", 1, 1);
        } else {
            let all = sector_map(&algo.device);
            for (i, &(sa, _)) in all.iter().enumerate() {
                self.check_cancel()?;
                progress("擦除扇区", i as u64, all.len() as u64);
                if self.call(fns.erase_sector, &[sa], 10_000)? != 0 {
                    return Err(format!("擦除 0x{sa:x} 失败"));
                }
            }
            progress("擦除扇区", all.len() as u64, all.len() as u64);
        }
        if let Some(u) = fns.un_init {
            self.call(u, &[1], 5000)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    // 模拟 Cortex-M + FLM：拦截「运行」，按 PC 执行对应函数的语义（照原工具 test/sim-mcu.mts）
    use super::*;
    use crate::flash::flm::parse_flm;
    use std::collections::HashMap;

    struct Sim {
        flash: Vec<u8>,
        ram: HashMap<u32, u8>,
        regs: [u32; 20],
        halted: bool,
        algo_base: u32,
        sb_expect: u32,
        fns: HashMap<u32, &'static str>,
        sector: u32,
        page: u32,
        calls: HashMap<&'static str, u32>,
        writes: Vec<(u32, u32)>,
        crc_breaks: bool,
        /// 线路掉了（复位运行之后）：重新握手之前每笔读写都 NO_ACK
        line_down: bool,
        reconnects: u32,
    }

    impl Sim {
        fn new(algo: &FlashAlgo, ram: u32) -> Self {
            let mut fns = HashMap::new();
            let f = &algo.fns;
            for (n, v) in [("Init", f.init), ("UnInit", f.un_init), ("EraseChip", f.erase_chip), ("EraseSector", Some(f.erase_sector)), ("ProgramPage", Some(f.program_page))] {
                if let Some(v) = v {
                    fns.insert(v & !1, n);
                }
            }
            Sim {
                flash: vec![0x5a; algo.device.sz_dev as usize],
                ram: HashMap::new(),
                regs: [0; 20],
                halted: true,
                algo_base: ram + 0x20,
                sb_expect: ram + 0x20 + algo.data_offset,
                fns,
                sector: algo.device.sectors[0].size,
                page: algo.device.sz_page,
                calls: HashMap::new(),
                writes: Vec::new(),
                crc_breaks: false,
                line_down: false,
                reconnects: 0,
            }
        }
        fn rd(&self, a: u32) -> u8 {
            if (a as usize) < self.flash.len() { self.flash[a as usize] } else { *self.ram.get(&a).unwrap_or(&0) }
        }
        fn run(&mut self) {
            let pc = self.regs[15];
            // 片上 CRC32 小程序：PC 指向页缓冲，开头字节 00 22 d2 43
            if [self.rd(pc), self.rd(pc + 1), self.rd(pc + 2), self.rd(pc + 3)] == [0x00, 0x22, 0xd2, 0x43] {
                let data: Vec<u8> = (0..self.regs[1]).map(|i| self.rd(self.regs[0] + i)).collect();
                *self.calls.entry("CRC32").or_default() += 1;
                self.regs[0] = crc32(&data);
                self.regs[15] = if self.crc_breaks { 0xdead } else { self.regs[14] & !1 };
                self.halted = true;
                return;
            }
            let name = self.fns.get(&(pc - self.algo_base)).copied().unwrap_or("?");
            *self.calls.entry(name).or_default() += 1;
            assert_eq!(self.regs[9], self.sb_expect, "R9 没设对");
            match name {
                "EraseSector" => {
                    let a = self.regs[0];
                    assert_eq!(a % self.sector, 0, "扇区未对齐");
                    self.flash[a as usize..(a + self.sector) as usize].fill(0xff);
                }
                "EraseChip" => self.flash.fill(0xff),
                "ProgramPage" => {
                    let (a, n, buf) = (self.regs[0], self.regs[1], self.regs[2]);
                    assert!(a % self.page == 0 && n == self.page, "页参数错");
                    for i in 0..n {
                        let b = self.rd(buf + i);
                        self.flash[(a + i) as usize] &= b;
                    }
                }
                _ => {}
            }
            self.regs[0] = 0;
            self.regs[15] = self.regs[14] & !1;
            self.halted = true;
        }
    }

    impl Target for Sim {
        fn read32(&mut self, a: u32) -> Result<u32, String> {
            if self.line_down {
                return Err("SWD 传输失败：ack=NO_ACK".into());
            }
            Ok(if a == DHCSR { if self.halted { S_HALT | (1 << 16) } else { 0 } } else { 0 })
        }
        fn write32(&mut self, a: u32, v: u32) -> Result<(), String> {
            if self.line_down {
                return Err("SWD 传输失败：ack=NO_ACK".into());
            }
            self.writes.push((a, v));
            if a == DHCSR {
                if v & 2 != 0 {
                    self.halted = true;
                } else {
                    self.halted = false;
                    self.run();
                }
            }
            Ok(())
        }
        fn read_block(&mut self, a: u32, n: usize) -> Result<Vec<u32>, String> {
            assert!((a & 0x3ff) as usize + n * 4 <= 0x400, "块读跨了 1KB");
            Ok((0..n as u32).map(|i| u32::from_le_bytes([self.rd(a + i * 4), self.rd(a + i * 4 + 1), self.rd(a + i * 4 + 2), self.rd(a + i * 4 + 3)])).collect())
        }
        fn write_block(&mut self, a: u32, v: &[u32]) -> Result<(), String> {
            assert!((a & 0x3ff) as usize + v.len() * 4 <= 0x400, "块写跨了 1KB");
            assert!(a as usize >= self.flash.len(), "直接写了 Flash：0x{a:X}");
            for (i, w) in v.iter().enumerate() {
                for (j, b) in w.to_le_bytes().iter().enumerate() {
                    self.ram.insert(a + (i * 4 + j) as u32, *b);
                }
            }
            Ok(())
        }
        fn read_reg(&mut self, r: u32) -> Result<u32, String> {
            Ok(self.regs[r as usize])
        }
        fn write_reg(&mut self, r: u32, v: u32) -> Result<(), String> {
            self.regs[r as usize] = v;
            Ok(())
        }
        fn reconnect(&mut self) -> Result<(), String> {
            self.line_down = false;
            self.reconnects += 1;
            Ok(())
        }
    }

    fn run_case(flm: &[u8], ram: u32, haltw: Vec<(u32, u32)>) {
        let algo = parse_flm(flm).unwrap();
        let mut sim = Sim::new(&algo, ram);
        let cancel = AtomicBool::new(false);
        // 跨扇区、不对齐的两段
        let seg1: Vec<u8> = (0..0x3100u32).map(|i| (i * 7) as u8).collect();
        let seg2: Vec<u8> = (0..0x123u32).map(|i| (i * 13 + 1) as u8).collect();
        let segs = vec![Segment { address: 0, data: seg1.clone() }, Segment { address: 0x40010, data: seg2 }];
        let target = McuTarget { ram_base: ram, ram_size: 0x8000, halt_writes: haltw.clone() };
        let mut stages = Vec::new();
        {
            let mut f = McuFlasher::new(&mut sim, &cancel);
            f.program(&algo, &target, &segs, ProgramOptions { chip_erase: false, verify: true }, &mut |s, _, _| {
                if stages.last().map(|x: &String| x.as_str()) != Some(s) {
                    stages.push(s.to_string());
                }
            })
            .unwrap();
        }
        assert_eq!(stages, vec!["擦除扇区", "编程", "校验"]);
        // 只擦用到的扇区：0x4000 在第一个 8K 扇区之后、第二段所在扇区之前，保持原样
        assert_eq!(sim.flash[0x4000], 0x5a);
        assert_eq!(sim.flash[0x3100], 0xff);
        assert_eq!(&sim.flash[..seg1.len()], &seg1[..]);
        assert_eq!(sim.calls["EraseSector"], 3); // 0x0、0x2000、0x40000
        assert!(sim.calls["CRC32"] >= 2);
        // 看门狗冻结的写入在复位之后
        let reset_at = sim.writes.iter().position(|&(a, _)| a == AIRCR).unwrap();
        for w in &haltw {
            let at = sim.writes.iter().position(|x| x == w).expect("没写看门狗冻结寄存器");
            assert!(at > reset_at);
        }
        // 校验失败能定位：改坏一个字节，CRC 发现后读回定位
        sim.flash[0x10] ^= 1;
        let crc_before = sim.calls["CRC32"];
        let mut f = McuFlasher::new(&mut sim, &cancel);
        f.buf = ram + 0x1000;
        f.ret = ram;
        let e = f.verify(&segs, &mut |_, _, _| {}).unwrap_err();
        assert!(e.contains("@0x10"), "{e}");
        drop(f);
        assert!(sim.calls["CRC32"] > crc_before, "应该是芯片端 CRC 发现的");
    }

    #[test]
    fn hc32f4a0_simulated_flash() {
        run_case(include_bytes!("flm/HC32F4A0_2M.FLM"), 0x1FFE_0000, vec![(0xE004_2020, 0x7F_FFFF), (0xE004_2028, 0xFFF), (0xE004_2024, 0)]);
    }

    #[test]
    fn hc32f460_simulated_flash() {
        run_case(include_bytes!("flm/HC32F460_512K.FLM"), 0x1FFF_8000, vec![(0xE004_2020, 3), (0xE004_2024, 0)]);
    }

    #[test]
    fn crc_unavailable_falls_back_to_readback() {
        let algo = parse_flm(include_bytes!("flm/HC32F460_512K.FLM")).unwrap();
        let mut sim = Sim::new(&algo, 0x1FFF_8000);
        sim.crc_breaks = true;
        let cancel = AtomicBool::new(false);
        let segs = vec![Segment { address: 0x200, data: vec![1, 2, 3, 4, 5] }];
        let target = McuTarget { ram_base: 0x1FFF_8000, ram_size: 0x8000, halt_writes: vec![] };
        let logs = std::rc::Rc::new(std::cell::RefCell::new(Vec::<String>::new()));
        let l2 = logs.clone();
        let mut f = McuFlasher::new(&mut sim, &cancel);
        f.log = Box::new(move |m| l2.borrow_mut().push(m));
        f.program(&algo, &target, &segs, ProgramOptions { chip_erase: false, verify: true }, &mut |_, _, _| {}).unwrap();
        drop(f);
        assert!(logs.borrow().iter().any(|m| m.contains("逐字节")), "{:?}", logs.borrow());
    }

    #[test]
    fn rejects_data_outside_flash_and_stops_on_cancel() {
        let algo = parse_flm(include_bytes!("flm/HC32F460_512K.FLM")).unwrap();
        let mut sim = Sim::new(&algo, 0x1FFF_8000);
        let cancel = AtomicBool::new(false);
        let target = McuTarget { ram_base: 0x1FFF_8000, ram_size: 0x8000, halt_writes: vec![] };
        let mut f = McuFlasher::new(&mut sim, &cancel);
        let e = f.program(&algo, &target, &[Segment { address: 0x7FFFF, data: vec![1, 2] }], ProgramOptions { chip_erase: false, verify: false }, &mut |_, _, _| {}).unwrap_err();
        assert!(e.contains("超出 Flash 范围"), "{e}");
        cancel.store(true, Ordering::Relaxed);
        let e = f.program(&algo, &target, &[Segment { address: 0, data: vec![1; 4096] }], ProgramOptions { chip_erase: false, verify: false }, &mut |_, _, _| {}).unwrap_err();
        assert_eq!(e, "已停止");
    }

    #[test]
    fn ram_too_small_is_reported() {
        let algo = parse_flm(include_bytes!("flm/HC32F4A0_2M.FLM")).unwrap();
        let mut sim = Sim::new(&algo, 0x1FFE_0000);
        let cancel = AtomicBool::new(false);
        let target = McuTarget { ram_base: 0x1FFE_0000, ram_size: 0x1000, halt_writes: vec![] };
        let mut f = McuFlasher::new(&mut sim, &cancel);
        let e = f.load_algo(&algo, &target).unwrap_err();
        assert!(e.contains("RAM 不足"), "{e}");
    }

    /// 烧完复位运行，SWD 线路掉了；不断开重连接着烧第二块也要成（原来第一笔就是 NO_ACK）
    #[test]
    fn second_program_after_reset_run_reconnects_the_line() {
        let algo = parse_flm(include_bytes!("flm/HC32F460_512K.FLM")).unwrap();
        let mut sim = Sim::new(&algo, 0x1FFF_8000);
        let cancel = AtomicBool::new(false);
        let target = McuTarget { ram_base: 0x1FFF_8000, ram_size: 0x8000, halt_writes: vec![] };
        let segs = vec![Segment { address: 0, data: vec![7; 600] }];
        let opts = ProgramOptions { chip_erase: false, verify: true };
        {
            let mut f = McuFlasher::new(&mut sim, &cancel);
            f.program(&algo, &target, &segs, opts, &mut |_, _, _| {}).unwrap();
        }
        // 复位运行之后 SWD 线路掉了（模拟器里 reset_run 会触发一次假的运行，这里直接置位）
        sim.line_down = true;
        let mut f = McuFlasher::new(&mut sim, &cancel);
        f.program(&algo, &target, &segs, opts, &mut |_, _, _| {}).unwrap();
        drop(f);
        assert_eq!(sim.reconnects, 1);
        assert_eq!(&sim.flash[..600], &[7u8; 600][..]);
    }
}
