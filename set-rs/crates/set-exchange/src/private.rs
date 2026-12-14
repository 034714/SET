//! 交易所私有接口：HMAC 签名、余额查询、现货限价下单与撤单。
//!
//! # 安全边界（重要）
//!
//! - 仅覆盖**现货**读取与限价下单/撤单；**不提供提币、杠杆、合约、转账**等高危能力。
//! - 真实下单/撤单需要 `PrivateConfig.allow_trading = true` 显式开启；默认只允许查询。
//! - 本模块是底层能力，**不被实时模拟会话自动调用**；实盘还需上层风控、二次确认、
//!   密钥本地加密存储、IP 白名单与限额/熔断。
//! - 密钥只从环境变量或本地加密配置读取，不写入日志、错误信息或 git。
//!
//! 目前实现币安现货（`/api/v3`）。Bybit/OKX 的私有签名（各自的时间戳/签名串格式）
//! 后续按相同 trait 补齐。

use std::time::{SystemTime, UNIX_EPOCH};

use reqwest::Client;
use serde_json::Value;

use crate::crypto::{hex_lower, hmac_sha256};
use crate::http::build_client;
use crate::types::ExchangeError;

/// 私有接口配置。
#[derive(Debug, Clone)]
pub struct PrivateConfig {
    pub api_key: String,
    pub secret: String,
    /// OKX 等交易所额外要求的 API Passphrase；其余交易所留空。
    pub passphrase: String,
    pub base_url: String,
    /// 时间戳有效窗口（毫秒），币安默认 5000。
    pub recv_window_ms: u64,
    /// 是否允许真实下单/撤单。默认 `false`：仅可查询余额/订单。
    pub allow_trading: bool,
}

impl PrivateConfig {
    /// 从环境变量读取币安密钥：`BINANCE_API_KEY` / `BINANCE_API_SECRET`，
    /// 可选 `BINANCE_API_BASE`（默认官方域名）。未配置返回 `None`。
    pub fn binance_from_env() -> Option<Self> {
        let api_key = std::env::var("BINANCE_API_KEY").ok()?;
        let secret = std::env::var("BINANCE_API_SECRET").ok()?;
        let base_url = std::env::var("BINANCE_API_BASE")
            .unwrap_or_else(|_| "https://api.binance.com".to_string());
        Some(Self {
            api_key,
            secret,
            passphrase: String::new(),
            base_url,
            recv_window_ms: 5000,
            allow_trading: false,
        })
    }

    /// 显式开启真实交易（调用方需自行确认已满足风控/确认/密钥安全要求）。
    pub fn with_trading(mut self) -> Self {
        self.allow_trading = true;
        self
    }
}

/// 账户余额（仅返回非零资产）。
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Balance {
    pub asset: String,
    pub free: f64,
    pub locked: f64,
}

/// 下单回执（归一化字段）。
#[derive(Debug, Clone, PartialEq)]
pub struct OrderReceipt {
    pub order_id: u64,
    pub symbol: String,
    pub side: String,
    pub price: Option<f64>,
    pub qty: f64,
    pub status: String,
}

/// 私有交易统一接口。
pub trait PrivateTrading {
    /// 查询现货账户余额。
    async fn account_balances(&self) -> Result<Vec<Balance>, ExchangeError>;
    /// 下限价单（`side` 为 `BUY`/`SELL`）。需开启交易开关。
    async fn place_limit_order(
        &self,
        symbol: &str,
        side: &str,
        qty: f64,
        price: f64,
    ) -> Result<OrderReceipt, ExchangeError>;
    /// 按订单号撤单。需开启交易开关。
    async fn cancel_order(&self, symbol: &str, order_id: u64) -> Result<(), ExchangeError>;
}

/// 币安现货私有客户端。
#[derive(Debug, Clone)]
pub struct BinancePrivate {
    cfg: PrivateConfig,
    http: Client,
}

impl BinancePrivate {
    pub fn new(cfg: PrivateConfig) -> Self {
        Self {
            cfg,
            http: build_client(),
        }
    }

    pub fn config(&self) -> &PrivateConfig {
        &self.cfg
    }

    fn now_ms() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0)
    }

    /// 对查询串做 HMAC-SHA256 签名（小写 hex）。
    fn sign(&self, query: &str) -> String {
        hex_lower(hmac_sha256(self.cfg.secret.as_bytes(), query.as_bytes()).as_slice())
    }

    /// 构造 `k=v&...` 查询串，值做百分号编码。
    fn build_query(params: &[(String, String)]) -> String {
        params
            .iter()
            .map(|(k, v)| format!("{}={}", url_encode(k), url_encode(v)))
            .collect::<Vec<_>>()
            .join("&")
    }

    async fn signed_request(
        &self,
        method: reqwest::Method,
        path: &str,
        mut params: Vec<(String, String)>,
    ) -> Result<Value, ExchangeError> {
        params.push(("timestamp".to_string(), Self::now_ms().to_string()));
        params.push((
            "recvWindow".to_string(),
            self.cfg.recv_window_ms.to_string(),
        ));

        let query = Self::build_query(&params);
        let signature = self.sign(&query);
        let url = format!(
            "{}{}?{}&signature={}",
            self.cfg.base_url.trim_end_matches('/'),
            path,
            query,
            signature
        );

        let resp = self
            .http
            .request(method, &url)
            .header("X-MBX-APIKEY", &self.cfg.api_key)
            .send()
            .await?;
        let status = resp.status();
        let text = resp.text().await?;

        if status.is_success() {
            Ok(serde_json::from_str(&text)?)
        } else {
            Err(map_api_error(status.as_u16(), &text))
        }
    }
}

