//! 部署编排（M3.5）：「部署包 + 通用引擎」。设计见 `docs/design.md` §5.5。
//!
//! - `pack`：部署包清单（`pack.toml`）的解析与校验、节点清单和参数的检查
//! - `transport`：经 SSH 在节点上执行脚本、推送文件
//! - `runner`：按清单在一组节点上跑一条命令（串行 / 并行 / 滚动，三态探测）
//!
//! 命令层、部署状态的存储和界面还没接上（下一批），所以暂时允许未使用的代码。
#![allow(dead_code)]

pub mod pack;
pub mod runner;
pub mod transport;

#[cfg(test)]
mod itest;
