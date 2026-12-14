//! OKX v5 USDT 永续合约（SWAP）接入：账户 / 持仓 / 当前挂单 / 历史委托 / 历史成交 / 撤单。
//!
//! # 本轮范围（只读 + 撤单）
//!
//! - 实现 [`FuturesTrading`] 的账户、持仓、挂单、历史委托、历史成交与撤单；
//! - **不实现**限价/市价下单、杠杆、保证金模式、持仓模式切换；`place_limit_order` 返回
//!   [`ExchangeError::Unsupported`]，避免误接真实下单；
//! - 默认 `allow_trading = false`：撤单同样需要显式交易开关 + Web 层风控与二次确认。
//!
//! # 签名口径（v5 私有接口）
//!
//! 预哈希串 = `timestamp + method + requestPath(含 query) + body`；HMAC-SHA256(secret, 串)
//! 后 base64。请求头：`OK-ACCESS-KEY` / `OK-ACCESS-SIGN` / `OK-ACCESS-TIMESTAMP`（ISO 8601
//! UTC 毫秒，末尾 `Z`）/ `OK-ACCESS-PASSPHRASE` / `Content-Type: application/json`。
//! GET 请求 body 为空串。
//!
//! 安全边界：密钥与 Passphrase 只从本地加密配置读取，不写入日志、响应或 git；
//! 测试使用 `https://example.invalid`，不联网。

use std::time::{SystemTime, UNIX_EPOCH};

use reqwest::Client;
use serde_json::{json, Value};

use crate::crypto::{base64_encode, hmac_sha256};
use crate::http::build_client;
use crate::private::PrivateConfig;
use crate::types::ExchangeError;

use super::futures::{
    FuturesAccount, FuturesOrder, FuturesOrderReceipt, FuturesTrade, FuturesTrading, PositionRisk,
};

pub const DEFAULT_BASE: &str = "https://www.okx.com";

/// 前端扁平符号（`BTCUSDT` / `btcusdt`）→ OKX 基础交易对（`BTC-USDT`）。
///
/// - 不含 `-`：末尾匹配 `USDT` / `USDC` 作为报价币种拆分；
/// - 已含 `-`：原样返回（不二次改造）；
/// - 大写归一化。
pub fn okx_inst_id(flat: &str) -> String {
    let s = flat.trim().to_uppercase();
    if s.contains('-') {
        return s;
    }
    if let Some(base) = s.strip_suffix("USDT") {
        return format!("{base}-USDT");
    }
    if let Some(base) = s.strip_suffix("USDC") {
        return format!("{base}-USDC");
    }
    s
}

/// 基础交易对 → SWAP 合约 instId（`BTC-USDT` → `BTC-USDT-SWAP`）；已带后缀不重复追加。
pub fn okx_swap_inst_id(flat: &str) -> String {
    let base = okx_inst_id(flat);
    if base.ends_with("-SWAP") {
        base
    } else {
        format!("{base}-SWAP")
    }
}

/// 宽松解析字符串数字 / 数字；缺失或非法返回 0.0。
fn f64_of(v: Option<&Value>) -> f64 {
    match v {
        Some(Value::Number(n)) => n.as_f64().unwrap_or(0.0),
        Some(Value::String(s)) => s.trim().parse::<f64>().unwrap_or(0.0),
        _ => 0.0,
    }
}

