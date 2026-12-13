//! 交易所归一化类型与错误。

use serde::{Deserialize, Serialize};

/// 支持的交易所。`Other` 用于尚未专门适配、但可走通用 ccxt 风格接口的平台。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ExchangeId {
    Binance,
    Bybit,
    Okx,
    Bitget,
    Coinbase,
    Kraken,
    Gate,
    Huobi,
    Other,
}

impl ExchangeId {
    pub fn as_str(self) -> &'static str {
        match self {
            ExchangeId::Binance => "binance",
            ExchangeId::Bybit => "bybit",
            ExchangeId::Okx => "okx",
            ExchangeId::Bitget => "bitget",
            ExchangeId::Coinbase => "coinbase",
            ExchangeId::Kraken => "kraken",
            ExchangeId::Gate => "gate",
            ExchangeId::Huobi => "huobi",
            ExchangeId::Other => "other",
        }
    }

    pub fn from_str(s: &str) -> Option<Self> {
        let s = s.trim().to_ascii_lowercase();
        Some(match s.as_str() {
            "binance" | "binance_spot" => ExchangeId::Binance,
            "bybit" => ExchangeId::Bybit,
            "okx" | "okex" => ExchangeId::Okx,
            "bitget" => ExchangeId::Bitget,
            "coinbase" | "coinbasepro" => ExchangeId::Coinbase,
            "kraken" => ExchangeId::Kraken,
            "gate" | "gateio" => ExchangeId::Gate,
            "huobi" | "htx" | "huobipro" => ExchangeId::Huobi,
            _ => return None,
        })
    }
}

/// 归一化交易对，统一用 `BTC/USDT` 形式。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Symbol {
    pub base: String,
    pub quote: String,
}

impl Symbol {
    pub fn new(base: impl Into<String>, quote: impl Into<String>) -> Self {
        Self {
            base: base.into().to_ascii_uppercase(),
            quote: quote.into().to_ascii_uppercase(),
        }
    }

    /// 解析 `BTC/USDT`（也容忍 `btc/usdt`、`BTCUSDT` 需显式用 [`Symbol::compact`] 反推）。
    pub fn parse(s: &str) -> Result<Self, ExchangeError> {
        let s = s.trim();
        let (base, quote) = s
            .split_once('/')
            .ok_or_else(|| ExchangeError::Invalid(format!("交易对需为 BASE/QUOTE 形式: {s}")))?;
        if base.is_empty() || quote.is_empty() {
            return Err(ExchangeError::Invalid(format!("交易对为空: {s}")));
        }
        Ok(Self::new(base, quote))
    }

    /// ccxt 风格：`BTC/USDT`。
    pub fn ccxt(&self) -> String {
        format!("{}/{}", self.base, self.quote)
    }

    /// 币安风格：`BTCUSDT`。
    pub fn compact(&self) -> String {
        format!("{}{}", self.base, self.quote)
    }
}

/// 买卖方向（与 set-broker 的方向语义保持一致）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Side {
    Buy,
    Sell,
}

/// 订单类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum OrderKind {
    Market,
    Limit,
}

/// 下单请求（交易所无关）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrderRequest {
    pub symbol: Symbol,
    pub side: Side,
    pub kind: OrderKind,
    pub quantity: f64,
    pub price: Option<f64>,
    pub client_order_id: Option<String>,
}

/// 账户余额（现货）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Balance {
    pub asset: String,
    pub free: f64,
    pub used: f64,
}

/// 交易所统一错误。
#[derive(Debug, thiserror::Error)]
pub enum ExchangeError {
    #[error("HTTP 请求失败: {0}")]
    Http(#[from] reqwest::Error),
    #[error("JSON 解析失败: {0}")]
    Json(#[from] serde_json::Error),
    #[error("交易所返回错误 code={code}: {msg}")]
    Api { code: i64, msg: String },
    #[error("参数错误: {0}")]
    Invalid(String),
    #[error("该交易所/接口尚未适配: {0}")]
    Unsupported(String),
    #[error("鉴权失败: {0}")]
    Auth(String),
    #[error("触发限流，请退避后重试")]
    RateLimited,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn symbol_parse_and_formats() {
        let s = Symbol::parse("btc/usdt").unwrap();
        assert_eq!(s.base, "BTC");
        assert_eq!(s.quote, "USDT");
        assert_eq!(s.ccxt(), "BTC/USDT");
        assert_eq!(s.compact(), "BTCUSDT");
    }

    #[test]
    fn symbol_rejects_bad_format() {
        assert!(matches!(
            Symbol::parse("BTCUSDT"),
            Err(ExchangeError::Invalid(_))
        ));
        assert!(matches!(
            Symbol::parse("BTC/"),
            Err(ExchangeError::Invalid(_))
        ));
    }

    #[test]
    fn exchange_id_roundtrip() {
        assert_eq!(
            ExchangeId::from_str("binance_spot"),
            Some(ExchangeId::Binance)
        );
        assert_eq!(ExchangeId::Bybit.as_str(), "bybit");
        assert_eq!(ExchangeId::from_str("nope"), None);
    }
}
