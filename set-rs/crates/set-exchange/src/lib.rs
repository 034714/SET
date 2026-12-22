//! set-exchange：多交易所统一接入层。
//!
//! 目标是用一套归一化接口屏蔽各交易所差异（交易对格式、K 线字段、精度、限速、
//! 签名与下单语义）。当前已实现：
//! - [`ExchangeId`] / [`Symbol`]：交易所与交易对归一化；
//! - [`MarketData`]：公共行情接口（K 线、最新价）；
//! - 合约私有交易：Binance USD-M、Gate 合约、OKX 合约。
//!
//! 旧现货私有交易客户端与统一 trait 已移除；公共行情客户端仍为只读。

pub mod binance;
pub mod bybit;
pub mod crypto;
pub mod draft;
pub mod futures;
pub mod futures_market;
pub mod gate;
pub mod gate_futures;
pub mod http;
pub mod huobi;
pub mod market;
pub mod okx;
pub mod okx_futures;
pub mod private;
pub mod source;
pub mod trigger;
pub mod types;

pub use binance::BinanceSpot;
pub use bybit::BybitSpot;
pub use draft::{
    capabilities, make_draft, AmendCapability, ExchangeCapabilities, OrderDraft, SignalMetaDraft,
};
pub use futures::{
    decode_cursor, encode_cursor, in_time_window, parse_history_time_ms, validate_client_order_id,
    validate_order_precision, BinanceFutures, FuturesAccount, FuturesLeverageResult, FuturesOrder,
    FuturesOrderReceipt, FuturesTrade, FuturesTrading, HistoryPage, HistoryQuery, OrderFilters,
    PositionRisk,
};
pub use futures_market::FuturesMarketSource;
pub use gate::GateSpot;
pub use gate_futures::{GateContractSpec, GateFutures};
pub use huobi::HuobiSpot;
pub use market::MarketData;
pub use okx::OkxSpot;
pub use okx_futures::{okx_inst_id, okx_swap_inst_id, OkxContractSpec, OkxFutures};
pub use private::PrivateConfig;
pub use source::MarketSource;
pub use trigger::{validate_trigger_req, TriggerKind, TriggerOrderReq};
pub use types::{ExchangeError, ExchangeId, Symbol};
