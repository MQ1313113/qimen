// MCU 芯片配置（RAM 地址、内置 FLM、复位暂停后要写的看门狗冻结寄存器）。照搬原烧录工具 src/mcu/chips.ts。

use serde::Serialize;

pub struct ChipProfile {
    pub id: &'static str,
    pub name: &'static str,
    pub vendor: &'static str,
    pub ram_base: u32,
    pub ram_size: u32,
    /// 给算法用的 RAM 大小（取保守值）
    pub flm: Option<&'static [u8]>,
    pub flm_name: Option<&'static str>,
    /// 复位暂停后写入的寄存器 [地址, 值]
    pub halt_writes: Vec<(u32, u32)>,
    pub note: &'static str,
}

const HC32F4A0_DBG: [(u32, u32); 3] = [(0xE004_2020, 0x007F_FFFF), (0xE004_2028, 0x0000_0FFF), (0xE004_2024, 0)];
const HC32F460_DBG: [(u32, u32); 2] = [(0xE004_2020, 0x3), (0xE004_2024, 0)];

// HC32 调试控制器 DBGC（基址 0xE0042000）：MCUSTPCTL @+0x20、MCUTRACECTL @+0x24、MCUSTPCTL2 @+0x28。
// 内核调试暂停时冻结看门狗（SWDT/WDT）和定时器，否则固件在 ICG 里配置了上电自启看门狗时，
// 停核几秒后芯片会被看门狗复位，SWD 随即报错。（取值与华大参考烧录页一致）
const HC32F4A0_FLM: &[u8] = include_bytes!("flm/HC32F4A0_2M.FLM");
const HC32F460_FLM: &[u8] = include_bytes!("flm/HC32F460_512K.FLM");

pub fn profiles() -> Vec<ChipProfile> {
    vec![
        ChipProfile {
            id: "hc32f4a0",
            name: "HC32F4A0",
            vendor: "华大",
            ram_base: 0x1FFE_0000,
            ram_size: 0x10000,
            flm: Some(HC32F4A0_FLM),
            flm_name: Some("HC32F4A0_2M.FLM"),
            halt_writes: HC32F4A0_DBG.to_vec(),
            note: "内置 HC32F4A0_2M.FLM（华大官方 DDL）",
        },
        ChipProfile {
            id: "hc32f460",
            name: "HC32F460",
            vendor: "华大",
            ram_base: 0x1FFF_8000,
            ram_size: 0x8000,
            flm: Some(HC32F460_FLM),
            flm_name: Some("HC32F460_512K.FLM"),
            halt_writes: HC32F460_DBG.to_vec(),
            note: "内置 HC32F460_512K.FLM（华大官方 Pack 1.0.11）；256K 型号请加载 HC32F460_256K.FLM",
        },
        ChipProfile {
            id: "custom",
            name: "自定义",
            vendor: "任意 Cortex-M",
            ram_base: 0x2000_0000,
            ram_size: 0x4000,
            flm: None,
            flm_name: None,
            halt_writes: Vec::new(),
            note: "加载对应 Pack 中的 .FLM 并填写 RAM 起始地址",
        },
    ]
}

pub fn find(id: &str) -> Option<ChipProfile> {
    profiles().into_iter().find(|c| c.id == id)
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChipInfo {
    pub id: String,
    pub name: String,
    pub vendor: String,
    pub ram_base: u32,
    pub ram_size: u32,
    pub flm_name: Option<String>,
    pub has_flm: bool,
    pub note: String,
}

pub fn chip_infos() -> Vec<ChipInfo> {
    profiles()
        .into_iter()
        .map(|c| ChipInfo {
            id: c.id.into(),
            name: c.name.into(),
            vendor: c.vendor.into(),
            ram_base: c.ram_base,
            ram_size: c.ram_size,
            flm_name: c.flm_name.map(|s| s.into()),
            has_flm: c.flm.is_some(),
            note: c.note.into(),
        })
        .collect()
}

/// 给界面看的 FLM 摘要
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FlmInfo {
    pub name: String,
    pub dev_adr: u32,
    pub sz_dev: u32,
    pub sz_page: u32,
    pub sector_sizes: Vec<u32>,
    pub image_size: u32,
    pub sector_count: usize,
}

pub fn flm_info(algo: &super::flm::FlashAlgo) -> FlmInfo {
    let mut sizes: Vec<u32> = algo.device.sectors.iter().map(|s| s.size).collect();
    sizes.sort_unstable();
    sizes.dedup();
    FlmInfo {
        name: algo.device.name.clone(),
        dev_adr: algo.device.dev_adr,
        sz_dev: algo.device.sz_dev,
        sz_page: algo.device.sz_page,
        sector_sizes: sizes,
        image_size: algo.image.len() as u32,
        sector_count: super::flm::sector_map(&algo.device).len(),
    }
}
