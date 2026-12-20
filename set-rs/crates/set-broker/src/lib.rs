//! set-broker：订单/账户/风控与（规划中的）模拟撮合。
//!
//! 当前提供：
//! - [`types`]：方向、订单、成交、账户；
//! - [`rules`]：方向、TP1 盈亏比与最小点距校验；
//! - [`risk`]：限额、当日亏损与一键熔断；
//! - [`paper`]：OHLC 保守模拟撮合、TP1 半仓止盈、成本折算 R。
//!
//! 同根 K 线 tick 判先后、资金费、真实交易所签名下单将在后续补齐，
//! 并与 Python 引擎做一致性对比。

pub mod intent;
pub mod journal;
pub mod mode;
pub mod paper;
pub mod recovery;
pub mod replay;
pub mod review;
pub mod risk;
pub mod rules;
pub mod types;
pub mod validation;

pub use intent::{OrderIntent, OrderSource};
pub use journal::{
    AmendError, CloseError, EquityPoint, JournalSummary, Performance, TradeJournal, TradeRecord,
};
pub use mode::{LiveConfirm, TradingMode};
pub use paper::{
    ExecutionCosts, ExitAdvance, ExitReason, ExitRecord, FundingConfig, MarginConfig, MarginMode,
    PaperBroker, Position, SlippageModel,
};
pub use recovery::{NetworkErrorClass, RecoveryReport, RetryPolicy, RiskSnapshot};
pub use replay::{seeded_bars, ReplayCursor};
pub use review::{NewSignal, ReviewJournal, ReviewStatus, ReviewSummary, SignalReviewRecord};
pub use risk::{
    RiskDecision, RiskError, RiskGate, RiskLimits, RiskManager, RiskReason, RiskRejection,
    RiskRequest,
};
pub use rules::{
    enforce_levels, min_distance_ok, EnforcedLevels, LevelError, RuleAdjustment, RulePolicy,
};
pub use types::{Account, Fill, Order, OrderKind, OrderStatus, Side};
pub use validation::OrderInputError;
