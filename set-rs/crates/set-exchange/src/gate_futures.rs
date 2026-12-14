//! Gate.io USDT 永续合约只读接入（账户 / 持仓 / 当前挂单 / 历史委托 / 历史成交 / 撤单）。
//!
//! 基址复用现货 `PrivateConfig.base_url`（默认 `https://api.gateio.ws/api/v4`），路径前缀
//! `/futures/usdt`。签名口径与 Gate 现货一致：HMAC-SHA512
//! `METHOD\nrequest_path?query\nsha512_hex(body)\ntimestamp`，头部 `KEY/Timestamp/SIGN`。
//!
//! 安全边界：默认 `allow_trading = false`；本轮不实现合约下单，不提供杠杆/保证金/持仓模式
//! 修改接口。密钥不写入日志、响应或 git；测试使用 `https://example.invalid`，不联网。

use reqwest::Client;
use serde_json::Value;

use crate::crypto::{hex_lower, hmac_sha512, sha512};
use crate::http::build_client;
use crate::private::PrivateConfig;
use crate::types::ExchangeError;

use super::futures::{FuturesAccount, FuturesOrder, FuturesTrade, FuturesTrading, PositionRisk};

pub const DEFAULT_BASE: &str = "https://api.gateio.ws/api/v4";

#[derive(Debug, Clone)]
pub struct GateFutures {
    cfg: PrivateConfig,
    http: Client,
}

impl GateFutures {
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

    fn sign(&self, method: &str, request_path: &str, body_hex: &str, ts: u64) -> String {
        let payload = format!("{method}\n{request_path}\n{body_hex}\n{ts}");
        hex_lower(hmac_sha512(self.cfg.secret.as_bytes(), payload.as_bytes()).as_slice())
    }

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
            Err(crate::gate::map_gate_error(status.as_u16(), &text))
        }
    }
}

/// 宽松解析 Gate 返回的字符串数字 / 数字；缺失或非法返回 0.0。
fn f64_of(v: Option<&Value>) -> f64 {
    match v {
        Some(Value::Number(n)) => n.as_f64().unwrap_or(0.0),
        Some(Value::String(s)) => s.trim().parse::<f64>().unwrap_or(0.0),
        _ => 0.0,
    }
}

/// 宽松解析秒级时间戳 → 毫秒；缺失返回 0。
fn ms_of(v: Option<&Value>) -> u64 {
    match v {
        Some(Value::Number(n)) => n.as_u64().unwrap_or(0) * 1000,
        Some(Value::String(s)) => s.parse::<u64>().unwrap_or(0) * 1000,
        _ => 0,
    }
}

fn bool_of(v: Option<&Value>) -> bool {
    match v {
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => s.eq_ignore_ascii_case("true"),
        Some(Value::Number(n)) => n.as_i64().map(|x| x != 0).unwrap_or(false),
        _ => false,
    }
}

impl FuturesTrading for GateFutures {
    async fn futures_account(&self) -> Result<FuturesAccount, ExchangeError> {
        let value = self
            .signed(reqwest::Method::GET, "/futures/usdt/accounts", "", None)
            .await?;
        let arr = value
            .as_array()
            .ok_or_else(|| ExchangeError::Invalid("Gate 合约账户响应不是数组".into()))?;
        // Gate USDT 永续通常返回一条统一账户；这里跨条目汇总，兼容多合约条目。
        let mut total = 0.0;
        let mut available = 0.0;
        let mut unrealised = 0.0;
        let mut position_margin = 0.0;
        let mut order_margin = 0.0;
        for item in arr {
            total += f64_of(item.get("total"));
            available += f64_of(item.get("available"));
            unrealised += f64_of(item.get("unrealised_pnl"));
            position_margin += f64_of(item.get("position_margin"));
            order_margin += f64_of(item.get("order_margin"));
        }
        Ok(FuturesAccount {
            total_wallet_balance: total,
            total_unrealized_profit: unrealised,
            total_margin_balance: total + unrealised,
            available_balance: available,
            total_initial_margin: position_margin + order_margin,
            total_maint_margin: 0.0,
            total_position_initial_margin: position_margin,
            total_open_order_initial_margin: order_margin,
            max_withdraw_amount: available,
            total_cross_wallet_margin: None,
            can_deposit: true,
            can_withdraw: true,
        })
    }

