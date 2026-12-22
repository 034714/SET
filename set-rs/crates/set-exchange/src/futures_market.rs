//! 合约公共行情（无需密钥）：Binance USD-M 永续、Gate USDT 永续、OKX 永续。
//!
//! 本应用只做合约，因此图表/实时行情默认走合约端点；现货公共行情保留在
//! `binance`/`gate`/`okx` 模块，仅作为 `market=spot` 的兜底。
//!
//! 注意：沙箱/国内网络可能无法直连 `fapi.binance.com`、`www.okx.com`，
//! 可通过各自的 `*_API_BASE` 环境变量指向备用域名/代理；真实联网解析需在
//! 可访问对应域名的环境回归，本模块单测全部使用 fixture，不发起真实请求。

use reqwest::Client;
use serde_json::Value;
use set_core::model::Bar;

use crate::binance::parse_klines as parse_binance_klines;
use crate::gate::gate_symbol;
use crate::http::{build_client, get_json};
use crate::market::MarketData;
use crate::okx::parse_klines as parse_okx_klines;
use crate::types::{ExchangeError, ExchangeId, Symbol};

/// 币安 USD-M 永续公共行情（`fapi.binance.com`）。
#[derive(Debug, Clone)]
pub struct BinanceFuturesMarket {
    http: Client,
    base: String,
}

impl BinanceFuturesMarket {
    pub fn new() -> Self {
        let base = std::env::var("BINANCE_FAPI_BASE")
            .unwrap_or_else(|_| "https://fapi.binance.com".to_string());
        Self::with_base(base)
    }

    pub fn with_base(base: impl Into<String>) -> Self {
        Self {
            http: build_client(),
            base: base.into().trim_end_matches('/').to_string(),
        }
    }
}

impl Default for BinanceFuturesMarket {
    fn default() -> Self {
        Self::new()
    }
}

fn binance_interval(interval: &str) -> Result<&'static str, ExchangeError> {
    Ok(match interval {
        "1m" => "1m",
        "3m" => "3m",
        "5m" => "5m",
        "15m" => "15m",
        "30m" => "30m",
        "1h" => "1h",
        "2h" => "2h",
        "4h" => "4h",
        "6h" => "6h",
        "8h" => "8h",
        "12h" => "12h",
        "1d" => "1d",
        "3d" => "3d",
        "1w" => "1w",
        "1M" => "1M",
        other => {
            return Err(ExchangeError::Invalid(format!(
                "币安合约不支持周期 {other}"
            )))
        }
    })
}

impl MarketData for BinanceFuturesMarket {
    async fn klines(
        &self,
        symbol: &Symbol,
        interval: &str,
        limit: u32,
    ) -> Result<Vec<Bar>, ExchangeError> {
        let itv = binance_interval(interval)?;
        if limit == 0 || limit > 1500 {
            return Err(ExchangeError::Invalid("limit 需在 1..=1500".into()));
        }
        let path = format!(
            "/fapi/v1/klines?symbol={}&interval={}&limit={}",
            symbol.compact(),
            itv,
            limit
        );
        let v = get_json(&self.http, &self.base, &path).await?;
        let raw: Vec<Vec<Value>> = serde_json::from_value(v)
            .map_err(|e| ExchangeError::Invalid(format!("币安合约 K 线响应解析失败: {e}")))?;
        parse_binance_klines(&raw)
    }

    async fn last_price(&self, symbol: &Symbol) -> Result<f64, ExchangeError> {
        let path = format!("/fapi/v1/ticker/price?symbol={}", symbol.compact());
        let v = get_json(&self.http, &self.base, &path).await?;
        let price = v
            .get("price")
            .and_then(|p| p.as_str())
            .ok_or_else(|| ExchangeError::Invalid("响应缺少 price 字段".into()))?;
        price
            .parse::<f64>()
            .map_err(|_| ExchangeError::Invalid("price 不是合法数字".into()))
    }
}

/// Gate USDT 永续公共行情（`api.gateio.ws/api/v4`）。
#[derive(Debug, Clone)]
pub struct GateFuturesMarket {
    http: Client,
    base: String,
}

