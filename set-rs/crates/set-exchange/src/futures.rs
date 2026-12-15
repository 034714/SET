//! 币安 USD-M 永续合约（Futures U-margined）只读接入与预留的下单路径。
//!
//! # 安全边界（重要，与现货私有接口一致）
//!
//! - 默认 `allow_trading = false`：仅允许查询账户权益、持仓与当前挂单；撤单/下单必须显式开启。
//! - 本轮**不向 Web 注册任何下单路由、不加下单按钮、不接入实时引擎与风控**；
//!   `place_futures_order` 只是已带参数校验与单测的底层预留路径，供下一轮在用户确认
//!   保证金模式、杠杆、单向/双向持仓、reduce-only 与二次确认后再接线。
//! - 密钥只来自本地加密凭据或环境变量，不写日志、错误信息或 git；本模块不提供提币、
//!   资金划转、杠杆/保证金模式修改等高危接口。
//! - 沙箱无外网；所有单测使用 `https://example.invalid`，不发起真实网络请求。
//!
//! 接口口径：
//! - 账户：`GET /fapi/v2/account`
//! - 持仓：`GET /fapi/v1/positionRisk`
//! - 当前挂单：`GET /fapi/v1/openOrders`
//! - 撤单：`DELETE /fapi/v1/order`
//! - 预留下单：`POST /fapi/v1/order`

use std::time::{SystemTime, UNIX_EPOCH};

use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::crypto::{hex_lower, hmac_sha256};
use crate::http::build_client;
use crate::private::{map_api_error, url_encode, PrivateConfig};
use crate::trigger::{validate_trigger_req, TriggerOrderReq};
use crate::types::ExchangeError;

/// 供 Gate 等其它交易所客户端复用：从 JSON 值提取订单号字符串。
pub(crate) fn de_id_to_string(v: &Value) -> String {
    de::id_value_to_string(v)
}

/// UTC 当日 00:00 的毫秒时间戳：`now_ms - now_ms % 86_400_000`。
///
/// 与本地 journal 的 UTC 日界（`now_secs.rem_euclid(86_400)`）口径一致，只是单位换成毫秒。
pub fn utc_day_start_ms(now_ms: u64) -> u64 {
    now_ms - now_ms % 86_400_000
}

/// 累加时间落在 `[start_ms, end_ms)` 区间内的已实现盈亏；条目为 `(time_ms, pnl)`。
///
/// 区间左闭右开；区间外、时间缺失为 0 的条目不会被计入。
pub fn sum_realized_pnl(entries: &[(u64, f64)], start_ms: u64, end_ms: u64) -> f64 {
    entries
        .iter()
        .filter(|(t, _)| *t >= start_ms && *t < end_ms)
        .map(|(_, p)| p)
        .sum()
}

/// 宽松解析 JSON 值为 f64；缺失 / 非法返回 `None`（与 `de::f64_loose` 口径一致，但面向 `Value`）。
fn f64_value(v: Option<&Value>) -> Option<f64> {
    match v {
        Some(Value::Number(n)) => n.as_f64(),
        Some(Value::String(s)) => s.trim().parse().ok(),
        _ => None,
    }
}

/// 校验客户端订单号（幂等键）字符与长度：仅字母、数字、`-`、`_`；长度 ≤ `max_len`。
///
/// Binance `newClientOrderId` 上限 36；Gate `text` 上限 32（另需 `t-` 前缀，由 Gate 实现追加校验）。
pub fn validate_client_order_id(id: &str, max_len: usize) -> Result<(), String> {
    if id.is_empty() {
        return Err("客户端订单号不能为空".into());
    }
    if id.len() > max_len {
        return Err(format!("客户端订单号长度不能超过 {max_len} 个字符"));
    }
    if !id
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err("客户端订单号仅允许字母、数字、-、_".into());
    }
    Ok(())
}

/// 交易对精度 / 数量 / 名义价值规则（来自 Binance `exchangeInfo` 的 filters）。
#[derive(Debug, Clone, PartialEq, Default)]
pub struct OrderFilters {
    /// 价格最小变动（tickSize）；0 表示接口未返回。
    pub tick_size: f64,
    /// 数量最小步长（stepSize）；0 表示接口未返回。
    pub step_size: f64,
    /// 最小下单数量（minQty）。
    pub min_qty: f64,
    /// 最大下单数量（maxQty）；0 表示无上限。
    pub max_qty: f64,
    /// 最小名义价值（minNotional / notional）；0 表示接口未返回。
    pub min_notional: f64,
}

/// 合约历史查询参数（时间为 UTC 毫秒；`cursor` 为不透明分页锚点，前端不可伪造内容）。
#[derive(Debug, Clone, Default)]
pub struct HistoryQuery {
    pub symbol: Option<String>,
    pub start_ms: Option<u64>,
    pub end_ms: Option<u64>,
    pub limit: usize,
    pub cursor: Option<String>,
}

/// 一页历史结果；`next_cursor` 仅在确实还能继续翻页时返回。
#[derive(Debug, Clone, PartialEq)]
pub struct HistoryPage<T> {
    pub items: Vec<T>,
    pub next_cursor: Option<String>,
    pub has_more: bool,
}

impl HistoryQuery {
    /// 历史分页条数：缺省 50，下限 1，上限 100（与交易所单页常规口径对齐）。
    pub fn clamp_history_limit(limit: Option<u32>) -> usize {
        match limit {
            None => 50,
            Some(n) => n.clamp(1, 100) as usize,
        }
    }

    pub fn new(
        symbol: Option<String>,
        start_ms: Option<u64>,
        end_ms: Option<u64>,
        limit: Option<u32>,
        cursor: Option<String>,
    ) -> Self {
        Self {
            symbol,
            start_ms,
            end_ms,
            limit: Self::clamp_history_limit(limit),
            cursor,
        }
    }
}

/// 时间区间过滤（闭区间：`start <= time <= end`；缺省边界不限制）。
pub fn in_time_window(time_ms: u64, start_ms: Option<u64>, end_ms: Option<u64>) -> bool {
    if let Some(s) = start_ms {
        if time_ms < s {
            return false;
        }
    }
    if let Some(e) = end_ms {
        if time_ms > e {
            return false;
        }
    }
    true
}

/// 解析历史时间入参：纯数字按 UTC 毫秒时间戳；否则按 `YYYY-MM-DDTHH:MM[:SS]`
/// （datetime-local，无时区，按 UTC 解释）。空串返回 `None`。
pub fn parse_history_time_ms(raw: &str) -> Result<Option<u64>, String> {
    let s = raw.trim();
    if s.is_empty() {
        return Ok(None);
    }
    if let Ok(ms) = s.parse::<u64>() {
        return Ok(Some(ms));
    }
    datetime_local_ms(s).map(Some)
}

/// `YYYY-MM-DDTHH:MM[:SS]`（datetime-local，按 UTC）→ 毫秒时间戳。
fn datetime_local_ms(s: &str) -> Result<u64, String> {
    let (date, time) = s
        .split_once('T')
        .ok_or_else(|| "时间格式需为 YYYY-MM-DDTHH:MM".to_string())?;
    let dp: Vec<&str> = date.split('-').collect();
    if dp.len() != 3 {
        return Err("日期格式需为 YYYY-MM-DD".into());
    }
    let year: i64 = dp[0].parse().map_err(|_| "年份非法".to_string())?;
    let month: u32 = dp[1].parse().map_err(|_| "月份非法".to_string())?;
    let day: u32 = dp[2].parse().map_err(|_| "日期非法".to_string())?;
    let tp: Vec<&str> = time.split(':').collect();
    let hour: u32 = tp[0].parse().map_err(|_| "小时非法".to_string())?;
    let minute: u32 = tp.get(1).map(|x| x.parse().unwrap_or(0)).unwrap_or(0);
    let second: u32 = tp.get(2).map(|x| x.parse().unwrap_or(0)).unwrap_or(0);
    let days = civil_to_days(year, month, day);
    Ok(days.max(0) as u64 * 86_400_000
        + hour as u64 * 3_600_000
        + minute as u64 * 60_000
        + second as u64 * 1000)
}

/// 公历年月日 → 公历纪元天数（Hinnant 算法口径）。
fn civil_to_days(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y / 400 } else { y - 399 };
    let yoe = y - era * 400;
    let march = if m < 4 { m + 9 } else { m - 3 };
    let doy = (153 * march + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy as i64;
    era * 146_097 + doe - 719_468
}

const CURSOR_B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

fn cursor_b64_encode(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(CURSOR_B64[((n >> 18) & 63) as usize] as char);
        out.push(CURSOR_B64[((n >> 12) & 63) as usize] as char);
        if chunk.len() >= 2 {
            out.push(CURSOR_B64[((n >> 6) & 63) as usize] as char);
        }
        if chunk.len() >= 3 {
            out.push(CURSOR_B64[(n & 63) as usize] as char);
        }
    }
    out
}

fn cursor_b64_decode(s: &str) -> Result<Vec<u8>, ExchangeError> {
    let mut value = 0u32;
    let mut bits = 0;
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    for ch in s.chars() {
        let idx = CURSOR_B64.iter().position(|&c| c as char == ch);
        let idx =
            idx.ok_or_else(|| ExchangeError::Invalid("分页游标无效或已过期，请重新查询".into()))?;
        value = (value << 6) | idx as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((value >> bits) as u8);
            value &= (1 << bits) - 1;
        }
    }
    Ok(out)
}

/// 编码分页锚点 JSON（`ex` / `anchor` / `offset`）为不透明 URL-safe 字符串。
pub fn encode_cursor(payload: &Value) -> String {
    cursor_b64_encode(payload.to_string().as_bytes())
}

