//! 火币 / HTX 现货公共行情与私有交易（HMAC-SHA256 + Base64，签名 v2）。
//!
//! 公共：`GET /market/history/kline`、`GET /market/detail/merged`。
//! 私有：`GET /v1/account/accounts`、`GET /v1/account/balance`、
//! `POST /v1/order/orders/place`、`POST /v1/order/orders/{id}/submitcancel`。
//!
//! 签名串：`METHOD\nHOST\nPATH\ncanonical_query`，HMAC-SHA256 后 Base64；
//! `Access-Key/Signature-Version/Signature-Method/Timestamp/Signature` 走请求头。
//!
//! 安全边界与币安/Gate 一致：默认只读，下单需显式 `allow_trading`；
//! 不提供提币、杠杆、合约。

use reqwest::Client;
use serde_json::{json, Value};
use set_core::model::Bar;

use crate::crypto::{base64_encode, hmac_sha256};
use crate::http::{build_client, get_json};
use crate::market::MarketData;
use crate::private::{Balance, OrderReceipt, PrivateConfig, PrivateTrading};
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

impl PrivateConfig {
    /// 从 `HUOBI_API_KEY/SECRET`（或 `HTX_API_KEY/SECRET`）读取。
    pub fn huobi_from_env() -> Option<Self> {
        let api_key = std::env::var("HUOBI_API_KEY")
            .or_else(|_| std::env::var("HTX_API_KEY"))
            .ok()?;
        let secret = std::env::var("HUOBI_API_SECRET")
            .or_else(|_| std::env::var("HTX_API_SECRET"))
            .ok()?;
        let base_url = std::env::var("HUOBI_API_BASE")
            .or_else(|_| std::env::var("HTX_API_BASE"))
            .unwrap_or_else(|_| DEFAULT_BASE.to_string());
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
pub struct HuobiPrivate {
    cfg: PrivateConfig,
    http: Client,
}

impl HuobiPrivate {
    pub fn new(cfg: PrivateConfig) -> Self {
        Self {
            cfg,
            http: build_client(),
        }
    }

    pub fn config(&self) -> &PrivateConfig {
        &self.cfg
    }

    /// 从 base_url 提取 host（去掉 scheme 与路径）。
    fn host(&self) -> &str {
        let s = self
            .cfg
            .base_url
            .trim_start_matches("https://")
            .trim_start_matches("http://");
        s.split('/').next().unwrap_or(s)
    }

    /// UTC ISO8601：`YYYY-MM-DDTHH:MM:SS`（火币 v2 要求，不带 Z）。
    fn timestamp_utc() -> String {
        let secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        format_utc(secs)
    }

    /// 规范查询串：按 key 字典序，key/value 均做 RFC3986 百分号编码。
    fn canonical_query(params: &[(String, String)]) -> String {
        let mut pairs: Vec<(&String, &String)> = params.iter().map(|(k, v)| (k, v)).collect();
        pairs.sort_by(|a, b| a.0.cmp(b.0));
        pairs
            .iter()
            .map(|(k, v)| format!("{}={}", percent_encode(k), percent_encode(v)))
            .collect::<Vec<_>>()
            .join("&")
    }

    fn sign(&self, method: &str, path: &str, canonical: &str) -> String {
        let payload = format!("{method}\n{}\n{path}\n{canonical}", self.host());
        base64_encode(hmac_sha256(self.cfg.secret.as_bytes(), payload.as_bytes()).as_slice())
    }

    /// 发起签名请求。`business` 为业务查询参数（如 account-id），`body` 为 JSON。
    async fn signed(
        &self,
        method: reqwest::Method,
        path: &str,
        business: &[(String, String)],
        body: Option<String>,
    ) -> Result<Value, ExchangeError> {
        let ts = Self::timestamp_utc();
        let mut params = vec![
            ("AccessKey".to_string(), self.cfg.api_key.clone()),
            ("SignatureVersion".to_string(), "2".to_string()),
            ("SignatureMethod".to_string(), "HmacSHA256".to_string()),
            ("Timestamp".to_string(), ts),
        ];
        params.extend(business.iter().cloned());

        let canonical = Self::canonical_query(&params);
        let signature = self.sign(method.as_str(), path, &canonical);
        let url = format!(
            "{}{}?{}",
            self.cfg.base_url.trim_end_matches('/'),
            path,
            canonical
        );

        let mut req = self
            .http
            .request(method, &url)
            .header("Access-Key", &self.cfg.api_key)
            .header("Signature-Version", "2")
            .header("Signature-Method", "HmacSHA256")
            .header(
                "Timestamp",
                params
                    .iter()
                    .find(|(k, _)| k == "Timestamp")
                    .map(|(_, v)| v.as_str())
                    .unwrap_or(""),
            )
            .header("Signature", signature)
            .header("Content-Type", "application/json");
        if let Some(b) = body {
            req = req.body(b);
        }
        let resp = req.send().await?;
        let status = resp.status();
        let text = resp.text().await?;

        if status.is_success() {
            let v: Value = serde_json::from_str(&text)?;
            if v.get("status").and_then(|s| s.as_str()) == Some("error") {
                return Err(ExchangeError::Api {
                    code: v
                        .get("err-code")
                        .and_then(|c| c.as_str())
                        .and_then(|s| s.parse::<i64>().ok())
                        .unwrap_or(status.as_u16() as i64),
                    msg: v
                        .get("err-msg")
                        .and_then(|m| m.as_str())
                        .unwrap_or("火币业务错误")
                        .to_string(),
                });
            }
            Ok(v)
        } else {
            Err(map_huobi_error(status.as_u16(), &text))
        }
    }

    /// 取第一个现货账户 ID。
    async fn spot_account_id(&self) -> Result<String, ExchangeError> {
        let v = self
            .signed(reqwest::Method::GET, "/v1/account/accounts", &[], None)
            .await?;
        v.get("data")
            .and_then(|d| d.as_array())
            .and_then(|arr| {
                arr.iter()
                    .find(|a| {
                        a.get("type").and_then(|t| t.as_str()) == Some("spot")
                            || a.get("type").is_none()
                    })
                    .and_then(|a| a.get("id"))
                    .and_then(|id| {
                        id.as_i64()
                            .or_else(|| id.as_str().and_then(|s| s.parse().ok()))
                    })
                    .map(|n| n.to_string())
            })
            .ok_or_else(|| ExchangeError::Invalid("未找到现货账户 ID".into()))
    }
}

impl PrivateTrading for HuobiPrivate {
    async fn account_balances(&self) -> Result<Vec<Balance>, ExchangeError> {
        let account_id = self.spot_account_id().await?;
        let v = self
            .signed(
                reqwest::Method::GET,
                "/v1/account/balance",
                &[("account-id".to_string(), account_id)],
                None,
            )
            .await?;
        let data = v
            .get("data")
            .and_then(|d| d.as_array())
            .ok_or_else(|| ExchangeError::Invalid("火币余额缺少 data".into()))?;

        // 同一币种可能有 trade（可用）与 frozen（冻结）两条。
        let mut map: std::collections::BTreeMap<String, (f64, f64)> =
            std::collections::BTreeMap::new();
        for item in data {
            let currency = item
                .get("currency")
                .and_then(|c| c.as_str())
                .unwrap_or("")
                .to_uppercase();
            let balance: f64 = item
                .get("balance")
                .and_then(|b| b.as_str())
                .and_then(|s| s.parse().ok())
                .unwrap_or(0.0);
            let kind = item.get("type").and_then(|t| t.as_str()).unwrap_or("");
            let entry = map.entry(currency).or_insert((0.0, 0.0));
            if kind == "frozen" {
                entry.1 += balance;
            } else {
                entry.0 += balance;
            }
        }
        Ok(map
            .into_iter()
            .filter(|(_, (free, locked))| *free != 0.0 || *locked != 0.0)
            .map(|(asset, (free, locked))| Balance {
                asset,
                free,
                locked,
            })
            .collect())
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
        let side = side.to_uppercase();
        let order_type = match side.as_str() {
            "BUY" => "buy-limit",
            "SELL" => "sell-limit",
            _ => return Err(ExchangeError::Invalid("side 仅支持 BUY/SELL".into())),
        };
        let account_id = self.spot_account_id().await?;
        let pair = symbol.replace('/', "").to_ascii_lowercase();
        let body = json!({
            "account-id": account_id,
            "symbol": pair,
            "type": order_type,
            "amount": format!("{qty}"),
            "price": format!("{price}"),
        })
        .to_string();

        let v = self
            .signed(
                reqwest::Method::POST,
                "/v1/order/orders/place",
                &[],
                Some(body),
            )
            .await?;
        let order_id = v
            .get("data")
            .and_then(|d| d.as_str())
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        Ok(OrderReceipt {
            order_id,
            symbol: pair,
            side,
            price: Some(price),
            qty,
            status: "submitted".to_string(),
        })
    }

    async fn cancel_order(&self, symbol: &str, order_id: u64) -> Result<(), ExchangeError> {
        if !self.cfg.allow_trading {
            return Err(ExchangeError::Invalid(
                "真实撤单未启用：需显式 allow_trading 并通过风控/二次确认".into(),
            ));
        }
        let path = format!("/v1/order/orders/{order_id}/submitcancel");
        self.signed(reqwest::Method::POST, &path, &[], None).await?;
        Ok(())
    }
}

fn map_huobi_error(status: u16, text: &str) -> ExchangeError {
    if status == 401 || status == 403 {
        return ExchangeError::Auth(format!("HTTP {status}: {text}"));
    }
    if status == 429 {
        return ExchangeError::RateLimited;
    }
    let code = serde_json::from_str::<Value>(text)
        .ok()
        .and_then(|v| {
            v.get("err-code")
                .and_then(|c| c.as_str().and_then(|s| s.parse::<i64>().ok()))
        })
        .unwrap_or(status as i64);
    let msg = serde_json::from_str::<Value>(text)
        .ok()
        .and_then(|v| {
            v.get("err-msg")
                .and_then(|m| m.as_str().map(str::to_string))
        })
        .unwrap_or_else(|| text.chars().take(200).collect());
    ExchangeError::Api { code, msg }
}

/// RFC3986 百分号编码（保留 unreserved）。
fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{:02X}", b));
        }
    }
    out
}

