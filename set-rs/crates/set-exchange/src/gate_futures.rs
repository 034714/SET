//! Gate.io USDT 永续合约接入（账户 / 持仓 / 当前挂单 / 历史委托 / 历史成交 / 撤单 / 限价下单）。
//!
//! 基址复用现货 `PrivateConfig.base_url`（默认 `https://api.gateio.ws/api/v4`），路径前缀
//! `/futures/usdt`。签名口径与 Gate 现货一致：HMAC-SHA512
//! `METHOD\nrequest_path?query\nsha512_hex(body)\ntimestamp`，头部 `KEY/Timestamp/SIGN`。
//!
//! 安全边界：默认 `allow_trading = false`；限价下单需交易开关 + Web 层风控与二次确认；
//! 本轮不提供杠杆/保证金/持仓模式修改，不支持市价单、条件单与双向持仓。密钥不写入日志、
//! 响应或 git；测试使用 `https://example.invalid`，不联网。

use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::crypto::{hex_lower, hmac_sha512, sha512};
use crate::http::build_client;
use crate::private::PrivateConfig;
use crate::types::ExchangeError;

use super::futures::{
    decode_cursor, encode_cursor, in_time_window, sum_realized_pnl, utc_day_start_ms,
    validate_client_order_id, FuturesAccount, FuturesOrder, FuturesOrderReceipt, FuturesTrade,
    FuturesTrading, HistoryPage, HistoryQuery, PositionRisk,
};

pub const DEFAULT_BASE: &str = "https://api.gateio.ws/api/v4";