/// 解码不透明分页游标；非法 / 损坏 / JSON 不匹配一律返回中文错误。
pub fn decode_cursor(cursor: &str) -> Result<Value, ExchangeError> {
    let bytes = cursor_b64_decode(cursor)?;
    let text = String::from_utf8(bytes)
        .map_err(|_| ExchangeError::Invalid("分页游标无效或已过期，请重新查询".into()))?;
    serde_json::from_str(&text)
        .map_err(|_| ExchangeError::Invalid("分页游标无效或已过期，请重新查询".into()))
}

/// 交易对精度规则内存缓存：`symbol -> (写入秒级时间戳, OrderFilters)`，TTL 10 分钟。
static FILTER_CACHE: std::sync::OnceLock<
    std::sync::Mutex<std::collections::HashMap<String, (i64, OrderFilters)>>,
> = std::sync::OnceLock::new();

fn filter_cache(
) -> &'static std::sync::Mutex<std::collections::HashMap<String, (i64, OrderFilters)>> {
    FILTER_CACHE.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

/// 下单前纯精度 / 数量 / 名义价值校验；不满足返回中文错误（带交易所规则数值），不静默取整。
///
/// 价格须为 `tick_size` 整数倍、数量须为 `step_size` 整数倍（容差 1e-9）；数量落在
/// `[min_qty, max_qty]`；`qty * price ≥ min_notional`。规则字段为 0 时跳过对应校验。
pub fn validate_order_precision(
    price: f64,
    qty: f64,
    tick_size: f64,
    step_size: f64,
    min_qty: f64,
    max_qty: f64,
    min_notional: f64,
) -> Result<(), String> {
    if tick_size > 0.0 {
        let rem = price / tick_size;
        if (rem - rem.round()).abs() > 1e-9 {
            return Err(format!(
                "价格 {price} 不是最小价格变动 tickSize {tick_size} 的整数倍"
            ));
        }
    }
    if step_size > 0.0 {
        let rem = qty / step_size;
        if (rem - rem.round()).abs() > 1e-9 {
            return Err(format!(
                "数量 {qty} 不是最小数量步长 stepSize {step_size} 的整数倍"
            ));
        }
    }
    if qty < min_qty - 1e-12 {
        return Err(format!("数量 {qty} 低于最小下单量 minQty {min_qty}"));
    }
    if max_qty > 0.0 && qty > max_qty + 1e-12 {
        return Err(format!("数量 {qty} 超过最大下单量 maxQty {max_qty}"));
    }
    let notional = qty * price;
    if min_notional > 0.0 && notional < min_notional - 1e-12 {
        return Err(format!(
            "订单名义价值 {notional:.2} 低于最小名义价值 minNotional {min_notional}"
        ));
    }
    Ok(())
}

/// 币安合约 REST 默认域名（公开行情与私有签名同域）。
pub const DEFAULT_BASE: &str = "https://fapi.binance.com";

/// 合约账户权益（归一化字段，来自 `GET /fapi/v2/account`）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FuturesAccount {
    #[serde(
        rename(deserialize = "totalWalletBalance", serialize = "total_wallet_balance"),
        deserialize_with = "de::f64_loose"
    )]
    pub total_wallet_balance: f64,
    #[serde(
        rename(
            deserialize = "totalUnrealizedProfit",
            serialize = "total_unrealized_profit"
        ),
        deserialize_with = "de::f64_loose"
    )]
    pub total_unrealized_profit: f64,
    #[serde(
        rename(deserialize = "totalMarginBalance", serialize = "total_margin_balance"),
        deserialize_with = "de::f64_loose"
    )]
    pub total_margin_balance: f64,
    #[serde(
        rename(deserialize = "availableBalance", serialize = "available_balance"),
        deserialize_with = "de::f64_loose"
    )]
    pub available_balance: f64,
    #[serde(
        rename(deserialize = "totalInitialMargin", serialize = "total_initial_margin"),
        deserialize_with = "de::f64_loose"
    )]
    pub total_initial_margin: f64,
    #[serde(
        rename(deserialize = "totalMaintMargin", serialize = "total_maint_margin"),
        deserialize_with = "de::f64_loose"
    )]
    pub total_maint_margin: f64,
    #[serde(
        rename(
            deserialize = "totalPositionInitialMargin",
            serialize = "total_position_initial_margin"
        ),
        deserialize_with = "de::f64_loose",
        default
    )]
    pub total_position_initial_margin: f64,
    #[serde(
        rename(
            deserialize = "totalOpenOrderInitialMargin",
            serialize = "total_open_order_initial_margin"
        ),
        deserialize_with = "de::f64_loose",
        default
    )]
    pub total_open_order_initial_margin: f64,
    #[serde(
        rename(deserialize = "maxWithdrawAmount", serialize = "max_withdraw_amount"),
        deserialize_with = "de::f64_loose",
        default
    )]
    pub max_withdraw_amount: f64,
    #[serde(
        rename(
            deserialize = "totalCrossWalletMargin",
            serialize = "total_cross_wallet_margin"
        ),
        deserialize_with = "de::f64_loose_opt",
        default
    )]
    pub total_cross_wallet_margin: Option<f64>,
    #[serde(rename(deserialize = "canDeposit", serialize = "can_deposit"))]
    pub can_deposit: bool,
    #[serde(rename(deserialize = "canWithdraw", serialize = "can_withdraw"))]
    pub can_withdraw: bool,
}

/// 持仓风险（归一化字段，来自 `GET /fapi/v1/positionRisk`）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PositionRisk {
    #[serde(rename(deserialize = "symbol", serialize = "symbol"))]
    pub symbol: String,
    #[serde(
        rename(deserialize = "positionAmt", serialize = "position_amt"),
        deserialize_with = "de::f64_loose"
    )]
    pub position_amt: f64,
    #[serde(
        rename(deserialize = "entryPrice", serialize = "entry_price"),
        deserialize_with = "de::f64_loose"
    )]
    pub entry_price: f64,
    #[serde(
        rename(deserialize = "markPrice", serialize = "mark_price"),
        deserialize_with = "de::f64_loose"
    )]
    pub mark_price: f64,
    #[serde(
        rename(deserialize = "unRealizedProfit", serialize = "un_realized_profit"),
        deserialize_with = "de::f64_loose"
    )]
    pub un_realized_profit: f64,
    #[serde(
        rename(deserialize = "leverage", serialize = "leverage"),
        deserialize_with = "de::f64_loose"
    )]
    pub leverage: f64,
    #[serde(rename(deserialize = "marginType", serialize = "margin_type"))]
    pub margin_type: String,
    #[serde(rename(deserialize = "positionSide", serialize = "position_side"))]
    pub position_side: String,
    #[serde(
        rename(deserialize = "liquidationPrice", serialize = "liquidation_price"),
        deserialize_with = "de::f64_loose"
    )]
    pub liquidation_price: f64,
    #[serde(
        rename(deserialize = "notional", serialize = "notional"),
        deserialize_with = "de::f64_loose",
        default
    )]
    pub notional: f64,
    #[serde(
        rename(deserialize = "isolatedMargin", serialize = "isolated_margin"),
        deserialize_with = "de::f64_loose",
        default
    )]
    pub isolated_margin: f64,
    #[serde(
        rename(deserialize = "isolatedWallet", serialize = "isolated_wallet"),
        deserialize_with = "de::f64_loose_opt",
        default
    )]
    pub isolated_wallet: Option<f64>,
    #[serde(rename(deserialize = "updateTime", serialize = "update_time"), default)]
    pub update_time: Option<u64>,
}

/// 当前挂单（归一化字段，来自 `GET /fapi/v1/openOrders`）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FuturesOrder {
    #[serde(
        rename(deserialize = "orderId", serialize = "order_id"),
        deserialize_with = "de::id_loose",
        default
    )]
    pub order_id: String,
    #[serde(rename(deserialize = "symbol", serialize = "symbol"))]
    pub symbol: String,
    #[serde(rename(deserialize = "side", serialize = "side"))]
    pub side: String,
    #[serde(rename(deserialize = "positionSide", serialize = "position_side"))]
    pub position_side: String,
    #[serde(
        rename(deserialize = "price", serialize = "price"),
        deserialize_with = "de::f64_loose"
    )]
    pub price: f64,
    #[serde(
        rename(deserialize = "origQty", serialize = "orig_qty"),
        deserialize_with = "de::f64_loose"
    )]
    pub orig_qty: f64,
    #[serde(
        rename(deserialize = "executedQty", serialize = "executed_qty"),
        deserialize_with = "de::f64_loose"
    )]
    pub executed_qty: f64,
    #[serde(rename(deserialize = "status", serialize = "status"))]
    pub status: String,
    #[serde(rename(deserialize = "type", serialize = "order_type"))]
    pub order_type: String,
    #[serde(
        rename(deserialize = "reduceOnly", serialize = "reduce_only"),
        deserialize_with = "de::bool_loose"
    )]
    pub reduce_only: bool,
    #[serde(rename(deserialize = "time", serialize = "time"))]
    pub time: u64,
    #[serde(
        rename(deserialize = "clientOrderId", serialize = "client_order_id"),
        default
    )]
    pub client_order_id: String,
    #[serde(
        rename(deserialize = "avgPrice", serialize = "avg_price"),
        deserialize_with = "de::f64_loose",
        default
    )]
    pub avg_price: f64,
    #[serde(
        rename(deserialize = "stopPrice", serialize = "stop_price"),
        deserialize_with = "de::f64_loose",
        default
    )]
    pub stop_price: f64,
    #[serde(
        rename(deserialize = "closePosition", serialize = "close_position"),
        deserialize_with = "de::bool_loose",
        default
    )]
    pub close_position: bool,
    #[serde(rename(deserialize = "updateTime", serialize = "update_time"), default)]
    pub update_time: u64,
}

