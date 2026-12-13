//! set-broker：订单/账户/风控与（规划中的）模拟撮合。
//!
//! 当前提供：
//! - [`types`]：方向、订单、成交、账户；
//! - [`rules`]：方向、TP1 盈亏比与最小点距校验；
//! - [`risk`]：限额、当日亏损与一键熔断。
//!
//! 模拟撮合（PaperBroker）、持仓半仓止盈、同根 K 线 tick 判先后、
//! 手续费/滑点/资金费等将在后续迁移中补齐，并与 Python 引擎做一致性对比。

pub mod risk;
pub mod rules;
pub mod types;

pub use risk::{RiskError, RiskLimits, RiskManager};
pub use rules::LevelError;
pub use types::{Account, Fill, Order, OrderKind, OrderStatus, Side};
