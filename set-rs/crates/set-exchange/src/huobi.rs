//! 火币 / HTX 公共行情客户端（K 线与最新价，无需密钥）。
//!
//! 公共：`GET /market/history/kline`、`GET /market/detail/merged`。
//! 旧现货私有签名客户端已移除；当前合约私有交易仅见 `futures.rs`、
//! `gate_futures.rs`、`okx_futures.rs`。

use reqwest::Client;
use serde_json::Value;
use set_core::model::Bar;

use crate::http::{build_client, get_json};
use crate::market::MarketData;
use crate::types::{ExchangeError, Symbol};

pub const DEFAULT_BASE: &str = "https://api.huobi.pro";

/// 火币交易对为小写无分隔：`btcusdt`。
pub fn huobi_symbol(symbol: &Symbol) -> String {
    format!("{}{}", symbol.base, symbol.quote).to_ascii_lowercase()
}

#[derive(Debug, Clone)]
pub struct HuobiSpot {
    http: Client,
    base: String,
}

impl HuobiSpot {
    pub fn new() -> Self {
        let base = std::env::var("HUOBI_API_BASE")
            .or_else(|_| std::env::var("HTX_API_BASE"))
            .unwrap_or_else(|_| DEFAULT_BASE.to_string());
        Self::with_base(base)
    }

    pub fn with_base(base: impl Into<String>) -> Self {
        Self {
            http: build_client(),
            base: base.into().trim_end_matches('/').to_string(),
        }
    }
}

impl Default for HuobiSpot {
    fn default() -> Self {
        Self::new()
    }
}

fn map_interval(interval: &str) -> Result<&'static str, ExchangeError> {
    Ok(match interval {
        "1m" => "1min",
        "5m" => "5min",
        "15m" => "15min",
        "30m" => "30min",
        "1h" => "60min",
        "4h" => "4hour",
        "1d" => "1day",
        other => return Err(ExchangeError::Invalid(format!("火币不支持周期 {other}"))),
    })
}

impl MarketData for HuobiSpot {
    async fn klines(
        &self,
        symbol: &Symbol,
        interval: &str,
        limit: u32,
    ) -> Result<Vec<Bar>, ExchangeError> {
        if limit == 0 || limit > 2000 {
            return Err(ExchangeError::Invalid("limit 需在 1..=2000".into()));
        }
        let period = map_interval(interval)?;
        let path = format!(
            "/market/history/kline?period={period}&size={limit}&symbol={}",
            huobi_symbol(symbol)
        );
        let v = get_json(&self.http, &self.base, &path).await?;
        let data = v
            .get("data")
            .and_then(|d| d.as_array())
            .ok_or_else(|| ExchangeError::Invalid("火币 K 线缺少 data".into()))?;
        parse_klines(data)
    }

    async fn last_price(&self, symbol: &Symbol) -> Result<f64, ExchangeError> {
        let path = format!("/market/detail/merged?symbol={}", huobi_symbol(symbol));
        let v = get_json(&self.http, &self.base, &path).await?;
        let price = v
            .pointer("/tick/close")
            .and_then(|p| p.as_f64())
            .ok_or_else(|| ExchangeError::Invalid("响应缺少 tick.close".into()))?;
        Ok(price)
    }
}

/// 火币 K 线每行：`[id(秒), open, close, high, low, vol, count]`，默认降序，这里反转。
pub fn parse_klines(rows: &[Value]) -> Result<Vec<Bar>, ExchangeError> {
    let mut bars = Vec::with_capacity(rows.len());
    for row in rows {
        let a = row
            .as_array()
            .ok_or_else(|| ExchangeError::Invalid("K 线行不是数组".into()))?;
        if a.len() < 6 {
            return Err(ExchangeError::Invalid("K 线字段不足 6 个".into()));
        }
        let t = a[0]
            .as_i64()
            .or_else(|| a[0].as_str().and_then(|s| s.parse().ok()))
            .ok_or_else(|| ExchangeError::Invalid("K 线时间非法".into()))?;
        let num = |idx: usize, name: &str| -> Result<f64, ExchangeError> {
            a[idx]
                .as_f64()
                .or_else(|| a[idx].as_str().and_then(|s| s.parse().ok()))
                .ok_or_else(|| ExchangeError::Invalid(format!("{name} 非法")))
        };
        bars.push(Bar::new(
            t,
            num(1, "open")?,
            num(3, "high")?,
            num(4, "low")?,
            num(2, "close")?,
            num(5, "volume")?,
        ));
    }
    bars.reverse();
    Ok(bars)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn huobi_symbol_lowercase() {
        let s = Symbol::new("BTC", "USDT");
        assert_eq!(huobi_symbol(&s), "btcusdt");
    }

    #[test]
    fn parse_huobi_klines_reverses() {
        let json = r#"{"status":"success","data":[
            [1700000900,"101.5","102.0","102.5","101.0","2000","10"],
            [1700000000,"100.5","100.0","101.0","99.0","1234","8"]
        ]}"#;
        let v: Value = serde_json::from_str(json).unwrap();
        let bars = parse_klines(v["data"].as_array().unwrap()).unwrap();
        assert_eq!(bars.len(), 2);
        assert_eq!(bars[0].time, 1700000000);
        assert_eq!(bars[0].open, 100.5);
        assert_eq!(bars[0].close, 100.0);
        assert_eq!(bars[1].close, 102.0);
        assert_eq!(bars[1].high, 102.5);
    }

    #[test]
    fn interval_mapping() {
        assert_eq!(map_interval("1h").unwrap(), "60min");
        assert_eq!(map_interval("4h").unwrap(), "4hour");
        assert_eq!(map_interval("1d").unwrap(), "1day");
        assert!(map_interval("2h").is_err());
    }
}