impl PrivateTrading for BinancePrivate {
    async fn account_balances(&self) -> Result<Vec<Balance>, ExchangeError> {
        let value = self
            .signed_request(reqwest::Method::GET, "/api/v3/account", vec![])
            .await?;
        let mut out = Vec::new();
        if let Some(arr) = value.get("balances").and_then(|b| b.as_array()) {
            for item in arr {
                let free: f64 = item
                    .get("free")
                    .and_then(|v| v.as_str())
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(0.0);
                let locked: f64 = item
                    .get("locked")
                    .and_then(|v| v.as_str())
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(0.0);
                if free != 0.0 || locked != 0.0 {
                    out.push(Balance {
                        asset: item
                            .get("asset")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string(),
                        free,
                        locked,
                    });
                }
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
        let side = side.to_uppercase();
        if side != "BUY" && side != "SELL" {
            return Err(ExchangeError::Invalid("side 仅支持 BUY/SELL".into()));
        }

        let params = vec![
            ("symbol".to_string(), symbol.to_string()),
            ("side".to_string(), side),
            ("type".to_string(), "LIMIT".to_string()),
            ("timeInForce".to_string(), "GTC".to_string()),
            ("quantity".to_string(), format!("{qty}")),
            ("price".to_string(), format!("{price}")),
        ];
        let value = self
            .signed_request(reqwest::Method::POST, "/api/v3/order", params)
            .await?;

        Ok(OrderReceipt {
            order_id: value.get("orderId").and_then(|v| v.as_u64()).unwrap_or(0),
            symbol: value
                .get("symbol")
                .and_then(|v| v.as_str())
                .unwrap_or(symbol)
                .to_string(),
            side: value
                .get("side")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            price: value
                .get("price")
                .and_then(|v| v.as_str())
                .and_then(|s| s.parse().ok()),
            qty: value
                .get("origQty")
                .and_then(|v| v.as_str())
                .and_then(|s| s.parse().ok())
                .unwrap_or(qty),
            status: value
                .get("status")
                .and_then(|v| v.as_str())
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
        let params = vec![
            ("symbol".to_string(), symbol.to_string()),
            ("orderId".to_string(), order_id.to_string()),
        ];
        self.signed_request(reqwest::Method::DELETE, "/api/v3/order", params)
            .await?;
        Ok(())
    }
}

/// 最小百分号编码（保留 unreserved 字符）。
pub(crate) fn url_encode(s: &str) -> String {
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

/// 把交易所错误响应映射为统一错误；401/403 归为鉴权失败。
pub(crate) fn map_api_error(status: u16, text: &str) -> ExchangeError {
    if status == 401 || status == 403 {
        return ExchangeError::Auth(format!("HTTP {status}: {text}"));
    }
    if status == 429 || status == 418 {
        return ExchangeError::RateLimited;
    }
    let code = serde_json::from_str::<Value>(text)
        .ok()
        .and_then(|v| v.get("code").and_then(|c| c.as_i64()))
        .unwrap_or(status as i64);
    let msg = serde_json::from_str::<Value>(text)
        .ok()
        .and_then(|v| v.get("msg").and_then(|m| m.as_str().map(str::to_string)))
        .unwrap_or_else(|| text.chars().take(200).collect());
    ExchangeError::Api { code, msg }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_client(allow: bool) -> BinancePrivate {
        BinancePrivate::new(PrivateConfig {
            api_key: "k".into(),
            secret: "secret".into(),
            passphrase: String::new(),
            base_url: "https://example.invalid".into(),
            recv_window_ms: 5000,
            allow_trading: allow,
        })
    }

    #[test]
    fn query_encoding() {
        assert_eq!(url_encode("BTC/USDT"), "BTC%2FUSDT");
        assert_eq!(url_encode("BTCUSDT"), "BTCUSDT");
    }

    #[test]
    fn signature_is_hex_and_stable() {
        let c = test_client(false);
        let q = "symbol=BTCUSDT&timestamp=1700000000000&recvWindow=5000";
        let s1 = c.sign(q);
        let s2 = c.sign(q);
        assert_eq!(s1, s2);
        assert_eq!(s1.len(), 64);
        assert!(s1.chars().all(|ch| ch.is_ascii_hexdigit()));
        // 与 crypto 模块直接计算一致。
        assert_eq!(
            s1,
            hex_lower(hmac_sha256(b"secret", q.as_bytes()).as_slice())
        );
    }

    #[test]
    fn trading_disabled_by_default() {
        let c = test_client(false);
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let err = rt
            .block_on(c.place_limit_order("BTCUSDT", "BUY", 0.1, 50000.0))
            .unwrap_err();
        assert!(matches!(err, ExchangeError::Invalid(_)));
        let err = rt.block_on(c.cancel_order("BTCUSDT", 1)).unwrap_err();
        assert!(matches!(err, ExchangeError::Invalid(_)));
    }

    #[test]
    fn invalid_side_and_price_rejected() {
        let c = test_client(true);
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        assert!(rt
            .block_on(c.place_limit_order("BTCUSDT", "LONG", 0.1, 50000.0))
            .is_err());
        assert!(rt
            .block_on(c.place_limit_order("BTCUSDT", "BUY", 0.0, 50000.0))
            .is_err());
    }
}
