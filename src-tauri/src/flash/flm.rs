// 解析 Keil/CMSIS 标准烧录算法（.FLM，本质是 ARM ELF）。
// 只依赖标准结构：PrgCode/PrgData 段 + FlashDevice 描述 + Init/EraseSector/ProgramPage 等导出函数，
// 因此任何厂商 Pack 里带的 FLM（华大 HC32、国民 N32 等）都可直接使用。规则照搬原烧录工具 src/mcu/flm.ts。

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FlashSector {
    pub size: u32,
    /// 相对 DevAdr
    pub offset: u32,
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FlashDevice {
    pub name: String,
    pub dev_type: u16,
    pub dev_adr: u32,
    pub sz_dev: u32,
    pub sz_page: u32,
    pub val_empty: u8,
    /// 编程超时（ms）
    pub to_prog: u32,
    /// 擦除超时（ms）
    pub to_erase: u32,
    pub sectors: Vec<FlashSector>,
}

#[derive(Debug, Clone, Default, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AlgoFns {
    pub init: Option<u32>,
    pub un_init: Option<u32>,
    pub erase_chip: Option<u32>,
    pub erase_sector: u32,
    pub program_page: u32,
    pub verify: Option<u32>,
    pub blank_check: Option<u32>,
}

#[derive(Debug, Clone)]
pub struct FlashAlgo {
    /// 需要拷入目标 RAM 的镜像（PrgCode + PrgData + 零初始化段），从 VMA 0 开始
    pub image: Vec<u8>,
    /// PrgData 在镜像内的偏移，用作 R9 static base
    pub data_offset: u32,
    /// 各函数在镜像内的偏移（Thumb，调用时 |1）
    pub fns: AlgoFns,
    pub device: FlashDevice,
}

struct Section {
    name: String,
    kind: u32,
    flags: u32,
    addr: u32,
    offset: u32,
    size: u32,
    link: u32,
}

const SHT_SYMTAB: u32 = 2;
const SHT_NOBITS: u32 = 8;
const SHF_ALLOC: u32 = 2;