/// 秒级时间戳转 UTC `YYYY-MM-DDTHH:MM:SS`（Howard Hinnant 公历算法）。
fn format_utc(secs: u64) -> String {
    let days = (secs / 86400) as i64;
    let rem = secs % 86400;
    let hour = rem / 3600;
    let minute = (rem % 3600) / 60;
    let second = rem % 60;

    // 1970-01-01 起的天数 -> 年/月/日。
    let z = days + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = (z - era * 146097) as i64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };

    format!("{y:04}-{m:02}-{d:02}T{hour:02}:{minute:02}:{second:02}")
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
        // 火币顺序：[id, open, close, high, low, vol, count]，默认降序。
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

    #[test]
    fn utc_format_known() {
        assert_eq!(format_utc(0), "1970-01-01T00:00:00");
        // 2023-11-14T22:13:20Z
        assert_eq!(format_utc(1700000000), "2023-11-14T22:13:20");
    }

    #[test]
    fn canonical_query_sorted_and_encoded() {
        let params = vec![
            ("Timestamp".to_string(), "2024-01-01T00:00:00".to_string()),
            ("AccessKey".to_string(), "k/1".to_string()),
        ];
        let q = HuobiPrivate::canonical_query(&params);
        assert_eq!(q, "AccessKey=k%2F1&Timestamp=2024-01-01T00%3A00%3A00");
    }

    #[test]
    fn signature_is_base64_and_stable() {
        let cfg = PrivateConfig {
            api_key: "k".into(),
            secret: "secret".into(),
            passphrase: String::new(),
            base_url: DEFAULT_BASE.into(),
            recv_window_ms: 5000,
            allow_trading: false,
        };
        let c = HuobiPrivate::new(cfg);
        let s1 = c.sign("GET", "/v1/account/accounts", "AccessKey=k&Timestamp=t");
        let s2 = c.sign("GET", "/v1/account/accounts", "AccessKey=k&Timestamp=t");
        assert_eq!(s1, s2);
        // Base64 字符集，HMAC-SHA256 输出 32 字节 -> 44 字符（含一个 =）。
        assert_eq!(s1.len(), 44);
        assert!(s1.ends_with('='));
    }

    #[test]
    fn trading_disabled_by_default() {
        let c = HuobiPrivate::new(PrivateConfig {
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