/// 成交记录（归一化字段，来自 `GET /fapi/v1/userTrades`）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FuturesTrade {
    #[serde(
        rename(deserialize = "id", serialize = "id"),
        deserialize_with = "de::id_loose",
        default
    )]
    pub id: String,
    #[serde(
        rename(deserialize = "orderId", serialize = "order_id"),
        deserialize_with = "de::id_loose",
        default
    )]
    pub order_id: String,
    #[serde(rename(deserialize = "symbol", serialize = "symbol"))]
    pub symbol: String,
    #[serde(rename(deserialize = "side", serialize = "side"))]
    pub side: String,
    #[serde(
        rename(deserialize = "price", serialize = "price"),
        deserialize_with = "de::f64_loose"
    )]
    pub price: f64,
    #[serde(
        rename(deserialize = "qty", serialize = "qty"),
        deserialize_with = "de::f64_loose"
    )]
    pub qty: f64,
    #[serde(
        rename(deserialize = "realizedPnl", serialize = "realized_pnl"),
        deserialize_with = "de::f64_loose",
        default
    )]
    pub realized_pnl: f64,
    #[serde(
        rename(deserialize = "commission", serialize = "commission"),
        deserialize_with = "de::f64_loose",
        default
    )]
    pub commission: f64,
    #[serde(
        rename(deserialize = "commissionAsset", serialize = "commission_asset"),
        default
    )]
    pub commission_asset: String,
    #[serde(rename(deserialize = "time", serialize = "time"))]
    pub time: u64,
    #[serde(
        rename(deserialize = "positionSide", serialize = "position_side"),
        default
    )]
    pub position_side: String,
}

/// 预留下单回执（仅底层方法使用；Web 本轮不暴露下单接口）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FuturesOrderReceipt {
    pub order_id: String,
    pub symbol: String,
    pub side: String,
    pub position_side: String,
    pub price: Option<f64>,
    pub qty: f64,
    pub status: String,
}

/// 杠杆设置回执（`POST /fapi/v1/leverage`）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FuturesLeverageResult {
    pub symbol: String,
    pub leverage: u32,
    pub max_notional_value: Option<f64>,
}

/// 合约私有交易统一接口（查询 + 撤单；下单为预留能力，不在本 trait 内）。
// trait 方法保持 async fn 以匹配既有交易所实现；auto trait bound 限制与既有方法一致，
// 此处统一抑制结构性提示，不针对单条新方法放宽其它业务 lint。
#[allow(async_fn_in_trait)]
pub trait FuturesTrading {
    /// 查询合约账户权益。
    async fn futures_account(&self) -> Result<FuturesAccount, ExchangeError>;
    /// 查询当前持仓（含零仓位条目由前端按数量过滤）。
    async fn positions(&self) -> Result<Vec<PositionRisk>, ExchangeError>;
    /// 查询当前挂单。
    async fn open_orders(&self) -> Result<Vec<FuturesOrder>, ExchangeError>;
    /// 查询历史委托分页（时间区间 + 游标分页）。
    async fn order_history_page(
        &self,
        query: &HistoryQuery,
    ) -> Result<HistoryPage<FuturesOrder>, ExchangeError>;
    /// 查询历史成交分页（时间区间 + 游标分页）。
    async fn trade_history_page(
        &self,
        query: &HistoryQuery,
    ) -> Result<HistoryPage<FuturesTrade>, ExchangeError>;
    /// 历史委托薄封装：默认最近若干条，无时间区间与游标。
    async fn order_history(
        &self,
        symbol: &str,
        limit: Option<u32>,
    ) -> Result<Vec<FuturesOrder>, ExchangeError> {
        let q = HistoryQuery::new(Some(symbol.to_string()), None, None, limit, None);
        Ok(self.order_history_page(&q).await?.items)
    }
    /// 历史成交薄封装：默认最近若干条，无时间区间与游标。
    async fn trade_history(
        &self,
        symbol: &str,
        limit: Option<u32>,
    ) -> Result<Vec<FuturesTrade>, ExchangeError> {
        let q = HistoryQuery::new(Some(symbol.to_string()), None, None, limit, None);
        Ok(self.trade_history_page(&q).await?.items)
    }
    /// 按订单号撤单。需开启交易开关。
    async fn cancel_futures_order(&self, symbol: &str, order_id: &str)
        -> Result<(), ExchangeError>;
    /// 按客户端单号（clientOrderId / clOrdId / text）反查订单；找不到返回 `Ok(None)`；
    /// 不支持的交易所返回 `Unsupported`。默认实现返回 Unsupported。
    async fn find_order_by_client_id(
        &self,
        _symbol: &str,
        _cid: &str,
    ) -> Result<Option<FuturesOrder>, ExchangeError> {
        Err(ExchangeError::Unsupported(
            "该交易所暂不支持按客户端单号反查订单".into(),
        ))
    }
    /// 限价下单（统一入口）。`position_side` 仅 Binance 双向持仓使用；Gate 单向持仓忽略。
    /// `client_order_id` 为客户端幂等键（Binance `newClientOrderId` / Gate `text`）；
    /// `None` 时由交易所生成。需开启交易开关；风控与二次确认由 Web 层在调用前完成。
    async fn place_limit_order(
        &self,
        symbol: &str,
        side: &str,
        qty: f64,
        price: f64,
        reduce_only: bool,
        position_side: Option<&str>,
        client_order_id: Option<&str>,
    ) -> Result<FuturesOrderReceipt, ExchangeError>;
    /// 查询合约账户当日（UTC 日界）已实现盈亏（报价币种，通常 USDT）。
    /// 只读接口：交易开关关闭也可调用；失败由上层风控决定阻止或降级。
    async fn realized_pnl_today(&self, now_ms: u64) -> Result<f64, ExchangeError>;

    /// 修改限价挂单价格 / 数量；`new_price`、`new_qty` 至少提供一项。原生不支持改单的
    /// 交易所返回 [`ExchangeError::Unsupported`]，由 Web 层编排「撤旧单 + 下新单」。
    /// 默认 Unsupported；仅 OKX 实现原生 amend。
    async fn amend_limit_order(
        &self,
        _symbol: &str,
        _order_id: &str,
        _new_price: Option<f64>,
        _new_qty: Option<f64>,
        _client_order_id: Option<&str>,
    ) -> Result<FuturesOrderReceipt, ExchangeError> {
        Err(ExchangeError::Unsupported(
            "该交易所不支持原生改单，需撤旧单并重新下单".into(),
        ))
    }

    /// 条件单（止损 / 止盈 / 市价触发）下单。默认 Unsupported；仅 Binance 实现请求构造，
    /// Gate / OKX 触发单字段需联网核对，本轮不构造猜测性请求体。
    async fn place_trigger_order(
        &self,
        _req: &TriggerOrderReq,
    ) -> Result<FuturesOrderReceipt, ExchangeError> {
        Err(ExchangeError::Unsupported(
            "该交易所条件单暂未适配（触发单字段需联网核对）".into(),
        ))
    }
}

/// 币安 USD-M 永续合约私有客户端。
#[derive(Debug, Clone)]
pub struct BinanceFutures {
    cfg: PrivateConfig,
    http: Client,
}

impl BinanceFutures {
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

    const FILTER_TTL_SECS: i64 = 600;

    /// 公共行情 GET（无需签名）；用于 `exchangeInfo` 精度规则拉取。
    async fn public_get(&self, path: &str) -> Result<Value, ExchangeError> {
        let url = format!("{}{}", self.cfg.base_url.trim_end_matches('/'), path);
        let resp = self.http.get(&url).send().await?;
        let status = resp.status();
        let text = resp.text().await?;
        if status.is_success() {
            Ok(serde_json::from_str(&text)?)
        } else {
            Err(map_api_error(status.as_u16(), &text))
        }
    }

    /// 解析 `exchangeInfo` 中指定 symbol 的 PRICE_FILTER / LOT_SIZE / MIN_NOTIONAL。
    fn parse_filters(symbol: &str, value: &Value) -> Result<OrderFilters, ExchangeError> {
        let symbols = value
            .get("symbols")
            .and_then(|v| v.as_array())
            .ok_or_else(|| ExchangeError::Invalid("exchangeInfo 响应缺少 symbols 数组".into()))?;
        let sym = symbols
            .iter()
            .find(|s| s.get("symbol").and_then(|v| v.as_str()) == Some(symbol))
            .ok_or_else(|| {
                ExchangeError::Invalid(format!("exchangeInfo 未返回交易对 {symbol} 的规则"))
            })?;
        let mut filters = OrderFilters::default();
        if let Some(arr) = sym.get("filters").and_then(|v| v.as_array()) {
            for f in arr {
                let ft = f.get("filterType").and_then(|v| v.as_str()).unwrap_or("");
                match ft {
                    "PRICE_FILTER" => {
                        filters.tick_size = f64_value(f.get("tickSize")).unwrap_or(0.0);
                    }
                    "LOT_SIZE" => {
                        filters.step_size = f64_value(f.get("stepSize")).unwrap_or(0.0);
                        filters.min_qty = f64_value(f.get("minQty")).unwrap_or(0.0);
                        filters.max_qty = f64_value(f.get("maxQty")).unwrap_or(0.0);
                    }
                    "MIN_NOTIONAL" => {
                        filters.min_notional = f64_value(f.get("notional"))
                            .or_else(|| f64_value(f.get("minNotional")))
                            .unwrap_or(0.0);
                    }
                    _ => {}
                }
            }
        }
        Ok(filters)
    }

    /// 查询交易对精度 / 数量 / 名义价值规则（带 10 分钟内存缓存；缓存过期可重试拉取）。
    pub async fn exchange_filters(&self, symbol: &str) -> Result<OrderFilters, ExchangeError> {
        let now = Self::now_ms() as i64 / 1000;
        {
            let cache = filter_cache().lock().unwrap();
            if let Some((ts, filters)) = cache.get(symbol) {
                if now - ts < Self::FILTER_TTL_SECS {
                    return Ok(filters.clone());
                }
            }
        }
        let value = self.public_get("/fapi/v1/exchangeInfo").await?;
        let filters = Self::parse_filters(symbol, &value)?;
        filter_cache()
            .lock()
            .unwrap()
            .insert(symbol.to_string(), (now, filters.clone()));
        Ok(filters)
    }

