//! set-core：SET Rust 重写的核心领域层。
//!
//! 当前包含：
//! - [`config`]：数据路径、周期、策略参数（对齐 `sim/config.py`）
//! - [`indicators`]：EMA / ATR（对齐 `sim/data.py` 的 pandas ewm 口径）
//! - [`model`]：K 线、市场周期
//!
//! 后续 crate（set-data / set-exchange / set-broker / set-decision / set-gui）
//! 将在工作区中逐步加入。

pub mod config;
pub mod indicators;
pub mod model;

pub fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}