impl GateFuturesMarket {
    pub fn new() -> Self {
        let base = std::env::var("GATE_API_BASE")
            .unwrap_or_else(|_| "https://api.gateio.ws/api/v4".to_string());
        Self::with_base(base)
    }

    pub fn with_base(base: impl Into<String>) -> Self {
        Self {
            http: build_client(),
            base: base.into().trim_end_matches('/').to_string(),
        }
    }
}

impl Default for GateFuturesMarket {
    fn default() -> Self {
        Self::new()
    }
}

fn gate_interval(interval: &str) -> Result<&'static str, ExchangeError> {
    Ok(match interval {
        "1m" => "1m",
        "5m" => "5m",
        "15m" => "15m",
        "30m" => "30m",
        "1h" => "1h",
        "4h" => "4h",
        "1d" => "1d",
        other => {
            return Err(ExchangeError::Invalid(format!(
                "Gate 合约不支持周期 {other}"
            )))
        }
    })
}

impl MarketData for GateFuturesMarket {
    async fn klines(
        &self,
        symbol: &Symbol,
        interval: &str,
        limit: u32,
    ) -> Result<Vec<Bar>, ExchangeError> {
        let itv = gate_interval(interval)?;
        if limit == 0 || limit > 2000 {
            return Err(ExchangeError::Invalid("limit 需在 1..=2000".into()));
        }
        let path = format!(
            "/futures/usdt/candlesticks?contract={}&interval={}&limit={}",
            gate_symbol(symbol),
            itv,
            limit
        );
        let v = get_json(&self.http, &self.base, &path).await?;
        let arr = v
            .as_array()
            .ok_or_else(|| ExchangeError::Invalid("Gate 合约 K 线响应不是数组".into()))?;
        parse_gate_futures_klines(arr)
    }

    async fn last_price(&self, symbol: &Symbol) -> Result<f64, ExchangeError> {
        let path = format!("/futures/usdt/tickers?contract={}", gate_symbol(symbol));
        let v = get_json(&self.http, &self.base, &path).await?;
        let price = v
            .as_array()
            .and_then(|a| a.first())
            .and_then(|t| t.get("last"))
            .and_then(|p| p.as_str())
            .ok_or_else(|| ExchangeError::Invalid("响应缺少 ticker.last".into()))?;
        price
            .parse::<f64>()
            .map_err(|_| ExchangeError::Invalid("last 不是合法数字".into()))
    }
}

/// Gate 合约 K 线为对象数组：`{t(秒), o, h, l, c, v, sum}`，按时间升序。
pub fn parse_gate_futures_klines(rows: &[Value]) -> Result<Vec<Bar>, ExchangeError> {
    let mut bars = Vec::with_capacity(rows.len());
    for row in rows {
        let t = row
            .get("t")
            .and_then(|x| x.as_i64())
            .or_else(|| {
                row.get("t")
                    .and_then(|x| x.as_str())
                    .and_then(|s| s.parse().ok())
            })
            .ok_or_else(|| ExchangeError::Invalid("K 线时间非法".into()))?;
        let num = |key: &str, name: &str| -> Result<f64, ExchangeError> {
            row.get(key)
                .and_then(|x| {
                    x.as_str()
                        .and_then(|s| s.parse().ok())
                        .or_else(|| x.as_f64())
                })
                .ok_or_else(|| ExchangeError::Invalid(format!("{name} 非法")))
        };
        bars.push(Bar::new(
            t,
            num("o", "open")?,
            num("h", "high")?,
            num("l", "low")?,
            num("c", "close")?,
            num("v", "volume")?,
        ));
    }
    bars.sort_by_key(|b| b.time);
    Ok(bars)
}

/// OKX 永续公共行情（`www.okx.com`）。
#[derive(Debug, Clone)]
pub struct OkxFuturesMarket {
    http: Client,
    base: String,
}

impl OkxFuturesMarket {
    pub fn new() -> Self {
        let base =
            std::env::var("OKX_API_BASE").unwrap_or_else(|_| "https://www.okx.com".to_string());
        Self::with_base(base)
    }