    /// 历史记录条数：缺省 100，下限 1，上限 1000（Binance `allOrders`/`userTrades` 口径）。
    pub fn clamp_limit(limit: Option<u32>) -> u32 {
        match limit {
            None => 100,
            Some(n) => n.clamp(1, 1000),
        }
    }

    /// 历史分页请求参数（纯函数，便于离线断言 startTime / endTime / fromId）。
    fn history_params(
        symbol: &str,
        q: &HistoryQuery,
        anchor: Option<String>,
    ) -> Vec<(String, String)> {
        let mut params = vec![
            ("symbol".to_string(), symbol.to_string()),
            ("limit".to_string(), q.limit.to_string()),
        ];
        if let Some(s) = q.start_ms {
            params.push(("startTime".to_string(), s.to_string()));
        }
        if let Some(e) = q.end_ms {
            params.push(("endTime".to_string(), e.to_string()));
        }
        if let Some(a) = anchor {
            params.push(("fromId".to_string(), a));
        }
        params
    }

    /// 按客户端单号反查的请求参数（纯函数，便于离线断言 symbol / clientOrderId）。
    fn find_params(symbol: &str, cid: &str) -> Vec<(String, String)> {
        vec![
            ("symbol".to_string(), symbol.to_string()),
            ("clientOrderId".to_string(), cid.to_string()),
        ]
    }

    /// 杠杆倍数纯校验：1..=125（交易所还会按交易对/名义价值进一步限制，错误原样上抛）。
    pub fn validate_leverage(leverage: u32) -> Result<(), ExchangeError> {
        if !(1..=125).contains(&leverage) {
            return Err(ExchangeError::Invalid("杠杆倍数需在 1..=125 之间".into()));
        }
        Ok(())
    }

