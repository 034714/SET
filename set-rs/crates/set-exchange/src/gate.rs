//! Gate.io 现货公共行情与私有交易（HMAC-SHA512）。
//!
//! 公共：`GET /api/v4/candlesticks`、`GET /api/v4/tickers`。
//! 私有：`GET /api/v4/wallet/accounts`、`POST /api/v4/orders`、
//! `DELETE /api/v4/orders/{id}`。签名串：
//! `METHOD\nrequest_path?query\nsha512_hex(body)\ntimestamp`，
//! 头部 `KEY/Timestamp/SIGN`。
//!
//! 安全边界与币安一致：默认只读，下单需显式 `allow_trading`；不提供提币/杠杆/合约。

use reqwest::Client;
use serde_json::{json, Value};
use set_core::model::Bar;

use crate::crypto::{hex_lower, hmac_sha512, sha512};
use crate::http::{build_client, get_json, ms_to_sec};
use crate::market::MarketData;
use crate::private::{Balance, OrderReceipt, PrivateConfig, PrivateTrading};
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

/// Gate 私有配置。
impl PrivateConfig {
    pub fn gate_from_env() -> Option<Self> {
        let api_key = std::env::var("GATE_API_KEY").ok()?;
        let secret = std::env::var("GATE_API_SECRET").ok()?;
        let base_url = std::env::var("GATE_API_BASE").unwrap_or_else(|_| DEFAULT_BASE.to_string());
        Some(Self {
            api_key,
            secret,
            passphrase: String::new(),
            base_url,
            recv_window_ms: 5000,
            allow_trading: false,
        })
    }
}

#[derive(Debug, Clone)]
pub struct GatePrivate {
    cfg: PrivateConfig,
    http: Client,
}

impl GatePrivate {
    pub fn new(cfg: PrivateConfig) -> Self {
        Self {
            cfg,
            http: build_client(),
        }
    }

    pub fn config(&self) -> &PrivateConfig {
        &self.cfg
    }

    fn now_secs() -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0)
    }

    /// Gate 签名：HMAC-SHA512(method\npath?query\nbody_sha512\ntimestamp)，小写 hex。
    fn sign(&self, method: &str, request_path: &str, body_hex: &str, ts: u64) -> String {
        let payload = format!("{method}\n{request_path}\n{body_hex}\n{ts}");
        hex_lower(hmac_sha512(self.cfg.secret.as_bytes(), payload.as_bytes()).as_slice())
    }

    /// 发起签名请求。`query` 为已编码的查询串（不含前导 `?`），`body` 为 JSON 字符串。
    async fn signed(
        &self,
        method: reqwest::Method,
        path: &str,
        query: &str,
        body: Option<String>,
    ) -> Result<Value, ExchangeError> {
        let request_path = if query.is_empty() {
            path.to_string()
        } else {
            format!("{path}?{query}")
        };
        let body_bytes = body.unwrap_or_default();
        let body_hex = hex_lower(sha512(body_bytes.as_bytes()).as_slice());
        let ts = Self::now_secs();
        let sign = self.sign(method.as_str(), &request_path, &body_hex, ts);

        let url = format!(
            "{}{}",
            self.cfg.base_url.trim_end_matches('/'),
            request_path
        );
        let mut req = self
            .http
            .request(method, &url)
            .header("KEY", &self.cfg.api_key)
            .header("Timestamp", ts.to_string())
            .header("SIGN", sign)
            .header("Content-Type", "application/json");
        if !body_bytes.is_empty() {
            req = req.body(body_bytes);
        }
        let resp = req.send().await?;
        let status = resp.status();
        let text = resp.text().await?;

        if status.is_success() {
            Ok(serde_json::from_str(&text)?)
        } else {
            Err(map_gate_error(status.as_u16(), &text))
        }
    }
}

