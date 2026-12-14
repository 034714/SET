//! OKX v5 USDT 永续合约（SWAP）接入：账户 / 持仓 / 挂单 / 历史委托 / 历史成交 / 撤单 / 限价下单。
//!
//! # 本轮范围
//!
//! - 实现 [`FuturesTrading`] 的账户、持仓、挂单、历史委托、历史成交、撤单与限价下单；
//! - **不实现**市价 / 条件单、杠杆、保证金模式、持仓模式切换；tdMode 沿用账户既有设置，
//!   无法判断时返回错误，不猜测或自动切换；
//! - 默认 `allow_trading = false`：下单 / 撤单同样需要显式交易开关 + Web 层风控与二次确认。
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
    decode_cursor, encode_cursor, utc_day_start_ms, validate_order_precision, FuturesAccount,
    FuturesOrder, FuturesOrderReceipt, FuturesTrade, FuturesTrading, HistoryPage, HistoryQuery,
    OrderFilters, PositionRisk,
};

pub const DEFAULT_BASE: &str = "https://www.okx.com";

/// OKX SWAP 合约规格（`GET /api/v5/public/instruments`）。字段宽松解析，缺失默认 0 / None。
#[derive(Debug, Clone, PartialEq, Default)]
pub struct OkxContractSpec {
    /// 合约 instId（如 `BTC-USDT-SWAP`）。
    pub inst_id: String,
    /// 每张面值（标的币数量，`ctVal`）。
    pub ct_val: f64,
    /// 面值币种（`ctValCcy`）。
    pub ct_val_ccy: String,
    /// 最小下单张数（`minSz`）。
    pub min_sz: f64,
    /// 张数步长（`lotSz`）。
    pub lot_sz: f64,
    /// 价格步长（`tickSz`）。
    pub tick_sz: f64,
    /// 最大下单张数（`maxSz`）；0 表示接口未返回上限。
    pub max_sz: f64,
    /// 最小名义价值；`None` 表示接口未提供，不做名义校验（离线无法核对字段是否存在）。
    pub min_notional: Option<f64>,
}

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

/// OKX 按客户端单号反查的查询串（纯函数）：`clOrdId`；`instId` 可选，本接口按单号查询。
fn okx_find_query(clord_id: &str) -> String {
    format!("clOrdId={clord_id}")
}

/// OKX 历史分页查询片段（纯函数）：`begin`/`end` 毫秒，`after` 为上一页最后一条 ordId/tradeId。
fn okx_history_parts(inst: &str, q: &HistoryQuery, anchor: Option<String>) -> Vec<String> {
    let mut parts = vec![
        "instType=SWAP".to_string(),
        format!("instId={inst}"),
        format!("limit={}", q.limit),
    ];
    if let Some(s) = q.start_ms {
        parts.push(format!("begin={s}"));
    }
    if let Some(e) = q.end_ms {
        parts.push(format!("end={e}"));
    }
    if let Some(a) = anchor {
        parts.push(format!("after={a}"));
    }
    parts
}

/// OKX 客户端订单号（`clOrdId`）校验：仅字母数字，长度 ≤ 32，不能以 `-` 开头。
/// 与 Binance（允许 `-` `_`、≤36）/ Gate（`t-` 前缀、≤32）规则分开。
pub fn validate_okx_client_order_id(id: &str) -> Result<(), ExchangeError> {
    if id.is_empty() {
        return Err(ExchangeError::Invalid("客户端订单号不能为空".into()));
    }
    if id.len() > 32 {
        return Err(ExchangeError::Invalid(
            "OKX 客户端订单号长度不能超过 32 个字符".into(),
        ));
    }
    if id.starts_with('-') {
        return Err(ExchangeError::Invalid(
            "OKX 客户端订单号不能以 - 开头".into(),
        ));
    }
    if !id.chars().all(|c| c.is_ascii_alphanumeric()) {
        return Err(ExchangeError::Invalid(
            "OKX 客户端订单号仅允许字母与数字".into(),
        ));
    }
    Ok(())
}

