//! 合约条件单（止损 / 止盈 / 市价触发）领域模型与纯函数校验。
//!
//! 本轮仅落地市价触发两类（`STOP_MARKET` / `TAKE_PROFIT_MARKET`）；限价触发类型
//! （`STOP` / `TAKE_PROFIT`）在枚举中预留，交易所请求体构造与校验口径保持一致。
//!
//! 边界原则：离线环境无法联网核对各交易所触发单字段；不确定的平台在 trait 默认实现
//! 中返回 [`ExchangeError::Unsupported`]，不构造猜测性请求体。

use serde::{Deserialize, Serialize};

use crate::types::ExchangeError;

/// 条件单触发类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TriggerKind {
    /// 止损市价单：触发后以市价平仓。
    StopMarket,
    /// 止盈市价单：触发后以市价平仓。
    TakeProfitMarket,
    /// 止损限价单（预留，本轮不开放下单表单）。
    StopLimit,
    /// 止盈限价单（预留，本轮不开放下单表单）。
    TakeProfitLimit,
}

impl TriggerKind {
    /// 归一化解析请求传入的类型字符串；无法识别返回 `None`。
    pub fn parse_kind(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().replace('-', "_").as_str() {
            "stop_market" | "stop" | "stop_market_order" => Some(Self::StopMarket),
            "take_profit_market" | "take_profit" | "tp_market" => Some(Self::TakeProfitMarket),
            "stop_limit" => Some(Self::StopLimit),
            "take_profit_limit" => Some(Self::TakeProfitLimit),
            _ => None,
        }
    }

    /// 归一化短码（请求 / 回执使用）。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::StopMarket => "stop_market",
            Self::TakeProfitMarket => "take_profit_market",
            Self::StopLimit => "stop_limit",
            Self::TakeProfitLimit => "take_profit_limit",
        }
    }

    /// 中文标签（前端展示 / 错误信息）。
    pub fn label(self) -> &'static str {
        match self {
            Self::StopMarket => "止损市价单",
            Self::TakeProfitMarket => "止盈市价单",
            Self::StopLimit => "止损限价单（预留）",
            Self::TakeProfitLimit => "止盈限价单（预留）",
        }
    }

    /// 是否为限价触发（需要限价价格 `limit_price`）。
    pub fn is_limit(self) -> bool {
        matches!(self, Self::StopLimit | Self::TakeProfitLimit)
    }

    /// 是否为止损类（多头触发价低于参考价；空头高于参考价）。
    pub fn is_stop(self) -> bool {
        matches!(self, Self::StopMarket | Self::StopLimit)
    }

    /// Binance USD-M `type` 字段值。
    pub fn binance_type(self) -> &'static str {
        match self {
            Self::StopMarket => "STOP_MARKET",
            Self::TakeProfitMarket => "TAKE_PROFIT_MARKET",
            Self::StopLimit => "STOP",
            Self::TakeProfitLimit => "TAKE_PROFIT",
        }
    }
}

/// 交易所无关的条件下单请求。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TriggerOrderReq {
    pub symbol: String,
    /// 平仓方向：`BUY`（平空）/ `SELL`（平多）。
    pub side: String,
    /// 触发后平仓数量（标的币）；`close_position = true` 时可置 0。
    pub qty: f64,
    /// 触发价格。
    pub trigger_price: f64,
    pub kind: TriggerKind,
    /// 是否为平仓单；条件单默认 `true`（持仓止损 / 止盈）。
    pub reduce_only: bool,
    /// 持仓方向：`BOTH`（单向）/ `LONG` / `SHORT`（双向对冲）。
    pub position_side: String,
    pub client_order_id: Option<String>,
    /// 限价触发单的委托价；市价触发单必须为 `None`。
    pub limit_price: Option<f64>,
    /// 全仓平仓（Binance `closePosition=true`）；与 `qty` 互斥。
    pub close_position: bool,
}

