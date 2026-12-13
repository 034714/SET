//! OKX 现货公共行情（无需密钥）。
//!
//! 文档：`GET /api/v5/market/candles`、`GET /api/v5/market/ticker`。
//! 交易对格式为 `BTC-USDT`（带连字符）；K 线按时间降序返回。
//! 国内网络可通过 `OKX_API_BASE` 指向备用域名/代理。

use reqwest::Client;
use serde_json::Value;
use set_core::model::Bar;

use crate::http::{build_client, get_json, ms_to_sec};
use crate::market::MarketData;
use crate::types::{ExchangeError, Symbol};

pub const DEFAULT_BASE: &str = "https://www.okx.com";

#[derive(Debug, Clone)]
pub struct OkxSpot {
    http: Client,
    base: String,
}

impl OkxSpot {
    pub fn new() -> Self {
        let base = std::env::var("OKX_API_BASE").unwrap_or_else(|_| DEFAULT_BASE.to_string());
        Self::with_base(base)
    }

    pub fn with_base(base: impl Into<String>) -> Self {
        Self {
            http: build_client(),
            base: base.into().trim_end_matches('/').to_string(),
        }
    }

    pub fn base(&self) -> &str {
        &self.base
    }
}

impl Default for OkxSpot {
    fn default() -> Self {
        Self::new()
    }
}

/// 统一周期 -> OKX bar（注意 H/D 大写）。
fn map_bar(interval: &str) -> Result<&'static str, ExchangeError> {
    Ok(match interval {
        "1m" => "1m",
        "5m" => "5m",
        "15m" => "15m",
        "30m" => "30m",
        "1h" => "1H",
        "4h" => "4H",
        "1d" => "1D",
        other => return Err(ExchangeError::Invalid(format!("OKX 不支持周期 {other}"))),
    })
}

/// OKX 交易对：`BTC/USDT` -> `BTC-USDT`。
fn inst_id(symbol: &Symbol) -> String {
    format!("{}-{}", symbol.base, symbol.quote)
}

impl MarketData for OkxSpot {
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
        let bar = map_bar(interval)?;
        let path = format!(
            "/api/v5/market/candles?instId={}&bar={}&limit={}",
            inst_id(symbol),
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
        parse_klines(data)
    }

    async fn last_price(&self, symbol: &Symbol) -> Result<f64, ExchangeError> {
        let path = format!("/api/v5/market/ticker?instId={}", inst_id(symbol));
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

/// 解析 OKX K 线。每行：`[ts, o, h, l, c, vol, volCcy, volCcyQuote, confirm]`，
/// 降序返回，反转为升序。
pub fn parse_klines(data: &[Value]) -> Result<Vec<Bar>, ExchangeError> {
    let mut bars = Vec::with_capacity(data.len());
    for row in data {
        let arr = row
            .as_array()
            .ok_or_else(|| ExchangeError::Invalid("K 线行不是数组".into()))?;
        if arr.len() < 6 {
            return Err(ExchangeError::Invalid("K 线字段不足 6 个".into()));
        }
        let ts_ms = arr[0]
            .as_str()
            .and_then(|s| s.parse::<i64>().ok())
            .or_else(|| arr[0].as_i64())
            .ok_or_else(|| ExchangeError::Invalid("ts 非法".into()))?;
        let num = |idx: usize, name: &str| -> Result<f64, ExchangeError> {
            arr[idx]
                .as_str()
                .and_then(|s| s.parse().ok())
                .or_else(|| arr[idx].as_f64())
                .ok_or_else(|| ExchangeError::Invalid(format!("{name} 非法")))
        };
        bars.push(Bar::new(
            ms_to_sec(ts_ms),
            num(1, "open")?,
            num(2, "high")?,
            num(3, "low")?,
            num(4, "close")?,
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
    fn parse_okx_fixture_reverses_order() {
        let json = r#"{"code":"0","data":[
            ["1700000900000","100.5","102.0","100.0","101.5","2000","200000","0","1"],
            ["1700000000000","100.0","101.0","99.0","100.5","1234","123456","0","1"]
        ]}"#;
        let v: Value = serde_json::from_str(json).unwrap();
        let data = v["data"].as_array().unwrap();
        let bars = parse_klines(data).unwrap();
        assert_eq!(bars[0].time, 1700000000);
        assert_eq!(bars[0].volume, 1234.0);
        assert_eq!(bars[1].close, 101.5);
    }

    #[test]
    fn inst_id_and_bar() {
        let sym = Symbol::parse("btc/usdt").unwrap();
        assert_eq!(inst_id(&sym), "BTC-USDT");
        assert_eq!(map_bar("1h").unwrap(), "1H");
        assert_eq!(map_bar("1d").unwrap(), "1D");
        assert!(map_bar("2h").is_err());
    }
}