    pub fn with_base(base: impl Into<String>) -> Self {
        Self {
            http: build_client(),
            base: base.into().trim_end_matches('/').to_string(),
        }
    }
}

impl Default for OkxFuturesMarket {
    fn default() -> Self {
        Self::new()
    }
}

fn okx_bar(interval: &str) -> Result<&'static str, ExchangeError> {
    Ok(match interval {
        "1m" => "1m",
        "5m" => "5m",
        "15m" => "15m",
        "30m" => "30m",
        "1h" => "1H",
        "4h" => "4H",
        "1d" => "1D",
        other => {
            return Err(ExchangeError::Invalid(format!(
                "OKX 合约不支持周期 {other}"
            )))
        }
    })
}

/// `BTC/USDT` -> `BTC-USDT-SWAP`（永续合约 instId）。
pub fn okx_swap_inst(symbol: &Symbol) -> String {
    format!("{}-{}-SWAP", symbol.base, symbol.quote)
}

impl MarketData for OkxFuturesMarket {
    async fn klines(
        &self,
        symbol: &Symbol,
        interval: &str,
        limit: u32,
    ) -> Result<Vec<Bar>, ExchangeError> {
        if limit == 0 || limit > 300 {
            return Err(ExchangeError::Invalid(
                "OKX candles limit 需在 1..=300".into(),
            ));
        }
        let bar = okx_bar(interval)?;
        let path = format!(
            "/api/v5/market/candles?instId={}&bar={}&limit={}",
            okx_swap_inst(symbol),
            bar,
            limit
        );
        let v = get_json(&self.http, &self.base, &path).await?;
        if v.get("code").and_then(|c| c.as_str()) != Some("0") {
            return Err(ExchangeError::Api {
                code: v
                    .get("code")
                    .and_then(|c| c.as_str())
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(-1),
                msg: v
                    .get("msg")
                    .and_then(|m| m.as_str())
                    .unwrap_or("OKX 业务错误")
                    .to_string(),
            });
        }
        let data = v
            .get("data")
            .and_then(|d| d.as_array())
            .ok_or_else(|| ExchangeError::Invalid("响应缺少 data".into()))?;
        parse_okx_klines(data)
    }

    async fn last_price(&self, symbol: &Symbol) -> Result<f64, ExchangeError> {
        let path = format!("/api/v5/market/ticker?instId={}", okx_swap_inst(symbol));
        let v = get_json(&self.http, &self.base, &path).await?;
        let price = v
            .pointer("/data/0/last")
            .and_then(|p| p.as_str())
            .ok_or_else(|| ExchangeError::Invalid("响应缺少 data[0].last".into()))?;
        price
            .parse::<f64>()
            .map_err(|_| ExchangeError::Invalid("last 不是合法数字".into()))
    }
}

/// 合约公共行情统一入口（无需密钥）。
#[derive(Debug, Clone)]
pub enum FuturesMarketSource {
    Binance(BinanceFuturesMarket),
    Gate(GateFuturesMarket),
    Okx(OkxFuturesMarket),
}

impl FuturesMarketSource {
    /// 按交易所 ID 构造默认合约行情源（读取各自 `*_API_BASE` 环境变量）。
    pub fn from_id(id: ExchangeId) -> Result<Self, ExchangeError> {
        match id {
            ExchangeId::Binance => Ok(Self::Binance(BinanceFuturesMarket::new())),
            ExchangeId::Gate => Ok(Self::Gate(GateFuturesMarket::new())),
            ExchangeId::Okx => Ok(Self::Okx(OkxFuturesMarket::new())),
            other => Err(ExchangeError::Unsupported(format!(
                "{} 的合约公共行情尚未适配",
                other.as_str()
            ))),
        }
    }

