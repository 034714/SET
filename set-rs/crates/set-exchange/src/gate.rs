//! Gate.io 公共行情客户端（K 线与最新价，无需密钥）。
//!
//! 公共：`GET /api/v4/candlesticks`、`GET /api/v4/tickers`。
//! 合约私有交易见 `gate_futures.rs`；旧现货私有交易客户端已移除。

use reqwest::Client;
use serde_json::Value;
use set_core::model::Bar;

use crate::http::{build_client, get_json};
use crate::market::MarketData;
use crate::types::{ExchangeError, Symbol};

pub const DEFAULT_BASE: &str = "https://api.gateio.ws/api/v4";

/// Gate 交易对使用下划线：`BTC_USDT`。
pub fn gate_symbol(symbol: &Symbol) -> String {
    format!("{}_{}", symbol.base, symbol.quote)
}

/// 将 Binance 风格扁平交易对（`BTCUSDT`）归一化为 Gate 下划线交易对（`BTC_USDT`）；
/// 已含下划线则原样返回。仅用于 USDT/USDC/USD 计价的永续合约。
pub fn gate_pair(flat: &str) -> String {
    let s = flat.trim();
    if s.contains('_') {
        return s.to_string();
    }
    for q in ["USDT", "USDC", "USD"] {
        if let Some(base) = s.strip_suffix(q) {
            if !base.is_empty() {
                return format!("{base}_{q}");
            }
        }
    }
    s.to_string()
}

#[derive(Debug, Clone)]
pub struct GateSpot {
    http: Client,
    base: String,
}

impl GateSpot {
    pub fn new() -> Self {
        let base = std::env::var("GATE_API_BASE").unwrap_or_else(|_| DEFAULT_BASE.to_string());
        Self::with_base(base)
    }

    pub fn with_base(base: impl Into<String>) -> Self {
        Self {
            http: build_client(),
            base: base.into().trim_end_matches('/').to_string(),
        }
    }
}

impl Default for GateSpot {
    fn default() -> Self {
        Self::new()
    }
}

fn map_interval(interval: &str) -> Result<&'static str, ExchangeError> {
    Ok(match interval {
        "1m" => "1m",
        "5m" => "5m",
        "15m" => "15m",
        "30m" => "30m",
        "1h" => "1h",
        "4h" => "4h",
        "1d" => "1d",
        other => return Err(ExchangeError::Invalid(format!("Gate 不支持周期 {other}"))),
    })
}

impl MarketData for GateSpot {
    async fn klines(
        &self,
        symbol: &Symbol,
        interval: &str,
        limit: u32,
    ) -> Result<Vec<Bar>, ExchangeError> {
        if limit == 0 || limit > 2000 {
            return Err(ExchangeError::Invalid("limit 需在 1..=2000".into()));
        }
        let itv = map_interval(interval)?;
        let path = format!(
            "/candlesticks?currency_pair={}&interval={}&limit={}",
            gate_symbol(symbol),
            itv,
            limit
        );
        let v = get_json(&self.http, &self.base, &path).await?;
        let arr = v
            .as_array()
            .ok_or_else(|| ExchangeError::Invalid("Gate K 线响应不是数组".into()))?;
        parse_klines(arr)
    }

    async fn last_price(&self, symbol: &Symbol) -> Result<f64, ExchangeError> {
        let path = format!("/tickers?currency_pair={}", gate_symbol(symbol));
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

/// Gate K 线每行：`[t(秒), volume, close, high, low, open]`。
/// 这里按时间升序排序，兼容不同返回顺序。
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
                .as_str()
                .and_then(|s| s.parse().ok())
                .or_else(|| a[idx].as_f64())
                .ok_or_else(|| ExchangeError::Invalid(format!("{name} 非法")))
        };
        // Gate 顺序：[t, volume, close, high, low, open]。
        bars.push(Bar::new(
            t,
            num(5, "open")?,
            num(3, "high")?,
            num(4, "low")?,
            num(2, "close")?,
            num(1, "volume")?,
        ));
    }
    bars.sort_by_key(|b| b.time);
    Ok(bars)
}

pub(crate) fn map_gate_error(status: u16, text: &str) -> ExchangeError {
    if status == 401 || status == 403 {
        return ExchangeError::Auth(format!("HTTP {status}: {text}"));
    }
    if status == 429 {
        return ExchangeError::RateLimited;
    }
    let label = serde_json::from_str::<Value>(text)
        .ok()
        .and_then(|v| v.get("label").and_then(|x| x.as_str().map(str::to_string)));
    let msg = serde_json::from_str::<Value>(text)
        .ok()
        .and_then(|v| {
            v.get("message")
                .and_then(|x| x.as_str().map(str::to_string))
        })
        .unwrap_or_else(|| text.chars().take(200).collect());
    ExchangeError::Api {
        code: status as i64,
        msg: label.map(|l| format!("{l}: {msg}")).unwrap_or(msg),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gate_symbol_uses_underscore() {
        let s = Symbol::new("btc", "usdt");
        assert_eq!(gate_symbol(&s), "BTC_USDT");
    }

    #[test]
    fn parse_gate_klines_field_order_and_sort() {
        let json = r#"[
            [1700000900,"2000","101.5","102.0","100.0","100.5"],
            [1700000000,"1234","100.5","101.0","99.0","100.0"]
        ]"#;
        let v: Value = serde_json::from_str(json).unwrap();
        let bars = parse_klines(v.as_array().unwrap()).unwrap();
        assert_eq!(bars.len(), 2);
        assert_eq!(bars[0].time, 1700000000);
        assert_eq!(bars[0].open, 100.0);
        assert_eq!(bars[0].close, 100.5);
        assert_eq!(bars[1].high, 102.0);
    }

    #[test]
    fn interval_mapping() {
        assert_eq!(map_interval("1h").unwrap(), "1h");
        assert_eq!(map_interval("4h").unwrap(), "4h");
        assert!(map_interval("2h").is_err());
    }
}