/// 标的币数量 `qty` → 下单张数 `sz`：`sz = qty / ctVal`。
///
/// 张数必须为 `lotSz` 整数倍（容差 1e-9），且落在 `[minSz, maxSz]` 内；不满足返回中文错误，
/// 不静默四舍五入。`max_sz` 为 0 表示接口未返回上限。
pub fn okx_size_from_qty(
    qty: f64,
    ct_val: f64,
    lot_sz: f64,
    min_sz: f64,
    max_sz: f64,
) -> Result<f64, String> {
    if !(ct_val > 0.0) {
        return Err("合约面值 ctVal 非法（≤ 0），无法换算张数".into());
    }
    if !(qty > 0.0) {
        return Err("数量必须大于 0".into());
    }
    let raw = qty / ct_val;
    let size = if lot_sz > 0.0 {
        let rem = raw / lot_sz;
        if (rem - rem.round()).abs() > 1e-9 {
            return Err(format!(
                "换算张数 {raw} 不是张数步长 lotSz {lot_sz} 的整数倍"
            ));
        }
        rem.round() * lot_sz
    } else {
        raw
    };
    if size < min_sz - 1e-12 {
        return Err(format!("张数 {size} 低于最小下单量 minSz {min_sz}"));
    }
    if max_sz > 0.0 && size > max_sz + 1e-12 {
        return Err(format!("张数 {size} 超过最大下单量 maxSz {max_sz}"));
    }
    Ok(size)
}

/// 规格条目 → 归一化合约规格；宽松字符串数值解析。
fn parse_spec(item: &Value, inst: &str) -> OkxContractSpec {
    OkxContractSpec {
        inst_id: {
            let s = str_of(item.get("instId"));
            if s.is_empty() {
                inst.to_string()
            } else {
                s
            }
        },
        ct_val: f64_of(item.get("ctVal")),
        ct_val_ccy: str_of(item.get("ctValCcy")),
        min_sz: f64_of(item.get("minSz")),
        lot_sz: f64_of(item.get("lotSz")),
        tick_sz: f64_of(item.get("tickSz")),
        max_sz: f64_of(item.get("maxSz")),
        min_notional: match item.get("minNotional").or(item.get("minNominal")) {
            Some(v) if !v.is_null() => Some(f64_of(Some(v))),
            _ => None,
        },
    }
}

/// 构造 OKX 限价单 JSON body。`side` 已归一为 `buy` / `sell`；`position_side` 为
/// `LONG` / `SHORT` 时映射 `posSide`，`BOTH`（净模式）不传该字段。
pub fn okx_order_body(
    inst: &str,
    td_mode: &str,
    side: &str,
    size: f64,
    price: f64,
    reduce_only: bool,
    position_side: Option<&str>,
    client_order_id: Option<&str>,
) -> Value {
    let mut body = json!({
        "instId": inst,
        "tdMode": td_mode,
        "side": side,
        "ordType": "limit",
        "px": format!("{price}"),
        "sz": format!("{size}"),
        "reduceOnly": reduce_only,
    });
    match position_side {
        Some("LONG") => body["posSide"] = json!("long"),
        Some("SHORT") => body["posSide"] = json!("short"),
        _ => {}
    }
    if let Some(cid) = client_order_id {
        body["clOrdId"] = json!(cid);
    }
    body
}