fn u16le(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}
fn u32le(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

pub fn parse_flm(buf: &[u8]) -> Result<FlashAlgo, String> {
    if buf.len() < 52 {
        return Err("不是 ELF 文件（FLM 应为 ARM ELF）".into());
    }
    if u32::from_be_bytes([buf[0], buf[1], buf[2], buf[3]]) != 0x7f45_4c46 {
        return Err("不是 ELF 文件（FLM 应为 ARM ELF）".into());
    }
    if buf[4] != 1 || buf[5] != 1 {
        return Err("只支持 32 位小端 ELF".into());
    }
    let shoff = u32le(buf, 0x20) as usize;
    let shentsize = u16le(buf, 0x2e) as usize;
    let shnum = u16le(buf, 0x30) as usize;
    let shstrndx = u16le(buf, 0x32) as usize;

    let str_at = |tab_off: usize, off: usize| -> String {
        let mut s = String::new();
        let mut p = tab_off.saturating_add(off);
        while p < buf.len() && buf[p] != 0 {
            s.push(buf[p] as char);
            p += 1;
        }
        s
    };
    let hdr = |i: usize| -> Result<Section, String> {
        let o = shoff + i * shentsize;
        if o + 40 > buf.len() {
            return Err("FLM 节头表损坏".into());
        }
        Ok(Section {
            name: String::new(),
            kind: u32le(buf, o + 4),
            flags: u32le(buf, o + 8),
            addr: u32le(buf, o + 12),
            offset: u32le(buf, o + 16),
            size: u32le(buf, o + 20),
            link: u32le(buf, o + 24),
        })
    };
    if shnum == 0 || shstrndx >= shnum {
        return Err("FLM 缺少节头表".into());
    }
    let shstr = hdr(shstrndx)?.offset as usize;
    let mut secs: Vec<Section> = Vec::with_capacity(shnum);
    for i in 0..shnum {
        let o = shoff + i * shentsize;
        if o + 40 > buf.len() {
            return Err("FLM 节头表损坏".into());
        }
        let name_off = u32le(buf, o) as usize;
        let mut h = hdr(i)?;
        h.name = str_at(shstr, name_off);
        secs.push(h);
    }

    // 符号表
    let symtab = secs.iter().find(|s| s.kind == SHT_SYMTAB).ok_or("FLM 缺少符号表")?;
    let strtab = secs.get(symtab.link as usize).ok_or("FLM 符号表损坏")?;
    let mut syms: std::collections::HashMap<String, u32> = std::collections::HashMap::new();
    let mut o = symtab.offset as usize;
    let end = (symtab.offset + symtab.size) as usize;
    while o + 16 <= end && o + 16 <= buf.len() {
        let name = str_at(strtab.offset as usize, u32le(buf, o) as usize);
        let value = u32le(buf, o + 4);
        let info = buf[o + 12];
        if !name.is_empty() && (info >> 4) == 1 {
            syms.insert(name, value);
        }
        o += 16;
    }

    // 拷贝算法本体（除 DevDscr 外所有 ALLOC 段）
    let load_secs: Vec<&Section> = secs
        .iter()
        .filter(|s| (s.flags & SHF_ALLOC) != 0 && s.name != "DevDscr" && s.size > 0)
        .collect();
    let prg_data = secs.iter().find(|s| s.name == "PrgData").ok_or("FLM 缺少 PrgCode/PrgData 段")?;
    let max_end = load_secs.iter().map(|s| s.addr.saturating_add(s.size)).max().unwrap_or(0);
    let img_len = ((max_end as usize) + 3) & !3;
    let mut image = vec![0u8; img_len];
    for s in &load_secs {
        if s.kind != SHT_NOBITS {
            let src = s.offset as usize;
            let len = s.size as usize;
            if src + len > buf.len() || s.addr as usize + len > image.len() {
                return Err("FLM 段超出文件范围".into());
            }
            image[s.addr as usize..s.addr as usize + len].copy_from_slice(&buf[src..src + len]);
        }
    }

    // FlashDevice 结构（FlashOS.h）
    let dev = secs.iter().find(|s| s.name == "DevDscr").ok_or("FLM 缺少 FlashDevice 描述")?;
    let dev_addr = *syms.get("FlashDevice").ok_or("FLM 缺少 FlashDevice 描述")?;
    let b = dev.offset as usize + (dev_addr.wrapping_sub(dev.addr)) as usize;
    let dev_end = (dev.offset + dev.size) as usize;
    if b + 160 > buf.len() || b + 160 > dev_end {
        return Err("FLM 的 FlashDevice 描述不完整".into());
    }
    let mut name = String::new();
    for i in 0..128 {
        let c = buf[b + 2 + i];
        if c == 0 {
            break;
        }
        name.push(c as char);
    }
    let mut sectors: Vec<FlashSector> = Vec::new();
    let mut so = b + 160;
    while so + 8 <= dev_end && so + 8 <= buf.len() {
        let size = u32le(buf, so);
        let offset = u32le(buf, so + 4);
        if size == 0xffff_ffff || offset == 0xffff_ffff {
            break;
        }
        sectors.push(FlashSector { size, offset });
        so += 8;
    }
    let device = FlashDevice {
        name,
        dev_type: u16le(buf, b + 130),
        dev_adr: u32le(buf, b + 132),
        sz_dev: u32le(buf, b + 136),
        sz_page: u32le(buf, b + 140),
        val_empty: buf[b + 148],
        to_prog: u32le(buf, b + 152),
        to_erase: u32le(buf, b + 156),
        sectors,
    };

    let need = |n: &str| -> Result<u32, String> { syms.get(n).copied().ok_or(format!("FLM 缺少函数 {n}")) };
    Ok(FlashAlgo {
        image,
        data_offset: prg_data.addr,
        fns: AlgoFns {
            init: syms.get("Init").copied(),
            un_init: syms.get("UnInit").copied(),
            erase_chip: syms.get("EraseChip").copied(),
            erase_sector: need("EraseSector")?,
            program_page: need("ProgramPage")?,
            verify: syms.get("Verify").copied(),
            blank_check: syms.get("BlankCheck").copied(),
        },
        device,
    })
}

/// 把 FlashDevice 的扇区描述展开成绝对地址的扇区列表
pub fn sector_map(dev: &FlashDevice) -> Vec<(u32, u32)> {
    let mut out = Vec::new();
    for (i, s) in dev.sectors.iter().enumerate() {
        let next = if i + 1 < dev.sectors.len() { dev.sectors[i + 1].offset } else { dev.sz_dev };
        if s.size == 0 {
            continue;
        }
        let mut off = s.offset;
        while off < next {
            out.push((dev.dev_adr.wrapping_add(off), s.size));
            off = off.saturating_add(s.size);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const F4A0: &[u8] = include_bytes!("flm/HC32F4A0_2M.FLM");
    const F460: &[u8] = include_bytes!("flm/HC32F460_512K.FLM");

    #[test]
    fn hc32f4a0_matches_reference_numbers() {
        let a = parse_flm(F4A0).unwrap();
        let d = &a.device;
        assert_eq!(d.dev_adr, 0);
        assert_eq!(d.sz_dev, 2 * 1024 * 1024);
        assert_eq!(d.sz_page, 2048);
        assert_eq!(d.sectors.len(), 1);
        assert_eq!(d.sectors[0].size, 8192);
        assert_eq!(d.sectors[0].offset, 0);
        assert_eq!(sector_map(d).len(), 256);
        assert_eq!(a.image.len(), 1668);
        assert_eq!(a.data_offset, 0x680);
        assert_eq!(d.val_empty, 0xFF);
        assert!(a.fns.init.is_some());
        assert!(a.fns.erase_chip.is_some());
    }

    #[test]
    fn hc32f460_matches_reference_numbers() {
        let a = parse_flm(F460).unwrap();
        let d = &a.device;
        assert_eq!(d.sz_dev, 512 * 1024);
        assert_eq!(d.sz_page, 512);
        assert_eq!(sector_map(d).len(), 64);
        assert_eq!(a.image.len(), 1332);
        assert_eq!(a.data_offset, 0x530);
        assert_eq!(d.name, "HC32F460 512kB Flash");
    }

    #[test]
    fn rejects_non_elf() {
        assert_eq!(parse_flm(&[0u8; 100]).unwrap_err(), "不是 ELF 文件（FLM 应为 ARM ELF）");
        let mut bad = F4A0.to_vec();
        bad[4] = 2;
        assert_eq!(parse_flm(&bad).unwrap_err(), "只支持 32 位小端 ELF");
    }
}