    async fn positions(&self) -> Result<Vec<PositionRisk>, ExchangeError> {
        let value = self
            .signed(reqwest::Method::GET, "/futures/usdt/positions", "", None)
            .await?;
        let arr = value
            .as_array()
            .ok_or_else(|| ExchangeError::Invalid("Gate 持仓响应不是数组".into()))?;
        let mut out = Vec::with_capacity(arr.len());
        for item in arr {
            let size = f64_of(item.get("size"));
            let mark_price = f64_of(item.get("mark_price"));
            let leverage = f64_of(item.get("leverage"));
            let margin_mode = item
                .get("margin_mode")
                .and_then(|v| v.as_str())
                .unwrap_or("cross")
                .to_string();
            let position_side = if size > 0.0 {
                "LONG"
            } else if size < 0.0 {
                "SHORT"
            } else {
                "BOTH"
            };
            out.push(PositionRisk {
                symbol: item
                    .get("contract")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                position_amt: size,
                entry_price: f64_of(item.get("entry_price")),
                mark_price,
                un_realized_profit: f64_of(item.get("unrealised_pnl")),
                leverage,
                margin_type: margin_mode,
                position_side: position_side.to_string(),
                liquidation_price: f64_of(item.get("liquidation_price")),
                notional: size.abs() * mark_price,
                isolated_margin: f64_of(item.get("margin")),
                isolated_wallet: None,
                update_time: None,
            });
        }
        Ok(out)
    }

    async fn open_orders(&self) -> Result<Vec<FuturesOrder>, ExchangeError> {
        let value = self
            .signed(
                reqwest::Method::GET,
                "/futures/usdt/orders",
                "status=open",
                None,
            )
            .await?;
        let arr = value
            .as_array()
            .ok_or_else(|| ExchangeError::Invalid("Gate 挂单响应不是数组".into()))?;
        Ok(parse_orders(arr))
    }

    async fn order_history(
        &self,
        symbol: &str,
        limit: Option<u32>,
    ) -> Result<Vec<FuturesOrder>, ExchangeError> {
        let limit = super::futures::BinanceFutures::clamp_limit(limit);
        let query = format!("status=finished&contract={symbol}&limit={limit}");
        let value = self
            .signed(reqwest::Method::GET, "/futures/usdt/orders", &query, None)
            .await?;
        let arr = value
            .as_array()
            .ok_or_else(|| ExchangeError::Invalid("Gate 历史委托响应不是数组".into()))?;
        Ok(parse_orders(arr))
    }

    async fn trade_history(
        &self,
        symbol: &str,
        limit: Option<u32>,
    ) -> Result<Vec<FuturesTrade>, ExchangeError> {
        let limit = super::futures::BinanceFutures::clamp_limit(limit);
        let query = format!("contract={symbol}&limit={limit}");
        let value = self
            .signed(
                reqwest::Method::GET,
                "/futures/usdt/my_trades",
                &query,
                None,
            )
            .await?;
        let arr = value
            .as_array()
            .ok_or_else(|| ExchangeError::Invalid("Gate 成交响应不是数组".into()))?;
        let mut out = Vec::with_capacity(arr.len());
        for item in arr {
            let size = f64_of(item.get("size"));
            let side = if size >= 0.0 { "BUY" } else { "SELL" };
            out.push(FuturesTrade {
                id: item
                    .get("id")
                    .map(super::futures::de_id_to_string)
                    .unwrap_or_default(),
                order_id: item
                    .get("order_id")
                    .map(super::futures::de_id_to_string)
                    .unwrap_or_default(),
                symbol: item
                    .get("contract")
                    .and_then(|v| v.as_str())
                    .unwrap_or(symbol)
                    .to_string(),
                side: side.to_string(),
                price: f64_of(item.get("price")),
                qty: size.abs(),
                realized_pnl: f64_of(item.get("realised_pnl")),
                commission: f64_of(item.get("fee")),
                commission_asset: item
                    .get("fee_currency")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                time: ms_of(item.get("create_time")),
                position_side: String::new(),
            });
        }
        Ok(out)
    }

    async fn cancel_futures_order(
        &self,
        symbol: &str,
        order_id: &str,
    ) -> Result<(), ExchangeError> {
        if !self.cfg.allow_trading {
            return Err(ExchangeError::Invalid(
                "真实合约撤单未启用：需显式 allow_trading 并通过风控/二次确认".into(),
            ));
        }
        let query = format!("contract={symbol}");
        let path = format!("/futures/usdt/orders/{order_id}");
        self.signed(reqwest::Method::DELETE, &path, &query, None)
            .await?;
        Ok(())
    }
}

