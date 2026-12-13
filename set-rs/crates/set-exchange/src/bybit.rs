//! Bybit 现货公共行情（无需密钥）。
//!
//! 文档：`GET /v5/market/kline`、`GET /v5/market/tickers`。
//! 注意 Bybit 即使业务报错也常返回 HTTP 200，必须检查 `retCode == 0`。
//! 国内网络可通过 `BYBIT_API_BASE` 指向备用域名/代理。

use reqwest::Client;
use serde_json::Value;
use set_core::model::Bar;

use crate::http::{build_client, get_json, ms_to_sec};
use crate::market::MarketData;
use crate::types::{ExchangeError, Symbol};

pub const DEFAULT_BASE: &str = "https://api.bybit.com";

#[derive(Debug, Clone)]
pub struct BybitSpot {
    http: Client,
    base: String,
}

impl BybitSpot {
    pub fn new() -> Self {
        let base =
            std::env::var("BYBIT_API_BASE").unwrap_or_else(|_| DEFAULT_BASE.to_string());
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

impl Default for BybitSpot {
    fn default() -> Self {
        Self::new()
    }
}

/// 统一周期 -> Bybit interval。
fn map_interval(interval: &str) -> Result<&'static str, ExchangeError> {
    Ok(match interval {
        "1m" => "1",
        "5m" => "5",
        "15m" => "15",
        "30m" => "30",
        "1h" => "60",
        "4h" => "240",
        "1d" => "D",
        other => return Err(ExchangeError::Invalid(format!("Bybit 不支持周期 {other}"))),
    })
}

impl MarketData for BybitSpot {
    async fn klines(
        &self,
        symbol: &Symbol,
        interval: &str,
        limit: u32,
    ) -> Result<Vec<Bar>, ExchangeError> {
        if limit == 0 || limit > 1000 {
            return Err(ExchangeError::Invalid("limit 需在 1..=1000".into()));
        }
        let itv = map_interval(interval)?;
        let path = format!(
            "/v5/market/kline?category=spot&symbol={}&interval={}&limit={}",
            symbol.compact(),
            itv,
            limit
        );
        let v = get_json(&self.http, &self.base, &path).await?;
        if v.get("retCode").and_then(|c| c.as_i64()) != Some(0) {
            return Err(ExchangeError::Api {
                code: v.get("retCode").and_then(|c| c.as_i64()).unwrap_or(-1),
                msg: v
                    .get("retMsg")
                    .and_then(|m| m.as_str())
                    .unwrap_or("Bybit 业务错误")
                    .to_string(),
            });
        }
        let list = v
            .pointer("/result/list")
            .and_then(|l| l.as_array())
            .ok_or_else(|| ExchangeError::Invalid("响应缺少 result.list".into()))?;
        parse_klines(list)
    }

    async fn last_price(&self, symbol: &Symbol) -> Result<f64, ExchangeError> {
        let path = format!(
            "/v5/market/tickers?category=spot&symbol={}",
            symbol.compact()
        );
        let v = get_json(&self.http, &self.base, &path).await?;
        let price = v
            .pointer("/result/list/0/lastPrice")
            .and_then(|p| p.as_str())
            .ok_or_else(|| ExchangeError::Invalid("响应缺少 lastPrice".into()))?;
        price
            .parse::<f64>()
            .map_err(|_| ExchangeError::Invalid("lastPrice 不是合法数字".into()))
    }
}

/// 解析 Bybit K 线。每行：`[startTime(ms), open, high, low, close, volume, turnover]`，
/// 且按 startTime **降序**返回，这里反转为升序。
pub fn parse_klines(list: &[Value]) -> Result<Vec<Bar>, ExchangeError> {
    let mut bars = Vec::with_capacity(list.len());
    for row in list {
        let arr = row
            .as_array()
            .ok_or_else(|| ExchangeError::Invalid("K 线行不是数组".into()))?;
        if arr.len() < 6 {
            return Err(ExchangeError::Invalid("K 线字段不足 6 个".into()));
        }
        let open_ms = arr[0]
            .as_str()
            .and_then(|s| s.parse::<i64>().ok())
            .or_else(|| arr[0].as_i64())
            .ok_or_else(|| ExchangeError::Invalid("startTime 非法".into()))?;
        let num = |idx: usize, name: &str| -> Result<f64, ExchangeError> {
            arr[idx]
                .as_str()
                .and_then(|s| s.parse().ok())
                .or_else(|| arr[idx].as_f64())
                .ok_or_else(|| ExchangeError::Invalid(format!("{name} 非法")))
        };
        bars.push(Bar::new(
            ms_to_sec(open_ms),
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
    fn parse_bybit_fixture_reverses_order() {
        let json = r#"{"retCode":0,"result":{"list":[
            ["1700000900000","100.5","102.0","100.0","101.5","2000.0","200000"],
            ["1700000000000","100.0","101.0","99.0","100.5","1234.5","123456"]
        ]}}"#;
        let v: Value = serde_json::from_str(json).unwrap();
        let list = v["result"]["list"].as_array().unwrap();
        let bars = parse_klines(list).unwrap();
        assert_eq!(bars.len(), 2);
        assert_eq!(bars[0].time, 1700000000);
        assert_eq!(bars[0].close, 100.5);
        assert_eq!(bars[1].time, 1700000900);
    }

    #[test]
    fn interval_mapping() {
        assert_eq!(map_interval("1h").unwrap(), "60");
        assert_eq!(map_interval("4h").unwrap(), "240");
        assert_eq!(map_interval("1d").unwrap(), "D");
        assert!(map_interval("2h").is_err());
    }
}