    /// 用自定义基础地址构造（用于代理/备用域名）。
    pub fn with_base(id: ExchangeId, base: impl Into<String>) -> Result<Self, ExchangeError> {
        let base = base.into();
        match id {
            ExchangeId::Binance => Ok(Self::Binance(BinanceFuturesMarket::with_base(base))),
            ExchangeId::Gate => Ok(Self::Gate(GateFuturesMarket::with_base(base))),
            ExchangeId::Okx => Ok(Self::Okx(OkxFuturesMarket::with_base(base))),
            other => Err(ExchangeError::Unsupported(format!(
                "{} 的合约公共行情尚未适配",
                other.as_str()
            ))),
        }
    }

    pub fn id(&self) -> ExchangeId {
        match self {
            Self::Binance(_) => ExchangeId::Binance,
            Self::Gate(_) => ExchangeId::Gate,
            Self::Okx(_) => ExchangeId::Okx,
        }
    }
}

impl MarketData for FuturesMarketSource {
    async fn klines(
        &self,
        symbol: &Symbol,
        interval: &str,
        limit: u32,
    ) -> Result<Vec<Bar>, ExchangeError> {
        match self {
            Self::Binance(c) => c.klines(symbol, interval, limit).await,
            Self::Gate(c) => c.klines(symbol, interval, limit).await,
            Self::Okx(c) => c.klines(symbol, interval, limit).await,
        }
    }

    async fn last_price(&self, symbol: &Symbol) -> Result<f64, ExchangeError> {
        match self {
            Self::Binance(c) => c.last_price(symbol).await,
            Self::Gate(c) => c.last_price(symbol).await,
            Self::Okx(c) => c.last_price(symbol).await,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gate_futures_object_fixture() {
        let json = r#"[
            {"t":1797939000,"o":"45450.0","h":"45539.1","l":"45451.3","c":"45454.2","v":2419035,"sum":"11007696.3"},
            {"t":1797938100,"o":"45553.4","h":"45587.4","l":"45467.4","c":"45511.4","v":4844973,"sum":"22051747.8"}
        ]"#;
        let rows: Vec<Value> = serde_json::from_str(json).unwrap();
        let bars = parse_gate_futures_klines(&rows).unwrap();
        assert_eq!(bars.len(), 2);
        assert_eq!(bars[0].time, 1797938100);
        assert_eq!(bars[0].open, 45553.4);
        assert_eq!(bars[0].close, 45511.4);
        assert_eq!(bars[1].high, 45539.1);
        assert_eq!(bars[1].volume, 2419035.0);
    }

    #[test]
    fn okx_swap_inst_id() {
        let sym = Symbol::parse("btc/usdt").unwrap();
        assert_eq!(okx_swap_inst(&sym), "BTC-USDT-SWAP");
        let sym2 = Symbol::parse("ETH/USDC").unwrap();
        assert_eq!(okx_swap_inst(&sym2), "ETH-USDC-SWAP");
    }

    #[test]
    fn okx_swap_fixture_reverses() {
        let json = r#"{"code":"0","data":[
            ["1700000900000","100.5","102.0","100.0","101.5","2000","200000","0","1"],
            ["1700000000000","100.0","101.0","99.0","100.5","1234","123456","0","1"]
        ]}"#;
        let v: Value = serde_json::from_str(json).unwrap();
        let data = v["data"].as_array().unwrap();
        let bars = parse_okx_klines(data).unwrap();
        assert_eq!(bars[0].time, 1700000000);
        assert_eq!(bars[1].close, 101.5);
    }

    #[test]
    fn from_id_supported_and_unsupported() {
        assert!(FuturesMarketSource::from_id(ExchangeId::Binance).is_ok());
        assert!(FuturesMarketSource::from_id(ExchangeId::Gate).is_ok());
        assert!(FuturesMarketSource::from_id(ExchangeId::Okx).is_ok());
        assert!(FuturesMarketSource::from_id(ExchangeId::Bybit).is_err());
        assert!(FuturesMarketSource::from_id(ExchangeId::Huobi).is_err());
    }

    #[test]
    fn interval_validation() {
        assert!(binance_interval("15m").is_ok());
        assert!(gate_interval("1h").is_ok());
        assert!(okx_bar("1h").is_ok());
        assert!(okx_bar("2h").is_err());
    }
}