/// Gate 订单（当前挂单 / 历史委托共用）字段归一化。
///
/// `size` 带符号：正 = BUY，负 = SELL；`left` 为剩余数量，已成交 = |size| - |left|。
/// Gate 部分字段在不同订单类型下可能缺失，统一宽松解析为 0 / 默认值。
fn parse_orders(arr: &[Value]) -> Vec<FuturesOrder> {
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let size = f64_of(item.get("size"));
        let left = f64_of(item.get("left"));
        let side = if size >= 0.0 { "BUY" } else { "SELL" };
        let orig_qty = size.abs();
        let executed = (orig_qty - left.abs()).max(0.0);
        let position_side = if size > 0.0 {
            "LONG"
        } else if size < 0.0 {
            "SHORT"
        } else {
            "BOTH"
        };
        out.push(FuturesOrder {
            order_id: item
                .get("id")
                .map(super::futures::de_id_to_string)
                .unwrap_or_default(),
            symbol: item
                .get("contract")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            side: side.to_string(),
            position_side: position_side.to_string(),
            price: f64_of(item.get("price")),
            orig_qty,
            executed_qty: executed,
            status: item
                .get("status")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            order_type: item
                .get("type")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            reduce_only: bool_of(item.get("reduce_only")),
            time: ms_of(item.get("create_time")),
            client_order_id: String::new(),
            avg_price: f64_of(item.get("fill_price")),
            stop_price: 0.0,
            close_position: false,
            update_time: ms_of(item.get("finish_time")),
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_client(allow: bool) -> GateFutures {
        GateFutures::new(PrivateConfig {
            api_key: "k".into(),
            secret: "secret".into(),
            base_url: "https://example.invalid".into(),
            recv_window_ms: 5000,
            allow_trading: allow,
        })
    }

    #[test]
    fn account_deserializes_string_numbers() {
        let raw = r#"[{
            "total": "1234.56",
            "available": "500.00",
            "unrealised_pnl": "-12.34",
            "position_margin": "300.00",
            "order_margin": "121.72"
        }]"#;
        let v: Value = serde_json::from_str(raw).unwrap();
        let arr = v.as_array().unwrap();
        // 直接复用账户映射逻辑：通过反序列化字段校验宽松解析。
        let item = &arr[0];
        assert_eq!(f64_of(item.get("total")), 1234.56);
        assert_eq!(f64_of(item.get("available")), 500.0);
        assert_eq!(f64_of(item.get("unrealised_pnl")), -12.34);
        assert_eq!(f64_of(item.get("position_margin")), 300.0);
        assert_eq!(f64_of(item.get("order_margin")), 121.72);
    }

    #[test]
    fn orders_map_signed_size_to_side_and_qty() {
        let raw = r#"[{
            "id": "g-1001",
            "contract": "BTC_USDT",
            "size": "0.5",
            "left": "0.5",
            "price": "60000",
            "status": "open",
            "type": "limit",
            "reduce_only": false,
            "create_time": 1700000000
        }, {
            "id": "g-1002",
            "contract": "ETH_USDT",
            "size": "-1.5",
            "left": "-0.6",
            "price": "2980",
            "status": "finished",
            "type": "limit",
            "reduce_only": true,
            "fill_price": "2981.0",
            "finish_time": 1700000001
        }]"#;
        let v: Value = serde_json::from_str(raw).unwrap();
        let orders = parse_orders(v.as_array().unwrap());
        assert_eq!(orders.len(), 2);
        assert_eq!(orders[0].order_id, "g-1001");
        assert_eq!(orders[0].side, "BUY");
        assert_eq!(orders[0].orig_qty, 0.5);
        assert_eq!(orders[0].executed_qty, 0.0);
        assert!(!orders[0].reduce_only);
        assert_eq!(orders[1].side, "SELL");
        assert_eq!(orders[1].orig_qty, 1.5);
        assert_eq!(orders[1].executed_qty, 0.9);
        assert!(orders[1].reduce_only);
        assert_eq!(orders[1].avg_price, 2981.0);
        assert_eq!(orders[1].update_time, 1700000001000);
    }

    #[test]
    fn trades_map_fee_and_realised_pnl() {
        let raw = r#"[{
            "id": "t-1",
            "order_id": "g-1002",
            "contract": "ETH_USDT",
            "size": "-1.5",
            "price": 2980,
            "realised_pnl": "-3.20",
            "fee": 0.0021,
            "fee_currency": "USDT",
            "create_time": 1700000003
        }]"#;
        let v: Value = serde_json::from_str(raw).unwrap();
        let arr = v.as_array().unwrap();
        let item = &arr[0];
        assert_eq!(
            item.get("order_id")
                .map(super::super::futures::de_id_to_string),
            Some("g-1002".to_string())
        );
        assert_eq!(f64_of(item.get("realised_pnl")), -3.20);
        assert_eq!(f64_of(item.get("fee")), 0.0021);
        assert_eq!(ms_of(item.get("create_time")), 1700000003000);
    }

    #[test]
    fn signature_stable_hex() {
        let c = test_client(false);
        let body_hex = hex_lower(sha512(b"").as_slice());
        let s1 = c.sign("GET", "/futures/usdt/accounts", &body_hex, 1700000000);
        let s2 = c.sign("GET", "/futures/usdt/accounts", &body_hex, 1700000000);
        assert_eq!(s1, s2);
        assert_eq!(s1.len(), 128);
        assert!(s1.chars().all(|ch| ch.is_ascii_hexdigit()));
    }

    #[test]
    fn trading_disabled_blocks_cancel() {
        let c = test_client(false);
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let err = rt
            .block_on(c.cancel_futures_order("BTC_USDT", "g-1001"))
            .unwrap_err();
        assert!(matches!(err, ExchangeError::Invalid(_)));
    }
}
