//! 多交易所行情源统一入口。

use set_core::model::Bar;

use crate::binance::BinanceSpot;
use crate::bybit::BybitSpot;
use crate::gate::GateSpot;
use crate::huobi::HuobiSpot;
use crate::market::MarketData;
use crate::okx::OkxSpot;
use crate::types::{ExchangeError, ExchangeId, Symbol};

/// 已适配的公共行情源（无需密钥）。
#[derive(Debug, Clone)]
pub enum MarketSource {
    Binance(BinanceSpot),
    Bybit(BybitSpot),
    Okx(OkxSpot),
    Gate(GateSpot),
    Huobi(HuobiSpot),
}

impl MarketSource {
    /// 按交易所 ID 构造默认行情源（读取各自的 `*_API_BASE` 环境变量）。
    pub fn from_id(id: ExchangeId) -> Result<Self, ExchangeError> {
        match id {
            ExchangeId::Binance => Ok(Self::Binance(BinanceSpot::new())),
            ExchangeId::Bybit => Ok(Self::Bybit(BybitSpot::new())),
            ExchangeId::Okx => Ok(Self::Okx(OkxSpot::new())),
            ExchangeId::Gate => Ok(Self::Gate(GateSpot::new())),
            ExchangeId::Huobi => Ok(Self::Huobi(HuobiSpot::new())),
            other => Err(ExchangeError::Unsupported(format!(
                "{} 的公共行情尚未适配",
                other.as_str()
            ))),
        }
    }

    /// 用自定义基础地址构造（用于代理/备用域名）。
    pub fn with_base(id: ExchangeId, base: impl Into<String>) -> Result<Self, ExchangeError> {
        let base = base.into();
        match id {
            ExchangeId::Binance => Ok(Self::Binance(BinanceSpot::with_base(base))),
            ExchangeId::Bybit => Ok(Self::Bybit(BybitSpot::with_base(base))),
            ExchangeId::Okx => Ok(Self::Okx(OkxSpot::with_base(base))),
            ExchangeId::Gate => Ok(Self::Gate(GateSpot::with_base(base))),
            ExchangeId::Huobi => Ok(Self::Huobi(HuobiSpot::with_base(base))),
            other => Err(ExchangeError::Unsupported(format!(
                "{} 的公共行情尚未适配",
                other.as_str()
            ))),
        }
    }

    pub fn id(&self) -> ExchangeId {
        match self {
            MarketSource::Binance(_) => ExchangeId::Binance,
            MarketSource::Bybit(_) => ExchangeId::Bybit,
            MarketSource::Okx(_) => ExchangeId::Okx,
            MarketSource::Gate(_) => ExchangeId::Gate,
            MarketSource::Huobi(_) => ExchangeId::Huobi,
        }
    }
}

impl MarketData for MarketSource {
    async fn klines(
        &self,
        symbol: &Symbol,
        interval: &str,
        limit: u32,
    ) -> Result<Vec<Bar>, ExchangeError> {
        match self {
            MarketSource::Binance(c) => c.klines(symbol, interval, limit).await,
            MarketSource::Bybit(c) => c.klines(symbol, interval, limit).await,
            MarketSource::Okx(c) => c.klines(symbol, interval, limit).await,
            MarketSource::Gate(c) => c.klines(symbol, interval, limit).await,
            MarketSource::Huobi(c) => c.klines(symbol, interval, limit).await,
        }
    }

    async fn last_price(&self, symbol: &Symbol) -> Result<f64, ExchangeError> {
        match self {
            MarketSource::Binance(c) => c.last_price(symbol).await,
            MarketSource::Bybit(c) => c.last_price(symbol).await,
            MarketSource::Okx(c) => c.last_price(symbol).await,
            MarketSource::Gate(c) => c.last_price(symbol).await,
            MarketSource::Huobi(c) => c.last_price(symbol).await,
        }
    }
}
