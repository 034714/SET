//! set-exchange：多交易所统一接入层。
//!
//! 目标是用一套归一化接口屏蔽各交易所差异（交易对格式、K 线字段、精度、限速、
//! 签名与下单语义）。当前已实现：
//! - [`ExchangeId`] / [`Symbol`]：交易所与交易对归一化；
//! - [`MarketData`]：行情接口（K 线、最新价）；
//! - [`binance::BinanceSpot`]：币安现货公共行情（无需密钥）。
//!
//! 私有交易（HMAC 签名、下单、撤单、余额、持仓）将在后续接入，
//! 且默认只开放“读取 + 现货交易”，禁止提币权限。

pub mod binance;
pub mod bybit;
pub mod crypto;
pub mod futures;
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
pub use futures::{
    decode_cursor, encode_cursor, in_time_window, parse_history_time_ms, validate_client_order_id,
    validate_order_precision, BinanceFutures, FuturesAccount, FuturesLeverageResult, FuturesOrder,
    FuturesOrderReceipt, FuturesTrade, FuturesTrading, HistoryPage, HistoryQuery, OrderFilters,
    PositionRisk,
};
pub use gate::{GatePrivate, GateSpot};
pub use gate_futures::{GateContractSpec, GateFutures};
pub use huobi::{HuobiPrivate, HuobiSpot};
pub use market::MarketData;
pub use okx::OkxSpot;
pub use okx_futures::{okx_inst_id, okx_swap_inst_id, OkxContractSpec, OkxFutures};
pub use private::{Balance, BinancePrivate, OrderReceipt, PrivateConfig, PrivateTrading};
pub use source::MarketSource;
pub use trigger::{validate_trigger_req, TriggerKind, TriggerOrderReq};
pub use types::{ExchangeError, ExchangeId, Symbol};