    /// 保证金模式纯校验：`ISOLATED`（逐仓）/`CROSSED`（全仓）。
    pub fn validate_margin_type(margin_type: &str) -> Result<&'static str, ExchangeError> {
        match margin_type.trim().to_uppercase().as_str() {
            "ISOLATED" => Ok("ISOLATED"),
            "CROSSED" => Ok("CROSSED"),
            _ => Err(ExchangeError::Invalid(
                "margin_type 仅支持 ISOLATED（逐仓）/CROSSED（全仓）".into(),
            )),
        }
    }

    /// 对查询串做 HMAC-SHA256 签名（小写 hex），与现货签名口径一致。
    fn sign(&self, query: &str) -> String {
        hex_lower(hmac_sha256(self.cfg.secret.as_bytes(), query.as_bytes()).as_slice())
    }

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

    /// Binance USD-M 条件单请求参数（纯函数，离线断言字段名、字符串化与互斥口径）。
    pub fn binance_trigger_body(req: &TriggerOrderReq) -> Vec<(String, String)> {
        let mut params = vec![
            ("symbol".to_string(), req.symbol.clone()),
            ("side".to_string(), req.side.clone()),
            ("positionSide".to_string(), req.position_side.clone()),
            ("type".to_string(), req.kind.binance_type().to_string()),
            ("stopPrice".to_string(), format!("{}", req.trigger_price)),
        ];
        // closePosition=true 的全仓平仓单由交易所按整仓处理；不再发送 reduceOnly / quantity。
        if req.close_position {
            params.push(("closePosition".to_string(), "true".to_string()));
        } else {
            params.push((
                "reduceOnly".to_string(),
                if req.reduce_only { "true" } else { "false" }.to_string(),
            ));
            params.push(("quantity".to_string(), format!("{}", req.qty)));
        }
        if let Some(lp) = req.limit_price {
            params.push(("price".to_string(), format!("{lp}")));
        }
        if let Some(id) = &req.client_order_id {
            params.push(("newClientOrderId".to_string(), id.clone()));
        }
        params
    }

    /// 预留下单参数校验（纯同步，便于离线单测覆盖通过/失败各一例）。
    ///
    /// 仅做基础合法性与方向一致性检查；杠杆、保证金模式、名义价值风控等
    /// 需下一轮结合用户确认与风控层接入。
    fn validate_order(
        side: &str,
        position_side: &str,
        qty: f64,
        price: f64,
        reduce_only: bool,
    ) -> Result<(), ExchangeError> {
        let side = side.to_uppercase();
        let position_side = position_side.to_uppercase();
        if qty <= 0.0 {
            return Err(ExchangeError::Invalid("数量必须为正数".into()));
        }
        if price <= 0.0 {
            return Err(ExchangeError::Invalid("限价价格必须为正数".into()));
        }
        if side != "BUY" && side != "SELL" {
            return Err(ExchangeError::Invalid("side 仅支持 BUY/SELL".into()));
        }
        if position_side != "BOTH" && position_side != "LONG" && position_side != "SHORT" {
            return Err(ExchangeError::Invalid(
                "position_side 仅支持 BOTH/LONG/SHORT".into(),
            ));
        }
        // Binance 保守口径：双向持仓（LONG/SHORT）下 reduce-only 与 positionSide 同时
        // 传入容易被交易所拒绝；本轮要求 reduce-only 仅用于单向持仓（BOTH），其余组合
        // 直接拒绝、不发请求；双向平仓请使用对应方向的普通平仓单。
        if reduce_only && position_side != "BOTH" {
            return Err(ExchangeError::Invalid(
                "双向持仓（LONG/SHORT）下不允许同时设置 reduce-only；请使用对应方向的普通平仓单，或将持仓方向设为 BOTH（单向持仓）。".into(),
            ));
        }
        Ok(())
    }

    /// 预留：下限价合约单。本轮不被 Web 路由调用，仅完成参数构造与校验。
    ///
    /// `position_side` ∈ `BOTH`（单向持仓）/`LONG`/`SHORT`（双向持仓）；
    /// `reduce_only` 标记是否为平仓单；`client_order_id` 为可选幂等键（`newClientOrderId`）。
    /// 真实提交仍需 `allow_trading = true`。
    pub async fn place_futures_order(
        &self,
        symbol: &str,
        side: &str,
        position_side: &str,
        qty: f64,
        price: f64,
        reduce_only: bool,
        client_order_id: Option<&str>,
    ) -> Result<FuturesOrderReceipt, ExchangeError> {
        if !self.cfg.allow_trading {
            return Err(ExchangeError::Invalid(
                "真实合约下单未启用：需显式 allow_trading 并通过风控/二次确认".into(),
            ));
        }
        Self::validate_order(side, position_side, qty, price, reduce_only)?;
        let cid = match client_order_id {
            Some(id) => {
                validate_client_order_id(id, 36).map_err(ExchangeError::Invalid)?;
                Some(id.to_string())
            }
            None => None,
        };

        let side = side.to_uppercase();
        let position_side = position_side.to_uppercase();
        let mut params = vec![
            ("symbol".to_string(), symbol.to_string()),
            ("side".to_string(), side.clone()),
            ("positionSide".to_string(), position_side.clone()),
            ("type".to_string(), "LIMIT".to_string()),
            ("timeInForce".to_string(), "GTC".to_string()),
            ("quantity".to_string(), format!("{qty}")),
            ("price".to_string(), format!("{price}")),
            (
                "reduceOnly".to_string(),
                if reduce_only { "true" } else { "false" }.to_string(),
            ),
        ];
        if let Some(id) = &cid {
            params.push(("newClientOrderId".to_string(), id.clone()));
        }
        let value = self
            .signed_request(reqwest::Method::POST, "/fapi/v1/order", params)
            .await?;

        Ok(FuturesOrderReceipt {
            order_id: value
                .get("orderId")
                .map(de::id_value_to_string)
                .unwrap_or_default(),
            symbol: value
                .get("symbol")
                .and_then(|v| v.as_str())
                .unwrap_or(symbol)
                .to_string(),
            side: value
                .get("side")
                .and_then(|v| v.as_str())
                .unwrap_or(&side)
                .to_string(),
            position_side: value
                .get("positionSide")
                .and_then(|v| v.as_str())
                .unwrap_or(&position_side)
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

    /// 只读查询当前持仓模式：`true` = 双向（对冲），`false` = 单向。
    pub async fn position_mode(&self) -> Result<bool, ExchangeError> {
        let value = self
            .signed_request(reqwest::Method::GET, "/fapi/v1/positionSide/dual", vec![])
            .await?;
        let dual = match value.get("dualSidePosition") {
            Some(Value::Bool(b)) => *b,
            Some(Value::String(s)) => s.eq_ignore_ascii_case("true"),
            _ => false,
        };
        Ok(dual)
    }

    /// 修改指定交易对杠杆。账户级写操作，需 `allow_trading=true` 与前端二次确认。
    pub async fn change_leverage(
        &self,
        symbol: &str,
        leverage: u32,
    ) -> Result<FuturesLeverageResult, ExchangeError> {
        if !self.cfg.allow_trading {
            return Err(ExchangeError::Invalid(
                "真实合约设置未启用：需显式 allow_trading 并通过二次确认".into(),
            ));
        }
        Self::validate_leverage(leverage)?;
        let params = vec![
            ("symbol".to_string(), symbol.to_string()),
            ("leverage".to_string(), leverage.to_string()),
        ];
        let value = self
            .signed_request(reqwest::Method::POST, "/fapi/v1/leverage", params)
            .await?;
        let max_notional_value = value
            .get("maxNotionalValue")
            .and_then(|v| v.as_str())
            .and_then(|s| s.parse().ok())
            .or_else(|| value.get("maxNotionalValue").and_then(|v| v.as_f64()));
        Ok(FuturesLeverageResult {
            symbol: value
                .get("symbol")
                .and_then(|v| v.as_str())
                .unwrap_or(symbol)
                .to_string(),
            leverage: value
                .get("leverage")
                .and_then(|v| v.as_u64())
                .unwrap_or(leverage as u64) as u32,
            max_notional_value,
        })
    }

    /// 修改指定交易对保证金模式（逐仓/全仓）。有持仓或挂单时交易所会拒绝，错误原样上抛。
    pub async fn change_margin_type(
        &self,
        symbol: &str,
        margin_type: &str,
    ) -> Result<(), ExchangeError> {
        if !self.cfg.allow_trading {
            return Err(ExchangeError::Invalid(
                "真实合约设置未启用：需显式 allow_trading 并通过二次确认".into(),
            ));
        }
        let mt = Self::validate_margin_type(margin_type)?;
        let params = vec![
            ("symbol".to_string(), symbol.to_string()),
            ("marginType".to_string(), mt.to_string()),
        ];
        self.signed_request(reqwest::Method::POST, "/fapi/v1/marginType", params)
            .await?;
        Ok(())
    }

    /// 切换全局持仓模式（单向/双向）。有持仓或挂单时交易所会拒绝，错误原样上抛。
    pub async fn change_position_mode(&self, dual_side: bool) -> Result<(), ExchangeError> {
        if !self.cfg.allow_trading {
            return Err(ExchangeError::Invalid(
                "真实合约设置未启用：需显式 allow_trading 并通过二次确认".into(),
            ));
        }
        let params = vec![(
            "dualSidePosition".to_string(),
            if dual_side { "true" } else { "false" }.to_string(),
        )];
        self.signed_request(reqwest::Method::POST, "/fapi/v1/positionSide/dual", params)
            .await?;
        Ok(())
    }

    /// 解析 `/fapi/v1/income` 返回的 REALIZED_PNL 条目为 `(time_ms, income)`。
    ///
    /// 查询参数已按 `incomeType=REALIZED_PNL` 过滤；此处再防御性跳过手续费 / 资金费等其它类型。
    fn parse_income(arr: &[Value]) -> Result<Vec<(u64, f64)>, ExchangeError> {
        let mut entries = Vec::with_capacity(arr.len());
        for item in arr {
            if let Some(typ) = item.get("incomeType").and_then(|v| v.as_str()) {
                if typ != "REALIZED_PNL" {
                    continue;
                }
            }
            let time = match item.get("time") {
                Some(Value::Number(n)) => n.as_u64().unwrap_or(0),
                Some(Value::String(s)) => s.parse().unwrap_or(0),
                _ => 0,
            };
            let income = f64_value(item.get("income")).ok_or_else(|| {
                ExchangeError::Invalid("Binance income 条目缺少可解析的 income 字段".into())
            })?;
            entries.push((time, income));
        }
        Ok(entries)
    }
}

impl FuturesTrading for BinanceFutures {
    async fn futures_account(&self) -> Result<FuturesAccount, ExchangeError> {
        let value = self
            .signed_request(reqwest::Method::GET, "/fapi/v2/account", vec![])
            .await?;
        let account: FuturesAccount = serde_json::from_value(value)?;
        Ok(account)
    }

    async fn positions(&self) -> Result<Vec<PositionRisk>, ExchangeError> {
        let value = self
            .signed_request(reqwest::Method::GET, "/fapi/v1/positionRisk", vec![])
            .await?;
        let positions: Vec<PositionRisk> = serde_json::from_value(value)?;
        Ok(positions)
    }

    async fn open_orders(&self) -> Result<Vec<FuturesOrder>, ExchangeError> {
        let value = self
            .signed_request(reqwest::Method::GET, "/fapi/v1/openOrders", vec![])
            .await?;
        let orders: Vec<FuturesOrder> = serde_json::from_value(value)?;
        Ok(orders)
    }

    async fn find_order_by_client_id(
        &self,
        symbol: &str,
        cid: &str,
    ) -> Result<Option<FuturesOrder>, ExchangeError> {
        let params = Self::find_params(symbol, cid);
        match self
            .signed_request(reqwest::Method::GET, "/fapi/v1/order", params)
            .await
        {
            Ok(value) => Ok(Some(serde_json::from_value::<FuturesOrder>(value)?)),
            // -2013：订单不存在；其它错误（鉴权 / 网络 / 限流）不得据此判定订单缺失。
            Err(ExchangeError::Api { code, msg })
                if code == -2013 || msg.contains("Order does not exist") =>
            {
                Ok(None)
            }
            Err(e) => Err(e),
        }
    }

    async fn order_history_page(
        &self,
        query: &HistoryQuery,
    ) -> Result<HistoryPage<FuturesOrder>, ExchangeError> {
        let symbol = query.symbol.clone().unwrap_or_default();
        let mut anchor: Option<String> = None;
        if let Some(c) = &query.cursor {
            let payload = decode_cursor(c)?;
            anchor = payload
                .get("anchor")
                .and_then(|v| v.as_str())
                .map(String::from);
        }
        let params = Self::history_params(&symbol, query, anchor);
        let value = self
            .signed_request(reqwest::Method::GET, "/fapi/v1/allOrders", params)
            .await?;
        let items: Vec<FuturesOrder> = serde_json::from_value(value)?;
        let has_more = items.len() == query.limit;
        let next_cursor = match items.last() {
            Some(last) if has_more => Some(encode_cursor(&json!({
                "ex": "binance",
                "anchor": last.order_id,
            }))),
            _ => None,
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
        let mut anchor: Option<String> = None;
        if let Some(c) = &query.cursor {
            let payload = decode_cursor(c)?;
            anchor = payload
                .get("anchor")
                .and_then(|v| v.as_str())
                .map(String::from);
        }
        let params = Self::history_params(&symbol, query, anchor);
        let value = self
            .signed_request(reqwest::Method::GET, "/fapi/v1/userTrades", params)
            .await?;
        let items: Vec<FuturesTrade> = serde_json::from_value(value)?;
        let has_more = items.len() == query.limit;
        let next_cursor = match items.last() {
            Some(last) if has_more => Some(encode_cursor(&json!({
                "ex": "binance",
                "anchor": last.id,
            }))),
            _ => None,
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
        let params = vec![
            ("symbol".to_string(), symbol.to_string()),
            ("orderId".to_string(), order_id.to_string()),
        ];
        self.signed_request(reqwest::Method::DELETE, "/fapi/v1/order", params)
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
        position_side: Option<&str>,
        client_order_id: Option<&str>,
    ) -> Result<FuturesOrderReceipt, ExchangeError> {
        let ps = position_side.unwrap_or("BOTH");
        self.place_futures_order(symbol, side, ps, qty, price, reduce_only, client_order_id)
            .await
    }

    async fn place_trigger_order(
        &self,
        req: &TriggerOrderReq,
    ) -> Result<FuturesOrderReceipt, ExchangeError> {
        if !self.cfg.allow_trading {
            return Err(ExchangeError::Invalid(
                "真实合约条件单未启用：需显式 allow_trading 并通过风控/二次确认".into(),
            ));
        }
        validate_trigger_req(req, None)?;
        if let Some(id) = req.client_order_id.as_deref() {
            validate_client_order_id(id, 36).map_err(ExchangeError::Invalid)?;
        }
        let params = Self::binance_trigger_body(req);
        let value = self
            .signed_request(reqwest::Method::POST, "/fapi/v1/order", params)
            .await?;
        Ok(FuturesOrderReceipt {
            order_id: value
                .get("orderId")
                .map(de::id_value_to_string)
                .unwrap_or_default(),
            symbol: value
                .get("symbol")
                .and_then(|v| v.as_str())
                .unwrap_or(&req.symbol)
                .to_string(),
            side: value
                .get("side")
                .and_then(|v| v.as_str())
                .unwrap_or(&req.side)
                .to_string(),
            position_side: value
                .get("positionSide")
                .and_then(|v| v.as_str())
                .unwrap_or(&req.position_side)
                .to_string(),
            price: Some(req.trigger_price),
            qty: req.qty,
            status: value
                .get("status")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
        })
    }

    async fn realized_pnl_today(&self, now_ms: u64) -> Result<f64, ExchangeError> {
        let start_ms = utc_day_start_ms(now_ms);
        let params = vec![
            ("incomeType".to_string(), "REALIZED_PNL".to_string()),
            ("startTime".to_string(), start_ms.to_string()),
            ("endTime".to_string(), now_ms.to_string()),
        ];
        let value = self
            .signed_request(reqwest::Method::GET, "/fapi/v1/income", params)
            .await?;
        let arr = value
            .as_array()
            .ok_or_else(|| ExchangeError::Invalid("Binance income 响应不是数组".into()))?;
        let entries = Self::parse_income(arr)?;
        Ok(sum_realized_pnl(&entries, start_ms, now_ms))
    }
}

/// 宽松数值/布尔反序列化：Binance 部分字段返回字符串数字，`reduceOnly` 也可能是
/// 布尔或 `"true"/"false"` 字符串；此处统一归一化，避免直接 f64/bool 反序列化失败。
mod de {
    use serde::Deserialize;
    use serde::Deserializer;
    use serde_json::Value;

    pub fn f64_loose<'de, D: Deserializer<'de>>(d: D) -> Result<f64, D::Error> {
        let v = Value::deserialize(d)?;
        match v {
            Value::Number(n) => n
                .as_f64()
                .ok_or_else(|| serde::de::Error::custom("数字无法解析为 f64")),
            Value::String(s) => s
                .trim()
                .parse::<f64>()
                .map_err(|e| serde::de::Error::custom(e.to_string())),
            Value::Null => Ok(0.0),
            other => Err(serde::de::Error::custom(format!(
                "不支持的数值字段: {other:?}"
            ))),
        }
    }

    /// 宽松订单/成交号：Binance 返回数字、Gate 返回字符串；统一归一化为 `String`。
    pub fn id_loose<'de, D: Deserializer<'de>>(d: D) -> Result<String, D::Error> {
        let v = Value::deserialize(d)?;
        Ok(match v {
            Value::String(s) => s,
            Value::Number(n) => n.to_string(),
            Value::Null => String::new(),
            other => other.to_string(),
        })
    }

    /// 从已解析的 JSON 值提取订单号字符串（数字/字符串/空）。
    pub fn id_value_to_string(v: &Value) -> String {
        match v {
            Value::String(s) => s.clone(),
            Value::Number(n) => n.to_string(),
            Value::Null => String::new(),
            other => other.to_string(),
        }
    }

    /// 可选宽松数值：缺失或 `null` → `None`；数字/字符串数字 → `Some(f64)`。
    pub fn f64_loose_opt<'de, D: Deserializer<'de>>(d: D) -> Result<Option<f64>, D::Error> {
        let v = Value::deserialize(d)?;
        match v {
            Value::Null => Ok(None),
            Value::Number(n) => Ok(n.as_f64()),
            Value::String(s) => Ok(s.trim().parse::<f64>().ok()),
            other => Err(serde::de::Error::custom(format!(
                "不支持的可选数值字段: {other:?}"
            ))),
        }
    }

    pub fn bool_loose<'de, D: Deserializer<'de>>(d: D) -> Result<bool, D::Error> {
        let v = Value::deserialize(d)?;
        match v {
            Value::Bool(b) => Ok(b),
            Value::String(s) => Ok(s.eq_ignore_ascii_case("true")),
            Value::Number(n) => Ok(n.as_i64().map(|x| x != 0).unwrap_or(false)),
            Value::Null => Ok(false),
            other => Err(serde::de::Error::custom(format!(
                "不支持的布尔字段: {other:?}"
            ))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::trigger::TriggerKind;

    fn test_client(allow: bool) -> BinanceFutures {
        BinanceFutures::new(PrivateConfig {
            api_key: "k".into(),
            secret: "secret".into(),
            passphrase: String::new(),
            base_url: "https://example.invalid".into(),
            recv_window_ms: 5000,
            allow_trading: allow,
        })
    }

    fn rt() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
    }

    #[test]
    fn account_deserializes_string_numbers() {
        let raw = r#"{
            "totalWalletBalance": "1234.56",
            "totalUnrealizedProfit": "-12.34",
            "totalMarginBalance": "1222.22",
            "availableBalance": "500.00",
            "totalInitialMargin": "722.22",
            "totalMaintMargin": "30.00",
            "canDeposit": true,
            "canWithdraw": true
        }"#;
        let acc: FuturesAccount = serde_json::from_str(raw).unwrap();
        assert_eq!(acc.total_wallet_balance, 1234.56);
        assert_eq!(acc.total_unrealized_profit, -12.34);
        assert_eq!(acc.total_margin_balance, 1222.22);
        assert_eq!(acc.available_balance, 500.0);
        assert_eq!(acc.total_initial_margin, 722.22);
        assert_eq!(acc.total_maint_margin, 30.0);
        assert!(acc.can_deposit && acc.can_withdraw);
    }

    #[test]
    fn positions_deserialize_string_numbers() {
        let raw = r#"[{
            "symbol": "BTCUSDT",
            "positionAmt": "0.5",
            "entryPrice": "60000",
            "markPrice": "60100",
            "unRealizedProfit": "50.0",
            "leverage": "10",
            "marginType": "cross",
            "positionSide": "LONG",
            "liquidationPrice": "55000"
        }, {
            "symbol": "ETHUSDT",
            "positionAmt": "-2",
            "entryPrice": "3000",
            "markPrice": "2980",
            "unRealizedProfit": "40.0",
            "leverage": 5,
            "marginType": "isolated",
            "positionSide": "SHORT",
            "liquidationPrice": "3300"
        }]"#;
        let rows: Vec<PositionRisk> = serde_json::from_str(raw).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].symbol, "BTCUSDT");
        assert_eq!(rows[0].position_amt, 0.5);
        assert_eq!(rows[0].leverage, 10.0);
        assert_eq!(rows[1].position_amt, -2.0);
        assert_eq!(rows[1].leverage, 5.0);
        assert_eq!(rows[1].position_side, "SHORT");
    }

    #[test]
    fn open_orders_deserialize_reduce_only_string_and_bool() {
        let raw = r#"[{
            "orderId": 123456789,
            "symbol": "BTCUSDT",
            "side": "BUY",
            "positionSide": "LONG",
            "price": "60000.0",
            "origQty": "0.1",
            "executedQty": "0.0",
            "status": "NEW",
            "type": "LIMIT",
            "reduceOnly": "false",
            "time": 1700000000000
        }, {
            "orderId": 987654321,
            "symbol": "ETHUSDT",
            "side": "SELL",
            "positionSide": "SHORT",
            "price": "2980",
            "origQty": "1.5",
            "executedQty": "0.4",
            "status": "PARTIALLY_FILLED",
            "type": "LIMIT",
            "reduceOnly": true,
            "time": 1700000001000
        }]"#;
        let orders: Vec<FuturesOrder> = serde_json::from_str(raw).unwrap();
        assert_eq!(orders.len(), 2);
        assert!(!orders[0].reduce_only);
        assert!(orders[1].reduce_only);
        assert_eq!(orders[0].order_id, "123456789");
        assert_eq!(orders[1].executed_qty, 0.4);
        assert_eq!(orders[1].order_type, "LIMIT");
    }

    #[test]
    fn account_extra_fields_and_missing_defaults() {
        let raw = r#"{
            "totalWalletBalance": "1234.56",
            "totalUnrealizedProfit": "-12.34",
            "totalMarginBalance": "1222.22",
            "availableBalance": "500.00",
            "totalInitialMargin": "722.22",
            "totalMaintMargin": "30.00",
            "totalPositionInitialMargin": "400.50",
            "totalOpenOrderInitialMargin": "121.72",
            "maxWithdrawAmount": "490.10",
            "totalCrossWalletMargin": "88.88",
            "canDeposit": true,
            "canWithdraw": true
        }"#;
        let acc: FuturesAccount = serde_json::from_str(raw).unwrap();
        assert_eq!(acc.total_position_initial_margin, 400.50);
        assert_eq!(acc.total_open_order_initial_margin, 121.72);
        assert_eq!(acc.max_withdraw_amount, 490.10);
        assert_eq!(acc.total_cross_wallet_margin, Some(88.88));

        // 新字段全部缺失时使用默认值，不反序列化失败。
        let bare: FuturesAccount = serde_json::from_str(
            r#"{"totalWalletBalance":"1","totalUnrealizedProfit":"0","totalMarginBalance":"1",
            "availableBalance":"1","totalInitialMargin":"1","totalMaintMargin":"0",
            "canDeposit":true,"canWithdraw":true}"#,
        )
        .unwrap();
        assert_eq!(bare.total_position_initial_margin, 0.0);
        assert_eq!(bare.total_open_order_initial_margin, 0.0);
        assert_eq!(bare.max_withdraw_amount, 0.0);
        assert_eq!(bare.total_cross_wallet_margin, None);
    }

    #[test]
    fn position_extra_fields_and_missing_defaults() {
        let raw = r#"[{
            "symbol": "BTCUSDT",
            "positionAmt": "0.5",
            "entryPrice": "60000",
            "markPrice": "60100",
            "unRealizedProfit": "50.0",
            "leverage": "10",
            "marginType": "isolated",
            "positionSide": "LONG",
            "liquidationPrice": "55000",
            "notional": "30050.0",
            "isolatedMargin": "300.50",
            "isolatedWallet": "300.50",
            "updateTime": 1700000000000
        }]"#;
        let rows: Vec<PositionRisk> = serde_json::from_str(raw).unwrap();
        assert_eq!(rows[0].notional, 30050.0);
        assert_eq!(rows[0].isolated_margin, 300.50);
        assert_eq!(rows[0].isolated_wallet, Some(300.50));
        assert_eq!(rows[0].update_time, Some(1700000000000));

        let bare: Vec<PositionRisk> = serde_json::from_str(
            r#"[{"symbol":"ETHUSDT","positionAmt":"-2","entryPrice":"3000","markPrice":"2980",
            "unRealizedProfit":"40.0","leverage":5,"marginType":"cross","positionSide":"SHORT",
            "liquidationPrice":"3300"}]"#,
        )
        .unwrap();
        assert_eq!(bare[0].notional, 0.0);
        assert_eq!(bare[0].isolated_margin, 0.0);
        assert_eq!(bare[0].isolated_wallet, None);
        assert_eq!(bare[0].update_time, None);
    }

    #[test]
    fn order_extra_fields_and_missing_defaults() {
        let raw = r#"[{
            "orderId": 123456789,
            "symbol": "BTCUSDT",
            "side": "BUY",
            "positionSide": "LONG",
            "price": "60000.0",
            "origQty": "0.1",
            "executedQty": "0.0",
            "status": "NEW",
            "type": "LIMIT",
            "reduceOnly": "false",
            "time": 1700000000000,
            "clientOrderId": "my-client-1",
            "avgPrice": "59999.5",
            "stopPrice": "0",
            "closePosition": false,
            "updateTime": 1700000000500
        }]"#;
        let orders: Vec<FuturesOrder> = serde_json::from_str(raw).unwrap();
        assert_eq!(orders[0].client_order_id, "my-client-1");
        assert_eq!(orders[0].avg_price, 59999.5);
        assert_eq!(orders[0].stop_price, 0.0);
        assert!(!orders[0].close_position);
        assert_eq!(orders[0].update_time, 1700000000500);

        let bare: Vec<FuturesOrder> = serde_json::from_str(
            r#"[{"orderId":1,"symbol":"ETHUSDT","side":"SELL","positionSide":"SHORT",
            "price":"2980","origQty":"1.5","executedQty":"0.4","status":"PARTIALLY_FILLED",
            "type":"LIMIT","reduceOnly":true,"time":1700000001000}]"#,
        )
        .unwrap();
        assert_eq!(bare[0].client_order_id, "");
        assert_eq!(bare[0].avg_price, 0.0);
        assert_eq!(bare[0].stop_price, 0.0);
        assert!(!bare[0].close_position);
        assert_eq!(bare[0].update_time, 0);
    }

    #[test]
    fn trades_deserialize_realized_pnl_and_commission() {
        let raw = r#"[{
            "id": 777001,
            "orderId": 123456789,
            "symbol": "BTCUSDT",
            "side": "BUY",
            "price": "60000.0",
            "qty": "0.1",
            "realizedPnl": "12.50",
            "commission": "0.00012",
            "commissionAsset": "USDT",
            "time": 1700000002000,
            "positionSide": "LONG"
        }, {
            "id": 777002,
            "orderId": 123456790,
            "symbol": "ETHUSDT",
            "side": "SELL",
            "price": 2980,
            "qty": 1.5,
            "realizedPnl": "-3.20",
            "commission": 0.0021,
            "commissionAsset": "BNB",
            "time": 1700000003000
        }]"#;
        let trades: Vec<FuturesTrade> = serde_json::from_str(raw).unwrap();
        assert_eq!(trades.len(), 2);
        assert_eq!(trades[0].id, "777001");
        assert_eq!(trades[0].order_id, "123456789");
        assert_eq!(trades[0].realized_pnl, 12.50);
        assert_eq!(trades[0].commission, 0.00012);
        assert_eq!(trades[0].commission_asset, "USDT");
        assert_eq!(trades[0].position_side, "LONG");
        assert_eq!(trades[1].realized_pnl, -3.20);
        assert_eq!(trades[1].commission_asset, "BNB");
        assert_eq!(trades[1].position_side, "");
    }

    #[test]
    fn history_limit_is_clamped() {
        assert_eq!(BinanceFutures::clamp_limit(None), 100);
        assert_eq!(BinanceFutures::clamp_limit(Some(0)), 1);
        assert_eq!(BinanceFutures::clamp_limit(Some(50)), 50);
        assert_eq!(BinanceFutures::clamp_limit(Some(5000)), 1000);
    }

    #[test]
    fn signature_is_lowercase_hex_and_stable() {
        let c = test_client(false);
        let q = "symbol=BTCUSDT&timestamp=1700000000000&recvWindow=5000";
        let s1 = c.sign(q);
        let s2 = c.sign(q);
        assert_eq!(s1, s2);
        assert_eq!(s1.len(), 64);
        assert!(s1.chars().all(|ch| ch.is_ascii_hexdigit()));
        assert_eq!(
            s1,
            hex_lower(hmac_sha256(b"secret", q.as_bytes()).as_slice())
        );
    }

    #[test]
    fn trading_disabled_blocks_cancel_and_place() {
        let c = test_client(false);
        let rt = rt();
        let err = rt
            .block_on(c.cancel_futures_order("BTCUSDT", "1"))
            .unwrap_err();
        assert!(matches!(err, ExchangeError::Invalid(_)));
        let err = rt
            .block_on(c.place_futures_order("BTCUSDT", "BUY", "LONG", 0.1, 60000.0, false, None))
            .unwrap_err();
        assert!(matches!(err, ExchangeError::Invalid(_)));
    }

    #[test]
    fn order_validation_accepts_valid_params() {
        assert!(BinanceFutures::validate_order("BUY", "LONG", 0.1, 60000.0, false).is_ok());
        assert!(BinanceFutures::validate_order("SELL", "LONG", 0.1, 60000.0, false).is_ok());
        assert!(BinanceFutures::validate_order("BUY", "SHORT", 0.1, 3000.0, false).is_ok());
        assert!(BinanceFutures::validate_order("SELL", "BOTH", 1.0, 3000.0, false).is_ok());
        // 单向持仓（BOTH）下 reduce-only 允许。
        assert!(BinanceFutures::validate_order("SELL", "BOTH", 0.1, 60000.0, true).is_ok());
    }

    #[test]
    fn order_validation_rejects_bad_params() {
        // 数量非正
        assert!(matches!(
            BinanceFutures::validate_order("BUY", "LONG", 0.0, 60000.0, false),
            Err(ExchangeError::Invalid(_))
        ));
        // 价格非正
        assert!(matches!(
            BinanceFutures::validate_order("BUY", "LONG", 0.1, 0.0, false),
            Err(ExchangeError::Invalid(_))
        ));
        // 非法 side
        assert!(matches!(
            BinanceFutures::validate_order("LONG", "LONG", 0.1, 60000.0, false),
            Err(ExchangeError::Invalid(_))
        ));
        // 非法 position_side
        assert!(matches!(
            BinanceFutures::validate_order("BUY", "CROSS", 0.1, 60000.0, false),
            Err(ExchangeError::Invalid(_))
        ));
        // 双向持仓 + reduce-only 冲突（无论方向是否相反，本轮一律拒绝）。
        assert!(matches!(
            BinanceFutures::validate_order("SELL", "LONG", 0.1, 60000.0, true),
            Err(ExchangeError::Invalid(_))
        ));
        assert!(matches!(
            BinanceFutures::validate_order("BUY", "SHORT", 0.1, 3000.0, true),
            Err(ExchangeError::Invalid(_))
        ));
        assert!(matches!(
            BinanceFutures::validate_order("BUY", "LONG", 0.1, 60000.0, true),
            Err(ExchangeError::Invalid(_))
        ));
    }

    #[test]
    fn leverage_validation_bounds() {
        assert!(BinanceFutures::validate_leverage(1).is_ok());
        assert!(BinanceFutures::validate_leverage(125).is_ok());
        assert!(matches!(
            BinanceFutures::validate_leverage(0),
            Err(ExchangeError::Invalid(_))
        ));
        assert!(matches!(
            BinanceFutures::validate_leverage(126),
            Err(ExchangeError::Invalid(_))
        ));
    }

    #[test]
    fn margin_type_validation_normalizes_case() {
        assert_eq!(
            BinanceFutures::validate_margin_type("ISOLATED").unwrap(),
            "ISOLATED"
        );
        assert_eq!(
            BinanceFutures::validate_margin_type("crossed").unwrap(),
            "CROSSED"
        );
        assert_eq!(
            BinanceFutures::validate_margin_type(" isolated ").unwrap(),
            "ISOLATED"
        );
        assert!(matches!(
            BinanceFutures::validate_margin_type("CROSS"),
            Err(ExchangeError::Invalid(_))
        ));
        assert!(matches!(
            BinanceFutures::validate_margin_type(""),
            Err(ExchangeError::Invalid(_))
        ));
    }

    #[test]
    fn order_and_trade_ids_are_strings() {
        let raw = r#"{
            "orderId": 123456789,
            "symbol": "BTCUSDT",
            "side": "BUY",
            "positionSide": "LONG",
            "price": "60000",
            "origQty": "0.1",
            "executedQty": "0.0",
            "status": "NEW",
            "type": "LIMIT",
            "reduceOnly": false,
            "time": 1700000000000
        }"#;
        let order: FuturesOrder = serde_json::from_str(raw).unwrap();
        assert_eq!(order.order_id, "123456789");

        let trade_raw = r#"{
            "id": "777001",
            "orderId": 123456789,
            "symbol": "BTCUSDT",
            "side": "BUY",
            "price": "60000",
            "qty": "0.1",
            "realizedPnl": "0",
            "commission": "0.0001",
            "commissionAsset": "USDT",
            "time": 1700000001000
        }"#;
        let trade: FuturesTrade = serde_json::from_str(trade_raw).unwrap();
        assert_eq!(trade.id, "777001");
        assert_eq!(trade.order_id, "123456789");
    }

    #[test]
    fn utc_day_start_ms_midnight_boundary() {
        let day = 86_400_000u64;
        assert_eq!(utc_day_start_ms(0), 0);
        assert_eq!(utc_day_start_ms(day), day);
        assert_eq!(utc_day_start_ms(day - 1), 0);
        let now = 1_700_000_000_000u64;
        assert_eq!(utc_day_start_ms(now), now - now % day);
    }

    #[test]
    fn time_window_inclusive_bounds() {
        let start = 1_700_000_000_000u64;
        let end = start + 1_000;
        assert!(in_time_window(start, Some(start), Some(end)));
        assert!(in_time_window(end, Some(start), Some(end)));
        assert!(!in_time_window(start - 1, Some(start), Some(end)));
        assert!(!in_time_window(end + 1, Some(start), Some(end)));
        // 缺省边界不限制。
        assert!(in_time_window(0, None, Some(10)));
        assert!(in_time_window(9_999_999_999_999, Some(0), None));
    }

    #[test]
    fn history_limit_clamped() {
        assert_eq!(HistoryQuery::clamp_history_limit(None), 50);
        assert_eq!(HistoryQuery::clamp_history_limit(Some(0)), 1);
        assert_eq!(HistoryQuery::clamp_history_limit(Some(1000)), 100);
        assert_eq!(HistoryQuery::clamp_history_limit(Some(33)), 33);
    }

    #[test]
    fn parse_history_time_ms_formats() {
        assert_eq!(parse_history_time_ms("").unwrap(), None);
        assert_eq!(
            parse_history_time_ms("1700000000000").unwrap(),
            Some(1_700_000_000_000)
        );
        let ms = parse_history_time_ms("2023-11-14T22:13:20")
            .unwrap()
            .unwrap();
        assert_eq!(ms, 1_700_000_000_000);
        assert!(parse_history_time_ms("not-a-time").is_err());
    }

    #[test]
    fn cursor_roundtrip_and_invalid() {
        let payload = json!({"ex": "binance", "anchor": "12345"});
        let cursor = encode_cursor(&payload);
        let decoded = decode_cursor(&cursor).unwrap();
        assert_eq!(decoded, payload);
        // 非 Base64 字符 → 报错。
        assert!(decode_cursor("!!!not-base64!!!").is_err());
        // 损坏的编码串无法还原 JSON → 报错。
        let bad = encode_cursor(&json!({"x": 1}));
        let tampered = &bad[..bad.len().saturating_sub(1)];
        assert!(decode_cursor(tampered).is_err());
    }

    #[test]
    fn binance_history_params_include_time_and_anchor() {
        let q = HistoryQuery {
            symbol: Some("BTCUSDT".into()),
            start_ms: Some(1),
            end_ms: Some(2),
            limit: 20,
            cursor: None,
        };
        let p = BinanceFutures::history_params("BTCUSDT", &q, Some("9".into()));
        assert!(p.contains(&("startTime".to_string(), "1".to_string())));
        assert!(p.contains(&("endTime".to_string(), "2".to_string())));
        assert!(p.contains(&("fromId".to_string(), "9".to_string())));
        let plain = BinanceFutures::history_params("BTCUSDT", &q, None);
        assert!(!plain.iter().any(|(k, _)| k == "fromId"));
    }

    #[test]
    fn binance_find_params_carry_symbol_and_client_id() {
        let p = BinanceFutures::find_params("BTCUSDT", "cid-9");
        assert!(p.contains(&("symbol".to_string(), "BTCUSDT".to_string())));
        assert!(p.contains(&("clientOrderId".to_string(), "cid-9".to_string())));
    }

    #[test]
    fn history_page_more_flag() {
        let page: HistoryPage<u32> = HistoryPage {
            items: vec![1, 2],
            next_cursor: Some("c".into()),
            has_more: true,
        };
        assert!(page.has_more && page.next_cursor.is_some());
        let end: HistoryPage<u32> = HistoryPage {
            items: vec![],
            next_cursor: None,
            has_more: false,
        };
        assert!(!end.has_more);
    }

    #[test]
    fn sum_realized_pnl_filters_window_and_handles_negative() {
        let start = 1_700_000_000_000u64;
        let end = start + 86_400_000;
        let entries = vec![
            (start, 10.0),
            (start + 1_000, -3.5),
            (start - 1, 99.0), // 区间之前，不计
            (end, 99.0),       // 区间右端，不计
            (end - 1, 5.0),
        ];
        assert_eq!(sum_realized_pnl(&entries, start, end), 11.5);
        assert_eq!(sum_realized_pnl(&[], start, end), 0.0);
    }

    #[test]
    fn binance_income_deserializes_string_income_and_sums() {
        let raw = r#"[
            {"incomeType":"REALIZED_PNL","time":1700000000000,"income":"12.50"},
            {"incomeType":"REALIZED_PNL","time":1700000001000,"income":"-3.20"},
            {"incomeType":"COMMISSION","time":1700000002000,"income":"-0.01"}
        ]"#;
        let v: Value = serde_json::from_str(raw).unwrap();
        let entries = BinanceFutures::parse_income(v.as_array().unwrap()).unwrap();
        assert_eq!(entries.len(), 2);
        let start = 1_700_000_000_000u64;
        let end = start + 86_400_000;
        assert_eq!(sum_realized_pnl(&entries, start, end), 9.30);
    }

    #[test]
    fn realized_pnl_readable_when_trading_disabled() {
        let c = test_client(false);
        let rt = rt();
        // 只读盈亏查询不经过交易开关；离线环境应走到网络层（Http/Json 错误），
        // 而不是被 `Invalid("...未启用...")` 拦截。
        let err = rt
            .block_on(c.realized_pnl_today(1_700_000_000_000))
            .unwrap_err();
        assert!(!matches!(err, ExchangeError::Invalid(_)));
    }

    #[test]
    fn client_order_id_validation_rules() {
        // 合法字符与长度（Binance 上限 36）。
        assert!(validate_client_order_id("set-1700000000000-a1b2", 36).is_ok());
        assert!(validate_client_order_id("abcDEF_0-9", 36).is_ok());
        // 超长。
        assert!(validate_client_order_id("a".repeat(37).as_str(), 36).is_err());
        // 非法字符。
        assert!(validate_client_order_id("bad id!", 36).is_err());
        assert!(validate_client_order_id("x@y", 36).is_err());
        // 空。
        assert!(validate_client_order_id("", 36).is_err());
    }

    #[test]
    fn precision_validation_accepts_aligned_order() {
        assert!(
            validate_order_precision(60_000.0, 0.1, 0.01, 0.001, 0.001, 1_000.0, 100.0).is_ok()
        );
    }

    #[test]
    fn precision_rejects_bad_price_tick() {
        let err = validate_order_precision(60_000.001, 0.1, 0.01, 0.001, 0.001, 1_000.0, 100.0)
            .unwrap_err();
        assert!(err.contains("tickSize"));
    }

    #[test]
    fn precision_rejects_bad_qty_step() {
        let err = validate_order_precision(60_000.0, 0.1005, 0.01, 0.001, 0.001, 1_000.0, 100.0)
            .unwrap_err();
        assert!(err.contains("stepSize"));
    }

    #[test]
    fn precision_rejects_below_min_qty() {
        let err = validate_order_precision(60_000.0, 0.0005, 0.01, 0.0001, 0.001, 1_000.0, 100.0)
            .unwrap_err();
        assert!(err.contains("minQty"));
    }

    #[test]
    fn precision_rejects_below_min_notional() {
        let err = validate_order_precision(6_000.0, 0.001, 0.01, 0.001, 0.001, 1_000.0, 100.0)
            .unwrap_err();
        assert!(err.contains("minNotional"));
    }

    #[test]
    fn precision_rejects_over_max_qty() {
        let err = validate_order_precision(60_000.0, 2_000.0, 0.01, 0.001, 0.001, 1_000.0, 100.0)
            .unwrap_err();
        assert!(err.contains("maxQty"));
    }

    #[test]
    fn exchange_info_parses_filters_string_numbers() {
        let raw = r#"{
            "symbols": [{
                "symbol": "BTCUSDT",
                "filters": [
                    {"filterType":"PRICE_FILTER","tickSize":"0.01","minPrice":"100","maxPrice":"1000000"},
                    {"filterType":"LOT_SIZE","stepSize":"0.001","minQty":"0.001","maxQty":"1000"},
                    {"filterType":"MIN_NOTIONAL","notional":"100"}
                ]
            }]
        }"#;
        let v: Value = serde_json::from_str(raw).unwrap();
        let f = BinanceFutures::parse_filters("BTCUSDT", &v).unwrap();
        assert_eq!(f.tick_size, 0.01);
        assert_eq!(f.step_size, 0.001);
        assert_eq!(f.min_qty, 0.001);
        assert_eq!(f.max_qty, 1_000.0);
        assert_eq!(f.min_notional, 100.0);
        // 缺失 symbol 返回错误，不静默给空规则。
        assert!(BinanceFutures::parse_filters("ETHUSDT", &v).is_err());
    }

    #[test]
    fn binance_trigger_body_market_order_fields_and_string_values() {
        let req = TriggerOrderReq {
            symbol: "BTCUSDT".into(),
            side: "SELL".into(),
            qty: 0.5,
            trigger_price: 90.0,
            kind: TriggerKind::StopMarket,
            reduce_only: true,
            position_side: "BOTH".into(),
            client_order_id: Some("cid-123".into()),
            limit_price: None,
            close_position: false,
        };
        let body = BinanceFutures::binance_trigger_body(&req);
        let get = |k: &str| body.iter().find(|(a, _)| a == k).map(|(_, v)| v.clone());
        assert_eq!(get("type"), Some("STOP_MARKET".into()));
        assert_eq!(get("stopPrice"), Some("90".into()));
        assert_eq!(get("quantity"), Some("0.5".into()));
        assert_eq!(get("reduceOnly"), Some("true".into()));
        assert_eq!(get("newClientOrderId"), Some("cid-123".into()));
        assert!(get("closePosition").is_none());
        assert!(get("price").is_none());
    }

    #[test]
    fn binance_trigger_body_close_position_omits_qty_and_reduce_only() {
        let req = TriggerOrderReq {
            symbol: "BTCUSDT".into(),
            side: "SELL".into(),
            qty: 0.0,
            trigger_price: 90.0,
            kind: TriggerKind::TakeProfitMarket,
            reduce_only: true,
            position_side: "BOTH".into(),
            client_order_id: None,
            limit_price: None,
            close_position: true,
        };
        let body = BinanceFutures::binance_trigger_body(&req);
        let get = |k: &str| body.iter().find(|(a, _)| a == k).map(|(_, v)| v.clone());
        assert_eq!(get("type"), Some("TAKE_PROFIT_MARKET".into()));
        assert_eq!(get("closePosition"), Some("true".into()));
        assert!(get("quantity").is_none());
        assert!(get("reduceOnly").is_none());
    }

    #[test]
    fn binance_trigger_body_limit_kind_carries_limit_price() {
        let req = TriggerOrderReq {
            symbol: "BTCUSDT".into(),
            side: "SELL".into(),
            qty: 0.5,
            trigger_price: 90.0,
            kind: TriggerKind::StopLimit,
            reduce_only: true,
            position_side: "BOTH".into(),
            client_order_id: None,
            limit_price: Some(89.5),
            close_position: false,
        };
        let body = BinanceFutures::binance_trigger_body(&req);
        let get = |k: &str| body.iter().find(|(a, _)| a == k).map(|(_, v)| v.clone());
        assert_eq!(get("type"), Some("STOP".into()));
        assert_eq!(get("price"), Some("89.5".into()));
    }
}