/// 纯函数校验条件单请求。
///
/// `reference_price`（最新价 / 标记价）由调用方在可获取时传入；缺失时只做正数 / 精度类
/// 校验，**不臆造方向关系**。方向规则：
/// - 止损：多头平仓（`SELL`）触发价应低于参考价；空头平仓（`BUY`）应高于参考价。
/// - 止盈：多头平仓触发价应高于参考价；空头平仓应低于参考价。
pub fn validate_trigger_req(
    req: &TriggerOrderReq,
    reference_price: Option<f64>,
) -> Result<(), ExchangeError> {
    let side = req.side.trim().to_ascii_uppercase();
    if side != "BUY" && side != "SELL" {
        return Err(ExchangeError::Invalid("side 仅支持 BUY/SELL".into()));
    }
    let position_side = req.position_side.trim().to_ascii_uppercase();
    let position_side = if position_side.is_empty() {
        "BOTH".to_string()
    } else {
        position_side
    };
    if position_side != "BOTH" && position_side != "LONG" && position_side != "SHORT" {
        return Err(ExchangeError::Invalid(
            "position_side 仅支持 BOTH/LONG/SHORT".into(),
        ));
    }
    // 与普通下单同口径：双向持仓（LONG/SHORT）下 reduce-only 与 positionSide 同时
    // 传入容易被交易所拒绝；仅单向持仓（BOTH）允许 reduce-only。
    if req.reduce_only && position_side != "BOTH" {
        return Err(ExchangeError::Invalid(
            "双向持仓（LONG/SHORT）下不允许同时设置 reduce-only；请使用对应方向的普通平仓单，或将持仓方向设为 BOTH（单向持仓）。".into(),
        ));
    }
    if req.trigger_price <= 0.0 {
        return Err(ExchangeError::Invalid("触发价格必须大于 0".into()));
    }
    // closePosition 与 quantity 互斥：全仓平仓不传数量；指定数量则不能开启全仓平仓。
    if req.close_position {
        if req.qty > 1e-12 {
            return Err(ExchangeError::Invalid(
                "全仓平仓（closePosition）与指定数量互斥，请二选一。".into(),
            ));
        }
    } else if req.qty <= 0.0 {
        return Err(ExchangeError::Invalid("平仓数量必须大于 0".into()));
    }
    if req.kind.is_limit() {
        match req.limit_price {
            Some(lp) if lp > 0.0 => {}
            _ => {
                return Err(ExchangeError::Invalid(
                    "限价触发单必须提供大于 0 的限价价格。".into(),
                ));
            }
        }
    } else if req.limit_price.is_some() {
        return Err(ExchangeError::Invalid(
            "市价触发单不需要限价价格；限价触发请选择止损 / 止盈限价类型。".into(),
        ));
    }

    // 方向与触发价关系（仅在参考价可用时校验）。
    if let Some(ref_price) = reference_price {
        if ref_price > 0.0 {
            let closing_long = side == "SELL";
            let stop = req.kind.is_stop();
            let direction_ok = match (closing_long, stop) {
                // 多头止损：trigger < ref；多头止盈：trigger > ref。
                (true, true) => req.trigger_price < ref_price,
                (true, false) => req.trigger_price > ref_price,
                // 空头止损：trigger > ref；空头止盈：trigger < ref。
                (false, true) => req.trigger_price > ref_price,
                (false, false) => req.trigger_price < ref_price,
            };
            if !direction_ok {
                let what = if closing_long { "多头" } else { "空头" };
                let relation = if stop {
                    "止损触发价应位于参考价不利一侧"
                } else {
                    "止盈触发价应位于参考价有利一侧"
                };
                return Err(ExchangeError::Invalid(format!(
                    "{what}条件单方向与触发价不一致：{relation}（参考价 {ref_price}，触发价 {}）。",
                    req.trigger_price
                )));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(kind: TriggerKind, side: &str, qty: f64, close_position: bool) -> TriggerOrderReq {
        TriggerOrderReq {
            symbol: "BTCUSDT".into(),
            side: side.into(),
            qty,
            trigger_price: 90.0,
            kind,
            reduce_only: true,
            position_side: "BOTH".into(),
            client_order_id: None,
            limit_price: None,
            close_position,
        }
    }

    #[test]
    fn stop_long_below_reference_and_take_profit_long_above() {
        let mut stop = sample(TriggerKind::StopMarket, "SELL", 1.0, false);
        assert!(validate_trigger_req(&stop, Some(100.0)).is_ok());
        stop.trigger_price = 110.0;
        assert!(validate_trigger_req(&stop, Some(100.0)).is_err());

        let mut tp = sample(TriggerKind::TakeProfitMarket, "SELL", 1.0, false);
        tp.trigger_price = 110.0;
        assert!(validate_trigger_req(&tp, Some(100.0)).is_ok());
        tp.trigger_price = 80.0;
        assert!(validate_trigger_req(&tp, Some(100.0)).is_err());
    }

    #[test]
    fn stop_short_above_reference_and_take_profit_short_below() {
        let mut stop = sample(TriggerKind::StopMarket, "BUY", 1.0, false);
        stop.trigger_price = 110.0;
        assert!(validate_trigger_req(&stop, Some(100.0)).is_ok());
        stop.trigger_price = 90.0;
        assert!(validate_trigger_req(&stop, Some(100.0)).is_err());

        let mut tp = sample(TriggerKind::TakeProfitMarket, "BUY", 1.0, false);
        tp.trigger_price = 80.0;
        assert!(validate_trigger_req(&tp, Some(100.0)).is_ok());
        tp.trigger_price = 110.0;
        assert!(validate_trigger_req(&tp, Some(100.0)).is_err());
    }

    #[test]
    fn missing_reference_price_skips_direction_check() {
        let mut stop = sample(TriggerKind::StopMarket, "SELL", 1.0, false);
        stop.trigger_price = 110.0;
        assert!(validate_trigger_req(&stop, None).is_ok());
    }

    #[test]
    fn close_position_is_mutually_exclusive_with_qty() {
        let mut req = sample(TriggerKind::StopMarket, "SELL", 1.0, true);
        assert!(validate_trigger_req(&req, None).is_err());
        req.qty = 0.0;
        assert!(validate_trigger_req(&req, None).is_ok());
    }

    #[test]
    fn limit_kind_requires_limit_price_and_market_kind_rejects_it() {
        let mut req = sample(TriggerKind::StopLimit, "SELL", 1.0, false);
        assert!(validate_trigger_req(&req, None).is_err());
        req.limit_price = Some(89.0);
        assert!(validate_trigger_req(&req, None).is_ok());

        let mut market = sample(TriggerKind::StopMarket, "SELL", 1.0, false);
        market.limit_price = Some(89.0);
        assert!(validate_trigger_req(&market, None).is_err());
    }

    #[test]
    fn reduce_only_conflicts_with_dual_side_position() {
        let mut req = sample(TriggerKind::StopMarket, "SELL", 1.0, false);
        req.position_side = "LONG".into();
        assert!(validate_trigger_req(&req, None).is_err());
    }

    #[test]
    fn kind_parsing_roundtrip() {
        assert_eq!(
            TriggerKind::parse_kind("STOP_MARKET"),
            Some(TriggerKind::StopMarket)
        );
        assert_eq!(
            TriggerKind::parse_kind("take-profit-market"),
            Some(TriggerKind::TakeProfitMarket)
        );
        assert_eq!(TriggerKind::parse_kind("weird"), None);
    }
}
