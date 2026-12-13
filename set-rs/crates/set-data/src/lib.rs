//! set-data：K 线数据加载与存储。
//!
//! 当前提供：
//! - [`CsvBarSource`]：读取 CSV（列名兼容 time/timestamp、open/high/low/close、
//!   volume/tick_volume），自动识别秒/毫秒时间戳，按时间升序并对重复时间去重。
//! - [`MemoryBarSource`]：内存数据源，用于回测与单元测试。
//!
//! 说明：Python 版使用 parquet（`sim/data.py`）。Rust 侧 parquet/arrow 依赖较重，
//! 将在后续以可选 feature（`parquet`）接入；在此之前 CSV/JSONL 可作为导入导出格式。

pub mod source;

pub use source::{BarSource, CsvBarSource, DataError, MemoryBarSource};
