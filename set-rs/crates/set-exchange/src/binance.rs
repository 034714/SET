//! 币安现货公共行情客户端。
//!
//! 仅访问无需鉴权的公共端点（K 线、最新价）。私有下单/账户接口将在
//! `set-exchange` 的签名模块中实现，并默认关闭提币权限。
//!
//! 国内网络可能无法直连 `api.binance.com`，可通过环境变量
//! `BINANCE_API_BASE` 指向可用的反向代理/备用域名。

use std::time::Duration;

use reqwest::Client;
use serde::de::DeserializeOwned;
use serde_json::Value;
use set_core::model::Bar;

use crate::market::MarketData;
use crate::types::{ExchangeError, Symbol};

pub const DEFAULT_BASE: &str = "https://api.binance.com";

/// 币安现货客户端（公共行情）。
#[derive(Debug, Clone)]
pub struct BinanceSpot {
    http: Client,
    base: String,
}

impl BinanceSpot {
    /// 从 `BINANCE_API_BASE` 读取基础地址，缺省为官方域名。
    pub fn new() -> Self {
        let base = std::env::var("BINANCE_API_BASE").unwrap_or_else(|_| DEFAULT_BASE.to_string());
        Self::with_base(base)
    }

    pub fn with_base(base: impl Into<String>) -> Self {
        let http = Client::builder()
            .timeout(Duration::from_secs(15))
            .build()
            .unwrap_or_else(|_| Client::new());
        Self {
            http,
            base: base.into().trim_end_matches('/').to_string(),
        }
    }

    pub fn base(&self) -> &str {
        &self.base
    }

    async fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T, ExchangeError> {
        let url = format!("{}{}", self.base, path);
        let resp = self.http.get(&url).send().await?;
        let status = resp.status();
        let text = resp.text().await?;

        if !status.is_success() {
            if let Ok(v) = serde_json::from_str::<Value>(&text) {
                let code = v
                    .get("code")
                    .and_then(|c| c.as_i64())
                    .unwrap_or(status.as_u16() as i64);
                let msg = v
                    .get("msg")
                    .and_then(|m| m.as_str())
                    .unwrap_or(text.as_str())
                    .to_string();
                if status.as_u16() == 429 || status.as_u16() == 418 {
                    return Err(ExchangeError::RateLimited);
                }
                return Err(ExchangeError::Api { code, msg });
            }
            return Err(ExchangeError::Api {
                code: status.as_u16() as i64,
                msg: text,
            });
        }

        Ok(serde_json::from_str(&text)?)
    }
}

impl Default for BinanceSpot {
    fn default() -> Self {
        Self::new()
    }
}

impl MarketData for BinanceSpot {
    async fn klines(
        &self,
        symbol: &Symbol,
        interval: &str,
        limit: u32,
    ) -> Result<Vec<Bar>, ExchangeError> {
        validate_interval(interval)?;
        if limit == 0 || limit > 1500 {
            return Err(ExchangeError::Invalid("limit 需在 1..=1500".into()));
        }
        let path = format!(
            "/api/v3/klines?symbol={}&interval={}&limit={}",
            symbol.compact(),
            interval,
            limit
        );
        let raw: Vec<Vec<Value>> = self.get(&path).await?;
        parse_klines(&raw)
    }

    async fn last_price(&self, symbol: &Symbol) -> Result<f64, ExchangeError> {
        let path = format!("/api/v3/ticker/price?symbol={}", symbol.compact());
        let v: Value = self.get(&path).await?;
        let price = v
            .get("price")
            .and_then(|p| p.as_str())
            .ok_or_else(|| ExchangeError::Invalid("响应缺少 price 字段".into()))?;
        price
            .parse::<f64>()
            .map_err(|_| ExchangeError::Invalid("price 不是合法数字".into()))
    }
}

/// 币安允许的 K 线周期（与 set-core 支持的周期取交集并补充常用项）。
fn validate_interval(interval: &str) -> Result<(), ExchangeError> {
    const ALLOWED: &[&str] = &[
        "1m", "3m", "5m", "15m", "30m", "1h", "2h", "4h", "6h", "8h", "12h", "1d", "3d", "1w", "1M",
    ];
    if ALLOWED.contains(&interval) {
        Ok(())
    } else {
        Err(ExchangeError::Invalid(format!(
            "不支持的 K 线周期: {interval}"
        )))
    }
}

/// 解析币安 K 线数组。
///
/// 每行字段：
/// `[open_time, open, high, low, close, volume, close_time, quote_volume,
///  trades, taker_buy_base, taker_buy_quote, ignore]`
/// 价格/成交量在币安响应中是字符串，需逐字段解析。`open_time` 为毫秒，转秒。
pub fn parse_klines(raw: &[Vec<Value>]) -> Result<Vec<Bar>, ExchangeError> {
    let mut out = Vec::with_capacity(raw.len());
    for row in raw {
        if row.len() < 6 {
            return Err(ExchangeError::Invalid("K 线字段不足 6 个".into()));
        }
        let open_ms = row[0]
            .as_i64()
            .ok_or_else(|| ExchangeError::Invalid("open_time 不是整数".into()))?;
        let field = |idx: usize, name: &str| -> Result<f64, ExchangeError> {
            row[idx]
                .as_str()
                .ok_or_else(|| ExchangeError::Invalid(format!("{name} 不是字符串")))?
                .parse::<f64>()
                .map_err(|_| ExchangeError::Invalid(format!("{name} 不是合法数字")))
        };
        let open = field(1, "open")?;
        let high = field(2, "high")?;
        let low = field(3, "low")?;
        let close = field(4, "close")?;
        let volume = field(5, "volume")?;
        out.push(Bar::new(open_ms / 1000, open, high, low, close, volume));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_binance_klines_fixture() {
        let json = r#"[
            [1700000000000,"100.0","101.0","99.0","100.5","1234.5",1700000899999,"123456.0",10,"100.0","10000.0","0"],
            [1700000900000,"100.5","102.0","100.0","101.5","2000.0",1700001799999,"200000.0",12,"200.0","20000.0","0"]
        ]"#;
        let raw: Vec<Vec<Value>> = serde_json::from_str(json).unwrap();
        let bars = parse_klines(&raw).unwrap();
        assert_eq!(bars.len(), 2);
        assert_eq!(bars[0].time, 1700000000);
        assert_eq!(bars[0].open, 100.0);
        assert_eq!(bars[0].high, 101.0);
        assert_eq!(bars[0].low, 99.0);
        assert_eq!(bars[0].close, 100.5);
        assert_eq!(bars[0].volume, 1234.5);
        assert_eq!(bars[1].time, 1700000900);
    }

    #[test]
    fn parse_rejects_short_row() {
        let raw: Vec<Vec<Value>> = serde_json::from_str(r#"[[1,"1","2"]]"#).unwrap();
        assert!(matches!(parse_klines(&raw), Err(ExchangeError::Invalid(_))));
    }

    #[test]
    fn interval_validation() {
        assert!(validate_interval("15m").is_ok());
        assert!(validate_interval("1h").is_ok());
        assert!(validate_interval("30m").is_ok());
        assert!(validate_interval("99x").is_err());
    }
}