/// Gate 合约规格（`GET /futures/usdt/contracts/{contract}`）。字段宽松解析，缺失默认 0 / None。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct GateContractSpec {
    /// 合约名（如 `BTC_USDT`）。
    pub name: String,
    /// 每张对应的标的币数量（quanto multiplier）。
    #[serde(default)]
    pub quanto_multiplier: f64,
    /// 最小下单张数（整数张）。
    #[serde(default)]
    pub order_size_min: f64,
    /// 最大下单张数（整数张）；0 表示接口未返回上限。
    #[serde(default)]
    pub order_size_max: f64,
    /// 最大杠杆（可选，接口未返回时为 None）。
    #[serde(default)]
    pub leverage_max: Option<f64>,
    /// 最小名义价值（可选；接口未返回时为 None，不做名义校验）。
    #[serde(default)]
    pub min_notional: Option<f64>,
}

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

    /// 查询合约规格（乘数 / 最小最大张数 / 最大杠杆）。下单前必须先取到规格，无法安全换算
    /// 张数时直接返回错误，不猜测乘数。
    pub async fn contract_spec(&self, contract: &str) -> Result<GateContractSpec, ExchangeError> {
        let value = self
            .signed(
                reqwest::Method::GET,
                &format!("/futures/usdt/contracts/{contract}"),
                "",
                None,
            )
            .await?;
        Ok(GateContractSpec {
            name: value
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or(contract)
                .to_string(),
            quanto_multiplier: f64_of(value.get("quanto_multiplier")),
            order_size_min: f64_of(value.get("order_size_min")),
            order_size_max: f64_of(value.get("order_size_max")),
            leverage_max: match value.get("leverage_max") {
                Some(v) if !v.is_null() => Some(f64_of(Some(v))),
                _ => None,
            },
            min_notional: match value.get("min_notional") {
                Some(v) if !v.is_null() => Some(f64_of(Some(v))),
                _ => None,
            },
        })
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

/// 把标的币数量换算为 Gate 整数张数。
///
/// `size = qty / quanto_multiplier`；换算结果必须为整数（容差 1e-6 内），否则返回中文错误，
/// 不静默四舍五入改变用户数量。随后校验最小 / 最大张数。返回错误为中文描述。
pub fn gate_size_from_qty(qty: f64, multiplier: f64, min: f64, max: f64) -> Result<i64, String> {
    if !(multiplier > 0.0) {
        return Err("合约乘数非法（quanto_multiplier ≤ 0），无法换算张数".into());
    }
    if !(qty > 0.0) {
        return Err("数量必须大于 0".into());
    }
    let raw = qty / multiplier;
    let size = raw.round();
    if (raw - size as f64).abs() > 1e-6 {
        return Err("数量不是合约最小步长的整数倍（每张=quanto_multiplier 个币）".into());
    }
    let size = size as i64;
    if size < min as i64 {
        return Err(format!("张数 {size} 低于合约最小下单量 {min} 张"));
    }
    if max > 0.0 && size > max as i64 {
        return Err(format!("张数 {size} 超过合约最大下单量 {max} 张"));
    }
    Ok(size)
}

/// 构造 Gate 限价单 JSON body。`size` 已带符号：BUY/做多为正，SELL/做空为负。
/// Gate 单向持仓，不发送 positionSide；`client_order_id` 映射为 Gate `text`（需 `t-` 前缀）。
pub fn gate_order_body(
    contract: &str,
    size: i64,
    price: f64,
    reduce_only: bool,
    client_order_id: Option<&str>,
) -> Value {
    let mut body = json!({
        "contract": contract,
        "size": size,
        "price": format!("{price}"),
        "tif": "gtc",
        "reduce_only": reduce_only,
    });
    if let Some(id) = client_order_id {
        body["text"] = Value::String(id.to_string());
    }
    body
}

/// Gate 客户端订单号校验：字符同通用规则（字母数字 -_），长度 ≤ 32，且需 `t-` 前缀。
fn validate_gate_client_order_id(id: &str) -> Result<(), ExchangeError> {
    validate_client_order_id(id, 32).map_err(ExchangeError::Invalid)?;
    if !id.starts_with("t-") {
        return Err(ExchangeError::Invalid(
            "Gate 客户端订单号（text）需以 t- 开头".into(),
        ));
    }
    Ok(())
}

/// 解析 `/futures/usdt/account_book` 返回的 realised_pnl 条目为 `(time_ms, change)`。
///
/// Gate 时间为秒，统一换算成毫秒；`change` / `time` 缺失或非法时返回明确错误，不静默记 0。
fn parse_account_book(arr: &[Value]) -> Result<Vec<(u64, f64)>, ExchangeError> {
    let mut entries = Vec::with_capacity(arr.len());
    for item in arr {
        if let Some(typ) = item.get("type").and_then(|v| v.as_str()) {
            if typ != "realised_pnl" {
                continue;
            }
        }
        let change = match item.get("change") {
            Some(Value::Number(n)) => n.as_f64().ok_or_else(|| {
                ExchangeError::Invalid("Gate account_book change 字段无法解析".into())
            })?,
            Some(Value::String(s)) => s.trim().parse().map_err(|_| {
                ExchangeError::Invalid("Gate account_book change 字段无法解析".into())
            })?,
            other => {
                return Err(ExchangeError::Invalid(format!(
                    "Gate account_book 缺少 change 字段: {other:?}"
                )))
            }
        };
        let time_ms = match item.get("time") {
            Some(Value::Number(n)) => {
                n.as_u64().ok_or_else(|| {
                    ExchangeError::Invalid("Gate account_book time 字段无法解析".into())
                })? * 1000
            }
            Some(Value::String(s)) => {
                s.parse::<u64>().map_err(|_| {
                    ExchangeError::Invalid("Gate account_book time 字段无法解析".into())
                })? * 1000
            }
            other => {
                return Err(ExchangeError::Invalid(format!(
                    "Gate account_book 缺少 time 字段: {other:?}"
                )))
            }
        };
        entries.push((time_ms, change));
    }
    Ok(entries)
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

    async fn order_history_page(
        &self,
        query: &HistoryQuery,
    ) -> Result<HistoryPage<FuturesOrder>, ExchangeError> {
        let symbol = query.symbol.clone().unwrap_or_default();
        let offset = match &query.cursor {
            Some(c) => {
                let payload = decode_cursor(c)?;
                payload.get("offset").and_then(|v| v.as_u64()).unwrap_or(0) as usize
            }
            None => 0,
        };
        let query_str = gate_history_query(&symbol, query, offset, true);
        let value = self
            .signed(
                reqwest::Method::GET,
                "/futures/usdt/orders",
                &query_str,
                None,
            )
            .await?;
        let arr = value
            .as_array()
            .ok_or_else(|| ExchangeError::Invalid("Gate 历史委托响应不是数组".into()))?;
        // Gate 合约订单历史无可靠服务端时间区间参数：拉取一页后按 create_time 客户端过滤，
        // 命中数少于 limit 不代表区间内无更多记录（降级策略，见 PROGRESS）。
        let items: Vec<FuturesOrder> = parse_orders(arr)
            .into_iter()
            .filter(|o| in_time_window(o.time, query.start_ms, query.end_ms))
            .collect();
        let raw_len = arr.len();
        let has_more = raw_len == query.limit;
        let next_cursor = if has_more {
            Some(encode_cursor(&json!({
                "ex": "gate",
                "offset": offset + query.limit,
            })))
        } else {
            None
        };
        Ok(HistoryPage {
            items,
            next_cursor,
            has_more,
        })
    }

    async fn trade_history_page(
        &self,
        query: &HistoryQuery,
    ) -> Result<HistoryPage<FuturesTrade>, ExchangeError> {
        let symbol = query.symbol.clone().unwrap_or_default();
        let offset = match &query.cursor {
            Some(c) => {
                let payload = decode_cursor(c)?;
                payload.get("offset").and_then(|v| v.as_u64()).unwrap_or(0) as usize
            }
            None => 0,
        };
        let query_str = gate_history_query(&symbol, query, offset, false);
        let value = self
            .signed(
                reqwest::Method::GET,
                "/futures/usdt/my_trades",
                &query_str,
                None,
            )
            .await?;
        let arr = value
            .as_array()
            .ok_or_else(|| ExchangeError::Invalid("Gate 成交响应不是数组".into()))?;
        let mut fetched: Vec<FuturesTrade> = Vec::with_capacity(arr.len());
        for item in arr {
            let size = f64_of(item.get("size"));
            let side = if size >= 0.0 { "BUY" } else { "SELL" };
            fetched.push(FuturesTrade {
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
                    .unwrap_or(&symbol)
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
        let raw_len = arr.len();
        let items: Vec<FuturesTrade> = fetched
            .into_iter()
            .filter(|t| in_time_window(t.time, query.start_ms, query.end_ms))
            .collect();
        let has_more = raw_len == query.limit;
        let next_cursor = if has_more {
            Some(encode_cursor(&json!({
                "ex": "gate",
                "offset": offset + query.limit,
            })))
        } else {
            None
        };
        Ok(HistoryPage {
            items,
            next_cursor,
            has_more,
        })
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

    async fn place_limit_order(
        &self,
        symbol: &str,
        side: &str,
        qty: f64,
        price: f64,
        reduce_only: bool,
        _position_side: Option<&str>,
        client_order_id: Option<&str>,
    ) -> Result<FuturesOrderReceipt, ExchangeError> {
        if !self.cfg.allow_trading {
            return Err(ExchangeError::Invalid(
                "真实合约下单未启用：需显式 allow_trading 并通过风控/二次确认".into(),
            ));
        }
        let side = side.trim().to_uppercase();
        if side != "BUY" && side != "SELL" {
            return Err(ExchangeError::Invalid("side 仅支持 BUY/SELL".into()));
        }
        if !(price > 0.0) {
            return Err(ExchangeError::Invalid("价格必须大于 0".into()));
        }
        if !(qty > 0.0) {
            return Err(ExchangeError::Invalid("数量必须大于 0".into()));
        }
        let cid = match client_order_id {
            Some(id) => {
                validate_gate_client_order_id(id)?;
                Some(id.to_string())
            }
            None => None,
        };
        // 先取合约规格；取不到规格（网络/解析失败）则阻止下单，不猜测乘数。
        let spec = self.contract_spec(symbol).await?;
        let size = gate_size_from_qty(
            qty,
            spec.quanto_multiplier,
            spec.order_size_min,
            spec.order_size_max,
        )
        .map_err(ExchangeError::Invalid)?;
        // 规格含最小名义价值时补充名义校验；字段缺失则跳过，不编造规则。
        if let Some(min_notional) = spec.min_notional {
            let notional = qty * price;
            if min_notional > 0.0 && notional < min_notional - 1e-12 {
                return Err(ExchangeError::Invalid(format!(
                    "订单名义价值 {notional:.2} 低于最小名义价值 {min_notional}"
                )));
            }
        }
        let signed_size = if side == "BUY" { size } else { -size };
        let body = gate_order_body(symbol, signed_size, price, reduce_only, cid.as_deref());
        let value = self
            .signed(
                reqwest::Method::POST,
                "/futures/usdt/orders",
                "",
                Some(body.to_string()),
            )
            .await?;
        let price_v = value
            .get("price")
            .and_then(|v| v.as_str())
            .and_then(|s| s.parse().ok())
            .or_else(|| value.get("price").and_then(|v| v.as_f64()));
        Ok(FuturesOrderReceipt {
            order_id: value
                .get("id")
                .map(super::futures::de_id_to_string)
                .unwrap_or_default(),
            symbol: value
                .get("contract")
                .and_then(|v| v.as_str())
                .unwrap_or(symbol)
                .to_string(),
            side,
            position_side: String::new(),
            price: price_v,
            qty: size as f64 * spec.quanto_multiplier,
            status: value
                .get("status")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
        })
    }

    async fn realized_pnl_today(&self, now_ms: u64) -> Result<f64, ExchangeError> {
        let start_ms = utc_day_start_ms(now_ms);
        let from = start_ms / 1000;
        let to = now_ms / 1000;
        let query = format!("type=realised_pnl&from={from}&to={to}");
        let value = self
            .signed(
                reqwest::Method::GET,
                "/futures/usdt/account_book",
                &query,
                None,
            )
            .await?;
        let arr = value
            .as_array()
            .ok_or_else(|| ExchangeError::Invalid("Gate account_book 响应不是数组".into()))?;
        let entries = parse_account_book(arr)?;
        Ok(sum_realized_pnl(&entries, start_ms, now_ms))
    }
}

/// Gate 历史分页查询串（纯函数）：`contract` / `limit` / `offset`；时间区间由客户端过滤。
fn gate_history_query(contract: &str, q: &HistoryQuery, offset: usize, finished: bool) -> String {
    let mut parts = vec![
        format!("contract={contract}"),
        format!("limit={}", q.limit),
        format!("offset={offset}"),
    ];
    if finished {
        parts.insert(0, "status=finished".to_string());
    }
    parts.join("&")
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
            passphrase: String::new(),
            base_url: "https://example.invalid".into(),
            recv_window_ms: 5000,
            allow_trading: allow,
        })
    }

    #[test]
    fn gate_history_query_has_contract_limit_offset() {
        let q = HistoryQuery {
            symbol: Some("BTC_USDT".into()),
            start_ms: None,
            end_ms: None,
            limit: 50,
            cursor: None,
        };
        let orders = gate_history_query("BTC_USDT", &q, 100, true);
        assert!(orders.contains("contract=BTC_USDT"));
        assert!(orders.contains("limit=50"));
        assert!(orders.contains("offset=100"));
        assert!(orders.contains("status=finished"));
        let trades = gate_history_query("BTC_USDT", &q, 0, false);
        assert!(!trades.contains("status="));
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

    #[test]
    fn gate_size_exact_division() {
        // 乘数 0.01：0.5 币 = 50 张；乘数 1：1 币 = 1 张。
        assert_eq!(gate_size_from_qty(0.5, 0.01, 1.0, 1000.0).unwrap(), 50);
        assert_eq!(gate_size_from_qty(1.0, 1.0, 1.0, 100.0).unwrap(), 1);
    }

    #[test]
    fn gate_size_rejects_non_integer_and_bounds() {
        // 50.5 张：非整数倍。
        assert!(gate_size_from_qty(0.505, 0.01, 1.0, 1000.0).is_err());
        // 0.5 张：低于最小张数。
        assert!(gate_size_from_qty(0.005, 0.01, 1.0, 1000.0).is_err());
        // 5000 张：超过最大张数。
        assert!(gate_size_from_qty(50.0, 0.01, 1.0, 100.0).is_err());
        // 乘数为 0 / 负；数量为 0。
        assert!(gate_size_from_qty(1.0, 0.0, 1.0, 100.0).is_err());
        assert!(gate_size_from_qty(1.0, -0.01, 1.0, 100.0).is_err());
        assert!(gate_size_from_qty(0.0, 0.01, 1.0, 100.0).is_err());
    }

    #[test]
    fn gate_order_body_signed_size_and_price_string() {
        let buy = gate_order_body("BTC_USDT", 50, 60000.0, false, None);
        assert_eq!(buy["size"], json!(50));
        assert_eq!(buy["contract"], json!("BTC_USDT"));
        assert_eq!(buy["price"], json!("60000"));
        assert_eq!(buy["tif"], json!("gtc"));
        assert_eq!(buy["reduce_only"], json!(false));
        assert!(buy.get("text").is_none());

        let sell = gate_order_body("BTC_USDT", -50, 60000.0, true, Some("t-set-1"));
        assert_eq!(sell["size"], json!(-50));
        assert_eq!(sell["reduce_only"], json!(true));
        assert_eq!(sell["text"], json!("t-set-1"));
    }

    #[test]
    fn trading_disabled_blocks_place() {
        let c = test_client(false);
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let err = rt
            .block_on(c.place_limit_order("BTC_USDT", "BUY", 0.5, 60000.0, false, None, None))
            .unwrap_err();
        assert!(matches!(err, ExchangeError::Invalid(_)));
    }

    #[test]
    fn gate_account_book_deserializes_change_and_seconds_time() {
        let raw = r#"[
            {"type":"realised_pnl","time":1700000000,"change":"8.00"},
            {"type":"realised_pnl","time":1700000001,"change":"-2.50"},
            {"type":"fee","time":1700000002,"change":"-0.01"}
        ]"#;
        let v: Value = serde_json::from_str(raw).unwrap();
        let entries = parse_account_book(v.as_array().unwrap()).unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].0, 1_700_000_000_000);
        let start = 1_700_000_000_000u64;
        let end = start + 86_400_000;
        assert_eq!(sum_realized_pnl(&entries, start, end), 5.50);
    }

    #[test]
    fn gate_account_book_missing_change_is_an_error() {
        let raw = r#"[{"type":"realised_pnl","time":1700000000}]"#;
        let v: Value = serde_json::from_str(raw).unwrap();
        assert!(matches!(
            parse_account_book(v.as_array().unwrap()),
            Err(ExchangeError::Invalid(_))
        ));
    }

    #[test]
    fn gate_realized_pnl_readable_when_trading_disabled() {
        let c = test_client(false);
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let err = rt
            .block_on(c.realized_pnl_today(1_700_000_000_000))
            .unwrap_err();
        assert!(!matches!(err, ExchangeError::Invalid(_)));
    }

    #[test]
    fn gate_client_order_id_requires_t_prefix_and_rules() {
        assert!(validate_gate_client_order_id("t-set-1").is_ok());
        // 缺 t- 前缀。
        assert!(matches!(
            validate_gate_client_order_id("set-1"),
            Err(ExchangeError::Invalid(_))
        ));
        // 非法字符。
        assert!(matches!(
            validate_gate_client_order_id("t-bad id!"),
            Err(ExchangeError::Invalid(_))
        ));
        // 超长（t- + 31 字符 = 33 > 32）。
        assert!(matches!(
            validate_gate_client_order_id(&format!("t-{}", "a".repeat(31))),
            Err(ExchangeError::Invalid(_))
        ));
    }
}