/// OKX 改单请求体：`newPx` / `newSz`（张数）缺省省略；`newClOrdId` 可选。
pub fn okx_amend_body(
    inst: &str,
    ord_id: &str,
    new_price: Option<f64>,
    new_size: Option<f64>,
    new_clord_id: Option<&str>,
) -> Value {
    let mut body = json!({ "instId": inst, "ordId": ord_id });
    if let Some(price) = new_price {
        body["newPx"] = json!(format!("{price}"));
    }
    if let Some(size) = new_size {
        body["newSz"] = json!(format!("{size}"));
    }
    if let Some(cid) = new_clord_id {
        body["newClOrdId"] = json!(cid);
    }
    body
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

    /// 拉取 SWAP 合约规格（公共接口）；规格拉取失败由上层保守阻止下单，不猜测乘数 / 步长。
    pub async fn contract_spec(&self, symbol: &str) -> Result<OkxContractSpec, ExchangeError> {
        let inst = okx_swap_inst_id(symbol);
        let query = format!("instType=SWAP&instId={inst}");
        let value = self
            .signed(
                reqwest::Method::GET,
                "/api/v5/public/instruments",
                &query,
                None,
            )
            .await?;
        let arr = Self::data_array(&value)?;
        let item = arr
            .first()
            .ok_or_else(|| ExchangeError::Invalid(format!("OKX 未返回合约规格 {inst}")))?;
        Ok(parse_spec(item, &inst))
    }

    /// 规格 → 通用精度规则（价格 tick / 张数步长 / 上下限 / 最小名义）。
    pub async fn order_filters(&self, symbol: &str) -> Result<OrderFilters, ExchangeError> {
        let spec = self.contract_spec(symbol).await?;
        Ok(OrderFilters {
            tick_size: spec.tick_sz,
            step_size: spec.lot_sz,
            min_qty: spec.min_sz,
            max_qty: spec.max_sz,
            min_notional: spec.min_notional.unwrap_or(0.0),
        })
    }

    /// 解析当前保证金模式（tdMode）：沿用既有持仓的 `mgnMode`；无持仓条目时不猜测、
    /// 不自动切换，返回中文错误要求用户先在交易所账户确认逐仓 / 全仓设置。
    async fn resolve_td_mode(&self, inst: &str) -> Result<String, ExchangeError> {
        let positions = self.positions().await?;
        let mgn = positions
            .iter()
            .find(|p| p.symbol == inst)
            .map(|p| p.margin_type.as_str());
        match mgn {
            Some("isolated") => Ok("isolated".to_string()),
            Some("cross") => Ok("cross".to_string()),
            _ => Err(ExchangeError::Invalid(
                "无法确定该合约的保证金模式（tdMode）：请先在 OKX 账户确认逐仓 / 全仓持仓设置后再下单；本轮不自动猜测或切换模式。".into(),
            )),
        }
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

    async fn find_order_by_client_id(
        &self,
        _symbol: &str,
        cid: &str,
    ) -> Result<Option<FuturesOrder>, ExchangeError> {
        let query = okx_find_query(cid);
        let value = self
            .signed(reqwest::Method::GET, "/api/v5/trade/order", &query, None)
            .await?;
        let arr = Self::data_array(&value)?;
        match arr.first() {
            Some(v) => Ok(Some(serde_json::from_value::<FuturesOrder>(v.clone())?)),
            None => Ok(None),
        }
    }

    async fn order_history_page(
        &self,
        query: &HistoryQuery,
    ) -> Result<HistoryPage<FuturesOrder>, ExchangeError> {
        let inst = okx_swap_inst_id(&query.symbol.clone().unwrap_or_default());
        let mut anchor: Option<String> = None;
        if let Some(c) = &query.cursor {
            let payload = decode_cursor(c)?;
            anchor = payload
                .get("anchor")
                .and_then(|v| v.as_str())
                .map(String::from);
        }
        let parts = okx_history_parts(&inst, query, anchor);
        let value = self
            .signed(
                reqwest::Method::GET,
                "/api/v5/trade/orders-history",
                &parts.join("&"),
                None,
            )
            .await?;
        let items = parse_orders(Self::data_array(&value)?);
        let has_more = items.len() == query.limit;
        let next_cursor = match items.last() {
            Some(last) if has_more => Some(encode_cursor(&json!({
                "ex": "okx",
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
        let inst = okx_swap_inst_id(&query.symbol.clone().unwrap_or_default());
        let mut anchor: Option<String> = None;
        if let Some(c) = &query.cursor {
            let payload = decode_cursor(c)?;
            anchor = payload
                .get("anchor")
                .and_then(|v| v.as_str())
                .map(String::from);
        }
        let parts = okx_history_parts(&inst, query, anchor);
        let value = self
            .signed(
                reqwest::Method::GET,
                "/api/v5/trade/fills",
                &parts.join("&"),
                None,
            )
            .await?;
        let items = parse_trades(Self::data_array(&value)?, &inst);
        let has_more = items.len() == query.limit;
        let next_cursor = match items.last() {
            Some(last) if has_more => Some(encode_cursor(&json!({
                "ex": "okx",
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
        symbol: &str,
        side: &str,
        qty: f64,
        price: f64,
        reduce_only: bool,
        position_side: Option<&str>,
        client_order_id: Option<&str>,
    ) -> Result<FuturesOrderReceipt, ExchangeError> {
        if !self.cfg.allow_trading {
            return Err(ExchangeError::Invalid(
                "真实合约下单未启用：需显式 allow_trading 并通过风控/二次确认".into(),
            ));
        }
        let side = side.trim().to_lowercase();
        if side != "buy" && side != "sell" {
            return Err(ExchangeError::Invalid("side 仅支持 BUY/SELL".into()));
        }
        if !(price > 0.0) {
            return Err(ExchangeError::Invalid("限价价格必须大于 0".into()));
        }
        if !(qty > 0.0) {
            return Err(ExchangeError::Invalid("数量必须大于 0".into()));
        }

        let inst = okx_swap_inst_id(symbol);
        // 先取合约规格；拉取失败保守阻止下单，不猜测 ctVal / lotSz / tickSz。
        let spec = self.contract_spec(&inst).await?;
        let size = okx_size_from_qty(qty, spec.ct_val, spec.lot_sz, spec.min_sz, spec.max_sz)
            .map_err(ExchangeError::Invalid)?;
        validate_order_precision(
            price,
            size,
            spec.tick_sz,
            spec.lot_sz,
            spec.min_sz,
            spec.max_sz,
            spec.min_notional.unwrap_or(0.0),
        )
        .map_err(ExchangeError::Invalid)?;
        let td_mode = self.resolve_td_mode(&inst).await?;
        if let Some(cid) = client_order_id {
            validate_okx_client_order_id(cid)?;
        }
        let pos_side = match position_side {
            Some("LONG") => Some("long"),
            Some("SHORT") => Some("short"),
            _ => None,
        };
        let body = okx_order_body(
            &inst,
            &td_mode,
            &side,
            size,
            price,
            reduce_only,
            position_side,
            client_order_id,
        );
        let value = self
            .signed(
                reqwest::Method::POST,
                "/api/v5/trade/order",
                "",
                Some(body.to_string()),
            )
            .await?;
        let arr = Self::data_array(&value)?;
        let item = arr
            .first()
            .ok_or_else(|| ExchangeError::Invalid("OKX 下单响应 data 为空".into()))?;
        let s_code = item.get("sCode").and_then(|v| v.as_str()).unwrap_or("0");
        if s_code != "0" {
            let s_msg = item
                .get("sMsg")
                .and_then(|v| v.as_str())
                .unwrap_or("OKX 下单失败")
                .to_string();
            return Err(map_order_error(s_code, &s_msg));
        }
        let coins_qty = size * spec.ct_val;
        Ok(parse_order_receipt(item, &side, pos_side, price, coins_qty))
    }

    async fn amend_limit_order(
        &self,
        symbol: &str,
        order_id: &str,
        new_price: Option<f64>,
        new_qty: Option<f64>,
        client_order_id: Option<&str>,
    ) -> Result<FuturesOrderReceipt, ExchangeError> {
        if !self.cfg.allow_trading {
            return Err(ExchangeError::Invalid(
                "真实合约改单未启用：需显式 allow_trading 并通过风控/二次确认".into(),
            ));
        }
        if new_price.is_none() && new_qty.is_none() {
            return Err(ExchangeError::Invalid(
                "改单需至少提供新价格或新数量".into(),
            ));
        }
        if let Some(p) = new_price {
            if p <= 0.0 {
                return Err(ExchangeError::Invalid("限价价格必须大于 0".into()));
            }
        }
        if let Some(q) = new_qty {
            if q <= 0.0 {
                return Err(ExchangeError::Invalid("数量必须大于 0".into()));
            }
        }
        let inst = okx_swap_inst_id(symbol);
        let mut new_size: Option<f64> = None;
        if let Some(q) = new_qty {
            let spec = self.contract_spec(&inst).await?;
            new_size = Some(
                okx_size_from_qty(q, spec.ct_val, spec.lot_sz, spec.min_sz, spec.max_sz)
                    .map_err(ExchangeError::Invalid)?,
            );
        }
        if let Some(cid) = client_order_id {
            validate_okx_client_order_id(cid)?;
        }
        let body = okx_amend_body(&inst, order_id, new_price, new_size, client_order_id);
        let value = self
            .signed(
                reqwest::Method::POST,
                "/api/v5/trade/amend-order",
                "",
                Some(body.to_string()),
            )
            .await?;
        let arr = Self::data_array(&value)?;
        let item = arr
            .first()
            .ok_or_else(|| ExchangeError::Invalid("OKX 改单响应 data 为空".into()))?;
        let s_code = item.get("sCode").and_then(|v| v.as_str()).unwrap_or("0");
        if s_code != "0" {
            let s_msg = item
                .get("sMsg")
                .and_then(|v| v.as_str())
                .unwrap_or("OKX 改单失败")
                .to_string();
            return Err(map_order_error(s_code, &s_msg));
        }
        let state = str_of(item.get("state"));
        Ok(FuturesOrderReceipt {
            order_id: str_of(item.get("ordId")),
            symbol: inst,
            side: String::new(),
            position_side: "BOTH".to_string(),
            price: new_price,
            qty: new_qty.unwrap_or(0.0),
            status: if state.is_empty() {
                "amended".to_string()
            } else {
                state
            },
        })
    }

    async fn realized_pnl_today(&self, now_ms: u64) -> Result<f64, ExchangeError> {
        let start_ms = utc_day_start_ms(now_ms);
        let value = self
            .signed(
                reqwest::Method::GET,
                "/api/v5/account/account-bills",
                "instType=SWAP&limit=100",
                None,
            )
            .await?;
        let arr = Self::data_array(&value)?;
        Ok(sum_bills_pnl(arr, start_ms, now_ms))
    }
}

/// 汇总 UTC 日界内账单条目的 `pnl`（平仓已实现盈亏口径，字段口径离线未联网核对）。
fn sum_bills_pnl(arr: &[Value], start_ms: u64, now_ms: u64) -> f64 {
    arr.iter()
        .filter(|b| {
            let t = ms_of(b.get("time"));
            t >= start_ms && t <= now_ms
        })
        .map(|b| f64_of(b.get("pnl")))
        .sum()
}

/// 下单响应 `sCode` → 统一错误；非 0 视为失败。认证类码映射 Auth，其余 Api（原样 code/msg）。
fn map_order_error(s_code: &str, s_msg: &str) -> ExchangeError {
    match s_code {
        "50111" | "50113" => ExchangeError::Auth(s_msg.to_string()),
        _ => ExchangeError::Api {
            code: s_code.parse().unwrap_or(-1),
            msg: s_msg.to_string(),
        },
    }
}

/// 成功回执条目 → 统一订单回执（`qty` 为换算回的标的币数量）。
fn parse_order_receipt(
    item: &Value,
    side: &str,
    position_side: Option<&str>,
    price: f64,
    coins_qty: f64,
) -> FuturesOrderReceipt {
    let receipt_pos = match position_side {
        Some("long") => "LONG",
        Some("short") => "SHORT",
        _ => "BOTH",
    };
    let status = {
        let s = str_of(item.get("state"));
        if s.is_empty() {
            "new".to_string()
        } else {
            s
        }
    };
    FuturesOrderReceipt {
        order_id: str_of(item.get("ordId")),
        symbol: str_of(item.get("instId")),
        side: if side == "buy" { "BUY" } else { "SELL" }.to_string(),
        position_side: receipt_pos.to_string(),
        price: Some(price),
        qty: coins_qty,
        status,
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
    fn okx_history_parts_include_begin_end_after() {
        let q = HistoryQuery {
            symbol: Some("BTCUSDT".into()),
            start_ms: Some(1),
            end_ms: Some(2),
            limit: 40,
            cursor: None,
        };
        let inst = okx_swap_inst_id("BTCUSDT");
        let parts = okx_history_parts(&inst, &q, Some("o-9".into()));
        let joined = parts.join("&");
        assert!(parts.contains(&"instType=SWAP".to_string()));
        assert!(joined.contains(&format!("instId={inst}")));
        assert!(joined.contains("begin=1"));
        assert!(joined.contains("end=2"));
        assert!(joined.contains("after=o-9"));
        let plain = okx_history_parts(&inst, &q, None);
        assert!(!plain.iter().any(|p| p.starts_with("after=")));
    }

    #[test]
    fn okx_find_query_carries_clord_id() {
        assert_eq!(okx_find_query("cid9"), "clOrdId=cid9");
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
    fn contract_spec_parses_fields_loosely() {
        let raw = r#"{
            "instId": "BTC-USDT-SWAP",
            "ctVal": "0.01",
            "ctValCcy": "BTC",
            "minSz": "1",
            "lotSz": "1",
            "tickSz": "0.1",
            "maxSz": "1000",
            "minNotional": "10"
        }"#;
        let item: Value = serde_json::from_str(raw).unwrap();
        let spec = parse_spec(&item, "BTC-USDT-SWAP");
        assert_eq!(spec.inst_id, "BTC-USDT-SWAP");
        assert_eq!(spec.ct_val, 0.01);
        assert_eq!(spec.ct_val_ccy, "BTC");
        assert_eq!(spec.min_sz, 1.0);
        assert_eq!(spec.lot_sz, 1.0);
        assert_eq!(spec.tick_sz, 0.1);
        assert_eq!(spec.max_sz, 1000.0);
        assert_eq!(spec.min_notional, Some(10.0));

        let bare: Value = serde_json::from_str("{}").unwrap();
        let bare_spec = parse_spec(&bare, "ETH-USDT-SWAP");
        assert_eq!(bare_spec.inst_id, "ETH-USDT-SWAP");
        assert_eq!(bare_spec.min_notional, None);
        assert_eq!(bare_spec.ct_val, 0.0);
    }

    #[test]
    fn size_from_qty_validates_step_and_bounds() {
        // ctVal 0.01 BTC/张；lotSz 1 张；minSz 1；maxSz 1000。
        let ok = okx_size_from_qty(0.1, 0.01, 1.0, 1.0, 1000.0);
        assert_eq!(ok.unwrap(), 10.0);
        // 非 lotSz 整数倍：raw 1.5 张 → 拒绝，不四舍五入。
        assert!(okx_size_from_qty(0.015, 0.01, 1.0, 1.0, 1000.0).is_err());
        // 低于最小张数。
        assert!(okx_size_from_qty(0.005, 0.01, 1.0, 1.0, 1000.0).is_err());
        // 超过最大张数。
        assert!(okx_size_from_qty(20.0, 0.01, 1.0, 1.0, 1000.0).is_err());
        // ctVal 非法。
        assert!(okx_size_from_qty(1.0, 0.0, 1.0, 1.0, 1000.0).is_err());
    }

    #[test]
    fn precision_checks_tick_and_lot() {
        // 价格非 tickSz 整数倍。
        assert!(validate_order_precision(60000.05, 10.0, 0.1, 1.0, 1.0, 1000.0, 0.0).is_err());
        // 张数非 lotSz 整数倍。
        assert!(validate_order_precision(60000.0, 10.5, 0.1, 1.0, 1.0, 1000.0, 0.0).is_err());
        assert!(validate_order_precision(60000.0, 10.0, 0.1, 1.0, 1.0, 1000.0, 0.0).is_ok());
    }

    #[test]
    fn okx_client_order_id_rules() {
        assert!(validate_okx_client_order_id("SET123abc").is_ok());
        assert!(validate_okx_client_order_id(&"a".repeat(32)).is_ok());
        assert!(validate_okx_client_order_id("").is_err());
        assert!(validate_okx_client_order_id(&"a".repeat(33)).is_err());
        assert!(validate_okx_client_order_id("-abc123").is_err());
        assert!(validate_okx_client_order_id("ab_cd").is_err());
        assert!(validate_okx_client_order_id("ab-cd").is_err());
    }

    #[test]
    fn order_body_serialization() {
        let body = okx_order_body(
            "BTC-USDT-SWAP",
            "cross",
            "buy",
            10.0,
            60000.5,
            false,
            Some("LONG"),
            Some("SET123"),
        );
        assert_eq!(body["instId"], "BTC-USDT-SWAP");
        assert_eq!(body["tdMode"], "cross");
        assert_eq!(body["side"], "buy");
        assert_eq!(body["ordType"], "limit");
        assert_eq!(body["px"], "60000.5");
        assert_eq!(body["sz"], "10");
        assert_eq!(body["reduceOnly"], false);
        assert_eq!(body["posSide"], "long");
        assert_eq!(body["clOrdId"], "SET123");

        let net = okx_order_body(
            "ETH-USDT-SWAP",
            "isolated",
            "sell",
            4.0,
            2980.0,
            true,
            None,
            None,
        );
        assert!(net.get("posSide").is_none());
        assert!(net.get("clOrdId").is_none());
        assert_eq!(net["tdMode"], "isolated");
        assert_eq!(net["reduceOnly"], true);

        let short = okx_order_body(
            "ETH-USDT-SWAP",
            "cross",
            "sell",
            4.0,
            2980.0,
            false,
            Some("SHORT"),
            None,
        );
        assert_eq!(short["posSide"], "short");
    }

    #[test]
    fn amend_body_omits_unchanged_fields_and_strings_price_size() {
        // 仅改价：省略 newSz / newClOrdId。
        let price_only = okx_amend_body("BTC-USDT-SWAP", "o-1", Some(60100.0), None, None);
        assert_eq!(price_only["instId"], "BTC-USDT-SWAP");
        assert_eq!(price_only["ordId"], "o-1");
        assert_eq!(price_only["newPx"], "60100");
        assert!(price_only.get("newSz").is_none());
        assert!(price_only.get("newClOrdId").is_none());

        // 仅改量：省略 newPx；数量序列化为字符串。
        let size_only = okx_amend_body("ETH-USDT-SWAP", "o-2", None, Some(8.0), Some("NEWCID1"));
        assert_eq!(size_only["newSz"], "8");
        assert!(size_only.get("newPx").is_none());
        assert_eq!(size_only["newClOrdId"], "NEWCID1");

        // 价格与数量同时修改。
        let both = okx_amend_body("BTC-USDT-SWAP", "o-3", Some(59900.5), Some(12.0), None);
        assert_eq!(both["newPx"], "59900.5");
        assert_eq!(both["newSz"], "12");
        assert!(both.get("newClOrdId").is_none());
    }

    #[test]
    fn s_code_error_mapping() {
        match map_order_error("51008", "insufficient balance") {
            ExchangeError::Api { code, msg } => {
                assert_eq!(code, 51008);
                assert_eq!(msg, "insufficient balance");
            }
            other => panic!("expected Api, got {other:?}"),
        }
        assert!(matches!(
            map_order_error("50111", "Invalid sign"),
            ExchangeError::Auth(_)
        ));
    }

    #[test]
    fn receipt_maps_order_fields() {
        let item: Value =
            serde_json::from_str(r#"{"ordId": "o-9", "instId": "BTC-USDT-SWAP", "state": "live"}"#)
                .unwrap();
        let receipt = parse_order_receipt(&item, "sell", Some("short"), 60000.0, 0.1);
        assert_eq!(receipt.order_id, "o-9");
        assert_eq!(receipt.symbol, "BTC-USDT-SWAP");
        assert_eq!(receipt.side, "SELL");
        assert_eq!(receipt.position_side, "SHORT");
        assert_eq!(receipt.price, Some(60000.0));
        assert_eq!(receipt.qty, 0.1);
        assert_eq!(receipt.status, "live");

        let bare: Value = serde_json::from_str(r#"{"ordId": "o-10"}"#).unwrap();
        let bare_receipt = parse_order_receipt(&bare, "buy", None, 1.0, 0.01);
        assert_eq!(bare_receipt.status, "new");
        assert_eq!(bare_receipt.position_side, "BOTH");
    }

    #[test]
    fn bills_pnl_summed_within_utc_day() {
        let raw = r#"[
            {"time": "1700000000000", "pnl": "1.5"},
            {"time": "1700000000000", "pnl": "-0.5"},
            {"time": "1000", "pnl": "9.9"}
        ]"#;
        let arr: Value = serde_json::from_str(raw).unwrap();
        let start = 1_700_000_000_000 - 3_600_000;
        let total = sum_bills_pnl(arr.as_array().unwrap(), start, 1_700_000_000_000);
        assert_eq!(total, 1.0);
    }

    #[test]
    fn trading_disabled_blocks_place_order() {
        let c = test_client(false);
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let err = rt
            .block_on(c.place_limit_order("BTCUSDT", "BUY", 1.0, 60000.0, false, None, None))
            .unwrap_err();
        assert!(matches!(err, ExchangeError::Invalid(_)));
    }

    #[test]
    fn iso8601_zero_epoch() {
        assert_eq!(iso8601(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(iso8601(1_700_000_000_123), "2023-11-14T22:13:20.123Z");
    }
}