/// 宽松解析毫秒时间戳（OKX 多为毫秒字符串）；缺失返回 0。
fn ms_of(v: Option<&Value>) -> u64 {
    match v {
        Some(Value::Number(n)) => n.as_u64().unwrap_or(0),
        Some(Value::String(s)) => s.parse::<u64>().unwrap_or(0),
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

fn str_of(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

/// Unix 毫秒 → ISO 8601 UTC 字符串（`2026-01-02T03:04:05.678Z`）；无 chrono 依赖。
fn iso8601(ms: u64) -> String {
    let secs = ms / 1000;
    let millis = ms % 1000;
    let days = (secs / 86_400) as i64;
    let rem = (secs % 86_400) as u32;
    let (year, month, day) = civil_date(days);
    let hour = rem / 3600;
    let minute = (rem % 3600) / 60;
    let second = rem % 60;
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{millis:03}Z")
}

/// 天数（Unix 纪元起）→ 公历年/月/日（Hinnant 算法）。
fn civil_date(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 {
        z / 146_097
    } else {
        (z - 146_096) / 146_097
    };
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m as u32, d as u32)
}

#[derive(Debug, Clone)]
pub struct OkxFutures {
    cfg: PrivateConfig,
    http: Client,
}

impl OkxFutures {
    /// 构造私有客户端；Passphrase 缺失直接拒绝（OKX 私有签名必须使用）。
    pub fn new(cfg: PrivateConfig) -> Result<Self, ExchangeError> {
        if cfg.passphrase.is_empty() {
            return Err(ExchangeError::Auth(
                "OKX 需要配置 API Passphrase（与 Key/Secret 一并保存）".into(),
            ));
        }
        Ok(Self {
            cfg,
            http: build_client(),
        })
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

    /// v5 签名：`base64(HMAC-SHA256(secret, timestamp + method + requestPath + body))`。
    fn sign(secret: &[u8], timestamp: &str, method: &str, path_query: &str, body: &str) -> String {
        let prehash = format!("{timestamp}{method}{path_query}{body}");
        base64_encode(hmac_sha256(secret, prehash.as_bytes()).as_slice())
    }

    /// 校验响应信封：`code == "0"` 视为成功；鉴权类错误码 → [`ExchangeError::Auth`]，
    /// HTTP 429 → [`ExchangeError::RateLimited`]，其余 → [`ExchangeError::Api`]。
    fn check_envelope(v: &Value, status: u16) -> Result<(), ExchangeError> {
        let code = v.get("code").and_then(|c| c.as_str()).unwrap_or("");
        if status == 429 {
            return Err(ExchangeError::RateLimited);
        }
        if code == "0" {
            return Ok(());
        }
        let msg = v
            .get("msg")
            .and_then(|m| m.as_str())
            .unwrap_or("OKX 业务错误")
            .to_string();
        match code {
            "50111" | "50113" => Err(ExchangeError::Auth(msg)),
            _ => Err(ExchangeError::Api {
                code: code.parse().unwrap_or(-1),
                msg,
            }),
        }
    }

    /// 提取 `data` 数组；缺失视为响应格式错误。
    fn data_array(v: &Value) -> Result<&[Value], ExchangeError> {
        v.get("data")
            .and_then(|d| d.as_array())
            .map(|a| a.as_slice())
            .ok_or_else(|| ExchangeError::Invalid("OKX 响应缺少 data 数组".into()))
    }

    async fn signed(
        &self,
        method: reqwest::Method,
        path: &str,
        query: &str,
        body: Option<String>,
    ) -> Result<Value, ExchangeError> {
        let path_query = if query.is_empty() {
            path.to_string()
        } else {
            format!("{path}?{query}")
        };
        let body_str = body.unwrap_or_default();
        let timestamp = iso8601(Self::now_ms());
        let sign = Self::sign(
            self.cfg.secret.as_bytes(),
            &timestamp,
            method.as_str(),
            &path_query,
            &body_str,
        );

        let url = format!("{}{}", self.cfg.base_url.trim_end_matches('/'), path_query);
        let mut req = self
            .http
            .request(method, &url)
            .header("OK-ACCESS-KEY", &self.cfg.api_key)
            .header("OK-ACCESS-SIGN", sign)
            .header("OK-ACCESS-TIMESTAMP", timestamp)
            .header("OK-ACCESS-PASSPHRASE", &self.cfg.passphrase)
            .header("Content-Type", "application/json");
        if !body_str.is_empty() {
            req = req.body(body_str);
        }
        let resp = req.send().await?;
        let status = resp.status();
        let text = resp.text().await?;
        let v: Value = serde_json::from_str(&text)?;
        Self::check_envelope(&v, status.as_u16())?;
        Ok(v)
    }
}

/// 账户条目 → 归一化账户。OKX 账户口径与 Binance 不同：初始/维持保证金字段仅在接口
/// 返回时映射，缺失记 0；`total_maint_margin` 暂无直接对应字段。
fn map_account(item: &Value) -> FuturesAccount {
    let wallet = f64_of(item.get("totalEq"));
    let unrealized = f64_of(item.get("upl"));
    let position_margin = f64_of(item.get("posMgn"));
    let order_margin = f64_of(item.get("ordMgn"));
    let initial_margin = f64_of(item.get("totalMgn"));
    FuturesAccount {
        total_wallet_balance: wallet,
        total_unrealized_profit: unrealized,
        total_margin_balance: wallet + unrealized,
        available_balance: f64_of(item.get("availEq")),
        total_initial_margin: initial_margin,
        total_maint_margin: 0.0,
        total_position_initial_margin: position_margin,
        total_open_order_initial_margin: order_margin,
        max_withdraw_amount: {
            let v = f64_of(item.get("maxWithdraw"));
            if v != 0.0 {
                v
            } else {
                f64_of(item.get("availEq"))
            }
        },
        total_cross_wallet_margin: None,
        can_deposit: true,
        can_withdraw: true,
    }
}

/// 持仓条目 → 归一化持仓。`posSide` 为 `net` 时按 `pos` 符号推导多空。
fn map_position(item: &Value) -> PositionRisk {
    let pos = f64_of(item.get("pos"));
    let mark_price = f64_of(item.get("markPx"));
    let raw_side = item
        .get("posSide")
        .and_then(|v| v.as_str())
        .unwrap_or("net")
        .to_string();
    let position_side = match raw_side.as_str() {
        "long" => "LONG".to_string(),
        "short" => "SHORT".to_string(),
        _ => if pos > 0.0 {
            "LONG"
        } else if pos < 0.0 {
            "SHORT"
        } else {
            "BOTH"
        }
        .to_string(),
    };
    let margin_type = item
        .get("mgnMode")
        .and_then(|v| v.as_str())
        .unwrap_or("cross")
        .to_string();
    PositionRisk {
        symbol: str_of(item.get("instId")),
        position_amt: pos,
        entry_price: f64_of(item.get("avgPx")),
        mark_price,
        un_realized_profit: f64_of(item.get("upl")),
        leverage: f64_of(item.get("lever")),
        margin_type,
        position_side,
        liquidation_price: f64_of(item.get("liqPx")),
        notional: pos.abs() * mark_price,
        isolated_margin: f64_of(item.get("margin")),
        isolated_wallet: None,
        update_time: {
            let ms = ms_of(item.get("uTime"));
            if ms != 0 {
                Some(ms)
            } else {
                None
            }
        },
    }
}

/// 挂单 / 历史委托共用映射。`reduceOnly` 兼容布尔与字符串；缺字段宽松默认 0 / 默认值。
fn parse_orders(arr: &[Value]) -> Vec<FuturesOrder> {
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let raw_side = item.get("side").and_then(|v| v.as_str()).unwrap_or("");
        let side = match raw_side {
            "buy" => "BUY",
            "sell" => "SELL",
            other => other,
        };
        let raw_pos_side = item
            .get("posSide")
            .and_then(|v| v.as_str())
            .unwrap_or("net");
        let position_side = match raw_pos_side {
            "long" => "LONG",
            "short" => "SHORT",
            _ => "BOTH",
        };
        let orig_qty = f64_of(item.get("sz"));
        out.push(FuturesOrder {
            order_id: str_of(item.get("ordId")),
            symbol: str_of(item.get("instId")),
            side: side.to_string(),
            position_side: position_side.to_string(),
            price: f64_of(item.get("px")),
            orig_qty,
            executed_qty: f64_of(item.get("fillSz")),
            status: str_of(item.get("state")),
            order_type: str_of(item.get("ordType")),
            reduce_only: bool_of(item.get("reduceOnly")),
            time: ms_of(item.get("cTime")),
            client_order_id: str_of(item.get("clOrdId")),
            avg_price: f64_of(item.get("avgPx")),
            stop_price: 0.0,
            close_position: false,
            update_time: ms_of(item.get("uTime")),
        });
    }
    out
}

/// 历史成交映射；`fallback_symbol` 用于成交条目缺失 instId 时兜底。
fn parse_trades(arr: &[Value], fallback_symbol: &str) -> Vec<FuturesTrade> {
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let raw_side = item.get("side").and_then(|v| v.as_str()).unwrap_or("");
        let side = match raw_side {
            "buy" => "BUY",
            "sell" => "SELL",
            other => other,
        };
        let raw_pos_side = item
            .get("posSide")
            .and_then(|v| v.as_str())
            .unwrap_or("net");
        let position_side = match raw_pos_side {
            "long" => "LONG",
            "short" => "SHORT",
            _ => "BOTH",
        };
        out.push(FuturesTrade {
            id: str_of(item.get("tradeId")),
            order_id: str_of(item.get("ordId")),
            symbol: {
                let s = str_of(item.get("instId"));
                if s.is_empty() {
                    fallback_symbol.to_string()
                } else {
                    s
                }
            },
            side: side.to_string(),
            price: f64_of(item.get("fillPx")),
            qty: f64_of(item.get("fillSz")),
            realized_pnl: f64_of(item.get("realizedPnl")),
            commission: f64_of(item.get("fee")),
            commission_asset: str_of(item.get("feeCcy")),
            time: ms_of(item.get("fillTime")),
            position_side: position_side.to_string(),
        });
    }
    out
}

impl FuturesTrading for OkxFutures {
    async fn futures_account(&self) -> Result<FuturesAccount, ExchangeError> {
        // 先按 USDT 限制查询；若 data 为空（账户口径不返回分币种条目），再不带 ccy 重试一次。
        let first = self
            .signed(
                reqwest::Method::GET,
                "/api/v5/account/balance",
                "ccy=USDT",
                None,
            )
            .await?;
        let mut data: Vec<Value> = Self::data_array(&first)?.to_vec();
        if data.is_empty() {
            let retry = self
                .signed(reqwest::Method::GET, "/api/v5/account/balance", "", None)
                .await?;
            data = Self::data_array(&retry)?.to_vec();
        }
        let item = data
            .first()
            .ok_or_else(|| ExchangeError::Invalid("OKX 账户响应 data 为空".into()))?;
        Ok(map_account(item))
    }

    async fn positions(&self) -> Result<Vec<PositionRisk>, ExchangeError> {
        let value = self
            .signed(
                reqwest::Method::GET,
                "/api/v5/account/positions",
                "instType=SWAP",
                None,
            )
            .await?;
        Ok(Self::data_array(&value)?.iter().map(map_position).collect())
    }

    async fn open_orders(&self) -> Result<Vec<FuturesOrder>, ExchangeError> {
        let value = self
            .signed(
                reqwest::Method::GET,
                "/api/v5/trade/orders-pending",
                "instType=SWAP",
                None,
            )
            .await?;
        Ok(parse_orders(Self::data_array(&value)?))
    }

    async fn order_history(
        &self,
        symbol: &str,
        limit: Option<u32>,
    ) -> Result<Vec<FuturesOrder>, ExchangeError> {
        let limit = super::futures::BinanceFutures::clamp_limit(limit);
        let inst = okx_swap_inst_id(symbol);
        let query = format!("instType=SWAP&instId={inst}&limit={limit}");
        let value = self
            .signed(
                reqwest::Method::GET,
                "/api/v5/trade/orders-history",
                &query,
                None,
            )
            .await?;
        Ok(parse_orders(Self::data_array(&value)?))
    }

    async fn trade_history(
        &self,
        symbol: &str,
        limit: Option<u32>,
    ) -> Result<Vec<FuturesTrade>, ExchangeError> {
        let limit = super::futures::BinanceFutures::clamp_limit(limit);
        let inst = okx_swap_inst_id(symbol);
        let query = format!("instType=SWAP&instId={inst}&limit={limit}");
        let value = self
            .signed(reqwest::Method::GET, "/api/v5/trade/fills", &query, None)
            .await?;
        Ok(parse_trades(Self::data_array(&value)?, &inst))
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
        let inst = okx_swap_inst_id(symbol);
        let body = json!({ "instId": inst, "ordId": order_id }).to_string();
        self.signed(
            reqwest::Method::POST,
            "/api/v5/trade/cancel-order",
            "",
            Some(body),
        )
        .await?;
        Ok(())
    }

    async fn place_limit_order(
        &self,
        _symbol: &str,
        _side: &str,
        _qty: f64,
        _price: f64,
        _reduce_only: bool,
        _position_side: Option<&str>,
        _client_order_id: Option<&str>,
    ) -> Result<FuturesOrderReceipt, ExchangeError> {
        Err(ExchangeError::Unsupported(
            "OKX 合约下单本轮暂未开放（仅支持只读查询与撤单）".into(),
        ))
    }

    async fn realized_pnl_today(&self, _now_ms: u64) -> Result<f64, ExchangeError> {
        Err(ExchangeError::Unsupported(
            "OKX 当日已实现盈亏暂未开放".into(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_client(allow: bool) -> OkxFutures {
        let cfg = PrivateConfig {
            api_key: "k".into(),
            secret: "secret".into(),
            passphrase: "pass-123".into(),
            base_url: "https://example.invalid".into(),
            recv_window_ms: 5000,
            allow_trading: allow,
        };
        OkxFutures::new(cfg).unwrap()
    }

    #[test]
    fn inst_id_normalization() {
        assert_eq!(okx_inst_id("BTCUSDT"), "BTC-USDT");
        assert_eq!(okx_inst_id("btcusdt"), "BTC-USDT");
        assert_eq!(okx_inst_id("ETH-USDT"), "ETH-USDT");
        assert_eq!(okx_swap_inst_id("BTCUSDT"), "BTC-USDT-SWAP");
        assert_eq!(okx_swap_inst_id("BTC-USDT"), "BTC-USDT-SWAP");
        assert_eq!(okx_swap_inst_id("BTC-USDT-SWAP"), "BTC-USDT-SWAP");
        assert_eq!(okx_swap_inst_id("LTCUSDC"), "LTC-USDC-SWAP");
    }

    #[test]
    fn signature_stable_and_base64() {
        let ts = "2026-12-14T00:00:00.000Z";
        let s1 = OkxFutures::sign(b"secret", ts, "GET", "/api/v5/account/balance?ccy=USDT", "");
        let s2 = OkxFutures::sign(b"secret", ts, "GET", "/api/v5/account/balance?ccy=USDT", "");
        assert_eq!(s1, s2);
        // HMAC-SHA256 输出 32 字节 → base64 44 字符。
        assert_eq!(s1.len(), 44);
        assert!(s1.ends_with('='));
    }

    #[test]
    fn account_maps_string_numbers_and_missing_fields() {
        let raw = r#"{
            "totalEq": "1234.56",
            "availEq": "500.00",
            "upl": "-12.34",
            "totalMgn": "300.00",
            "posMgn": "280.00",
            "ordMgn": "20.00",
            "maxWithdraw": "490.00"
        }"#;
        let item: Value = serde_json::from_str(raw).unwrap();
        let acc = map_account(&item);
        assert_eq!(acc.total_wallet_balance, 1234.56);
        assert_eq!(acc.available_balance, 500.0);
        assert_eq!(acc.total_unrealized_profit, -12.34);
        assert_eq!(acc.total_margin_balance, 1222.22);
        assert_eq!(acc.total_initial_margin, 300.0);
        assert_eq!(acc.total_position_initial_margin, 280.0);
        assert_eq!(acc.total_open_order_initial_margin, 20.0);
        assert_eq!(acc.max_withdraw_amount, 490.0);
        assert_eq!(acc.total_maint_margin, 0.0);

        let bare: Value = serde_json::from_str("{}").unwrap();
        let bare_acc = map_account(&bare);
        assert_eq!(bare_acc.total_wallet_balance, 0.0);
        assert_eq!(bare_acc.available_balance, 0.0);
        assert!(bare_acc.can_deposit && bare_acc.can_withdraw);
    }

    #[test]
    fn positions_map_side_and_margin_mode() {
        let raw = r#"[{
            "instId": "BTC-USDT-SWAP",
            "pos": "10",
            "avgPx": "60000.5",
            "markPx": "60100.0",
            "upl": "25.00",
            "lever": "5",
            "mgnMode": "isolated",
            "liqPx": "52000.0",
            "posSide": "long",
            "uTime": "1700000000000"
        }, {
            "instId": "ETH-USDT-SWAP",
            "pos": "-4",
            "avgPx": "2980.0",
            "markPx": "2970.0",
            "upl": "-8.00",
            "lever": "10",
            "mgnMode": "cross",
            "posSide": "net"
        }]"#;
        let arr: Value = serde_json::from_str(raw).unwrap();
        let rows: Vec<PositionRisk> = arr.as_array().unwrap().iter().map(map_position).collect();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].position_side, "LONG");
        assert_eq!(rows[0].margin_type, "isolated");
        assert_eq!(rows[0].leverage, 5.0);
        assert_eq!(rows[0].notional, 10.0 * 60100.0);
        assert_eq!(rows[0].update_time, Some(1_700_000_000_000));
        // net 持仓：负数量 → SHORT。
        assert_eq!(rows[1].position_side, "SHORT");
        assert_eq!(rows[1].margin_type, "cross");
        assert_eq!(rows[1].update_time, None);
    }

    #[test]
    fn orders_parse_bool_and_string_reduce_only() {
        let raw = r#"[{
            "ordId": "o-1001",
            "instId": "BTC-USDT-SWAP",
            "side": "buy",
            "posSide": "long",
            "ordType": "limit",
            "px": "60000.0",
            "sz": "1",
            "fillSz": "0",
            "state": "live",
            "reduceOnly": false,
            "cTime": "1700000000000"
        }, {
            "ordId": "o-1002",
            "instId": "ETH-USDT-SWAP",
            "side": "sell",
            "posSide": "short",
            "ordType": "limit",
            "px": "2980.0",
            "sz": "2",
            "fillSz": "2",
            "state": "filled",
            "reduceOnly": "true",
            "avgPx": "2979.5",
            "uTime": "1700000001000"
        }]"#;
        let arr: Value = serde_json::from_str(raw).unwrap();
        let orders = parse_orders(arr.as_array().unwrap());
        assert_eq!(orders.len(), 2);
        assert_eq!(orders[0].order_id, "o-1001");
        assert_eq!(orders[0].side, "BUY");
        assert_eq!(orders[0].position_side, "LONG");
        assert!(!orders[0].reduce_only);
        assert_eq!(orders[0].executed_qty, 0.0);
        assert_eq!(orders[1].side, "SELL");
        assert_eq!(orders[1].position_side, "SHORT");
        assert!(orders[1].reduce_only);
        assert_eq!(orders[1].executed_qty, 2.0);
        assert_eq!(orders[1].avg_price, 2979.5);
        assert_eq!(orders[1].update_time, 1_700_000_001_000);
    }

    #[test]
    fn trades_map_fee_and_time() {
        let raw = r#"[{
            "tradeId": "t-1",
            "ordId": "o-1002",
            "instId": "ETH-USDT-SWAP",
            "side": "sell",
            "posSide": "short",
            "fillPx": "2979.5",
            "fillSz": "2",
            "realizedPnl": "-3.20",
            "fee": "-0.0021",
            "feeCcy": "ETH",
            "fillTime": "1700000003000"
        }]"#;
        let arr: Value = serde_json::from_str(raw).unwrap();
        let trades = parse_trades(arr.as_array().unwrap(), "ETH-USDT-SWAP");
        assert_eq!(trades.len(), 1);
        assert_eq!(trades[0].id, "t-1");
        assert_eq!(trades[0].order_id, "o-1002");
        assert_eq!(trades[0].side, "SELL");
        assert_eq!(trades[0].price, 2979.5);
        assert_eq!(trades[0].qty, 2.0);
        assert_eq!(trades[0].realized_pnl, -3.20);
        assert_eq!(trades[0].commission, -0.0021);
        assert_eq!(trades[0].commission_asset, "ETH");
        assert_eq!(trades[0].time, 1_700_000_003_000);
        assert_eq!(trades[0].position_side, "SHORT");
    }

    #[test]
    fn envelope_error_mapping() {
        let auth: Value =
            serde_json::from_str(r#"{"code":"50111","msg":"Invalid sign","data":[]}"#).unwrap();
        assert!(matches!(
            OkxFutures::check_envelope(&auth, 200),
            Err(ExchangeError::Auth(_))
        ));
        let other: Value =
            serde_json::from_str(r#"{"code":"51001","msg":"order not found","data":[]}"#).unwrap();
        match OkxFutures::check_envelope(&other, 200) {
            Err(ExchangeError::Api { code, .. }) => assert_eq!(code, 51001),
            other => panic!("expected Api, got {other:?}"),
        }
        let limited: Value = serde_json::from_str(r#"{"code":"0","msg":"","data":[]}"#).unwrap();
        assert!(matches!(
            OkxFutures::check_envelope(&limited, 429),
            Err(ExchangeError::RateLimited)
        ));
    }

    #[test]
    fn empty_passphrase_rejected_at_construction() {
        let cfg = PrivateConfig {
            api_key: "k".into(),
            secret: "secret".into(),
            passphrase: String::new(),
            base_url: "https://example.invalid".into(),
            recv_window_ms: 5000,
            allow_trading: false,
        };
        assert!(matches!(OkxFutures::new(cfg), Err(ExchangeError::Auth(_))));
    }

    #[test]
    fn trading_disabled_blocks_cancel() {
        let c = test_client(false);
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let err = rt
            .block_on(c.cancel_futures_order("BTCUSDT", "o-1001"))
            .unwrap_err();
        assert!(matches!(err, ExchangeError::Invalid(_)));
    }

    #[test]
    fn place_and_realized_pnl_unsupported() {
        let c = test_client(false);
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let err = rt
            .block_on(c.place_limit_order("BTCUSDT", "BUY", 1.0, 60000.0, false, None, None))
            .unwrap_err();
        assert!(matches!(err, ExchangeError::Unsupported(_)));
        let err = rt
            .block_on(c.realized_pnl_today(1_700_000_000_000))
            .unwrap_err();
        assert!(matches!(err, ExchangeError::Unsupported(_)));
    }

    #[test]
    fn iso8601_zero_epoch() {
        assert_eq!(iso8601(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(iso8601(1_700_000_000_123), "2023-11-14T22:13:20.123Z");
    }
}