impl PrivateTrading for GatePrivate {
    async fn account_balances(&self) -> Result<Vec<Balance>, ExchangeError> {
        let v = self
            .signed(reqwest::Method::GET, "/wallet/accounts", "", None)
            .await?;
        let arr = v
            .as_array()
            .ok_or_else(|| ExchangeError::Invalid("Gate 余额响应不是数组".into()))?;
        let mut out = Vec::new();
        for item in arr {
            let free: f64 = item
                .get("available")
                .and_then(|x| x.as_str())
                .and_then(|s| s.parse().ok())
                .unwrap_or(0.0);
            let locked: f64 = item
                .get("locked")
                .and_then(|x| x.as_str())
                .and_then(|s| s.parse().ok())
                .unwrap_or(0.0);
            if free != 0.0 || locked != 0.0 {
                out.push(Balance {
                    asset: item
                        .get("currency")
                        .and_then(|x| x.as_str())
                        .unwrap_or("")
                        .to_string(),
                    free,
                    locked,
                });
            }
        }
        Ok(out)
    }

    async fn place_limit_order(
        &self,
        symbol: &str,
        side: &str,
        qty: f64,
        price: f64,
    ) -> Result<OrderReceipt, ExchangeError> {
        if !self.cfg.allow_trading {
            return Err(ExchangeError::Invalid(
                "真实下单未启用：需显式 allow_trading 并通过风控/二次确认".into(),
            ));
        }
        if qty <= 0.0 || price <= 0.0 {
            return Err(ExchangeError::Invalid("数量与价格必须为正数".into()));
        }
        let side = side.to_ascii_lowercase();
        if side != "buy" && side != "sell" {
            return Err(ExchangeError::Invalid("side 仅支持 BUY/SELL".into()));
        }

        // symbol 归一化：兼容 BTC/USDT 与 BTC_USDT。
        let pair = symbol.replace('/', "_");
        let body = json!({
            "currency_pair": pair,
            "side": side,
            "type": "limit",
            "amount": format!("{qty}"),
            "price": format!("{price}"),
        })
        .to_string();

        let v = self
            .signed(reqwest::Method::POST, "/orders", "", Some(body))
            .await?;
        Ok(OrderReceipt {
            order_id: v
                .get("id")
                .and_then(|x| x.as_str())
                .and_then(|s| s.parse().ok())
                .unwrap_or(0),
            symbol: v
                .get("currency_pair")
                .and_then(|x| x.as_str())
                .unwrap_or(&pair)
                .to_string(),
            side: v
                .get("side")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_uppercase(),
            price: v
                .get("price")
                .and_then(|x| x.as_str())
                .and_then(|s| s.parse().ok()),
            qty: v
                .get("amount")
                .and_then(|x| x.as_str())
                .and_then(|s| s.parse().ok())
                .unwrap_or(qty),
            status: v
                .get("status")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string(),
        })
    }

    async fn cancel_order(&self, symbol: &str, order_id: u64) -> Result<(), ExchangeError> {
        if !self.cfg.allow_trading {
            return Err(ExchangeError::Invalid(
                "真实撤单未启用：需显式 allow_trading 并通过风控/二次确认".into(),
            ));
        }
        let pair = symbol.replace('/', "_");
        let query = format!("currency_pair={pair}");
        let path = format!("/orders/{order_id}");
        self.signed(reqwest::Method::DELETE, &path, &query, None)
            .await?;
        Ok(())
    }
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

    #[test]
    fn gate_signature_stable_hex() {
        let cfg = PrivateConfig {
            api_key: "k".into(),
            secret: "secret".into(),
            passphrase: String::new(),
            base_url: DEFAULT_BASE.into(),
            recv_window_ms: 5000,
            allow_trading: false,
        };
        let c = GatePrivate::new(cfg);
        let body_hex = hex_lower(sha512(b"").as_slice());
        let s1 = c.sign("GET", "/wallet/accounts", &body_hex, 1700000000);
        let s2 = c.sign("GET", "/wallet/accounts", &body_hex, 1700000000);
        assert_eq!(s1, s2);
        assert_eq!(s1.len(), 128);
        assert!(s1.chars().all(|ch| ch.is_ascii_hexdigit()));
    }

    #[test]
    fn trading_disabled_by_default() {
        let c = GatePrivate::new(PrivateConfig {
            api_key: "k".into(),
            secret: "s".into(),
            passphrase: String::new(),
            base_url: DEFAULT_BASE.into(),
            recv_window_ms: 5000,
            allow_trading: false,
        });
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        assert!(rt
            .block_on(c.place_limit_order("BTC/USDT", "BUY", 0.1, 50000.0))
            .is_err());
    }
}
