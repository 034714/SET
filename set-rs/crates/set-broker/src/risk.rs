//! 风控：下单前限额检查、输入合法性与一键熔断（Kill Switch）。
//!
//! 这是真实交易的强制安全层。默认限额应保守；实盘前需结合账户规模、
//! 品种波动率与交易所规则校准。
//!
//! 分层口径：
//! - [`RiskManager`]：状态化限额与熔断，供 Web / 引擎持有；
//! - [`RiskGate`]：统一风控检查 trait，输入订单请求与账户快照，输出 [`RiskDecision`]；
//! - [`crate::validation`]：纯数量、价位与最小名义校验；
//! - 订单超时、撤单失败补偿属于订单生命周期 / 引擎状态职责，不在纯下单前风控内完成。

use crate::types::{Account, Side};
use crate::validation::validate_order_inputs;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RiskLimits {
    /// 单笔订单名义价值上限（按入场价 × 数量）。
    pub max_order_notional: f64,
    /// 累计持仓名义价值上限（含本笔新增）。
    pub max_position_notional: f64,
    /// 当日最大亏损（正数）；当日已实现盈亏 <= -该值时禁止新开仓。
    pub max_daily_loss: f64,
    /// 允许杠杆上限；`<= 0` 表示不校验杠杆。
    pub max_leverage: f64,
    /// 委托价相对参考价的最大偏离（bps）；`<= 0` 表示不校验。
    pub max_price_deviation_bps: f64,
    /// 请求滑点上限（bps）；`<= 0` 表示不校验。
    pub max_slippage_bps: f64,
}

impl Default for RiskLimits {
    fn default() -> Self {
        Self {
            max_order_notional: 10_000.0,
            max_position_notional: 50_000.0,
            max_daily_loss: 1_000.0,
            max_leverage: 0.0,
            max_price_deviation_bps: 0.0,
            max_slippage_bps: 0.0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RiskError {
    KillSwitchActive,
    OrderNotionalTooLarge,
    PositionNotionalTooLarge,
    DailyLossExceeded,
}

/// 统一风控拒绝原因。前四项保持与历史 [`RiskError`] 兼容；其余为统一决策口径补充。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RiskRejection {
    pub status: u16,
    pub message: &'static str,
}

impl RiskError {
    /// 共享的拒绝状态码与用户提示；Web / API 层只负责把该结果映射为响应字段。
    pub fn rejection(&self) -> RiskRejection {
        match self {
            RiskError::KillSwitchActive => RiskRejection {
                status: 403,
                message: "一键熔断已开启，禁止新开仓；请在风控设置中解除。",
            },
            RiskError::OrderNotionalTooLarge => RiskRejection {
                status: 403,
                message: "单笔名义价值超过风控上限。",
            },
            RiskError::PositionNotionalTooLarge => RiskRejection {
                status: 403,
                message: "累计持仓名义价值超过风控上限。",
            },
            RiskError::DailyLossExceeded => RiskRejection {
                status: 403,
                message: "当日已实现亏损达到上限，禁止新开仓。",
            },
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RiskReason {
    KillSwitchActive,
    OrderNotionalTooLarge,
    PositionNotionalTooLarge,
    DailyLossExceeded,
    InvalidInput(crate::validation::OrderInputError),
    DuplicateClientOrder,
    LeverageTooHigh,
    PriceDeviationTooLarge,
    SlippageTooHigh,
    MarginExceedsEquity,
    /// 账户 / 持仓快照因网络、鉴权或读取失败不可用；保守阻止下单，不得按零敞口放行。
    SnapshotUnavailable,
    /// 信号已过有效期（`expires_at` 早于当前时间）。
    SignalExpired,
    /// 同一信号重复注入（相同方向 / 价位 / 来源 / 理由已处理过）。
    SignalDuplicate,
}

impl RiskReason {
    /// 可读的拒绝原因（供本地日志与 Web API 响应展示）。
    pub fn message(&self) -> &'static str {
        match self {
            RiskReason::KillSwitchActive => "一键熔断已开启，禁止新开仓。",
            RiskReason::OrderNotionalTooLarge => "单笔名义价值超过风控上限。",
            RiskReason::PositionNotionalTooLarge => "累计持仓名义价值超过风控上限。",
            RiskReason::DailyLossExceeded => "当日已实现亏损达到上限，禁止新开仓。",
            RiskReason::InvalidInput(_) => "订单数量或价位不合法。",
            RiskReason::DuplicateClientOrder => "重复的客户端订单号。",
            RiskReason::LeverageTooHigh => "杠杆超过风控上限。",
            RiskReason::PriceDeviationTooLarge => "委托价相对参考价偏离过大。",
            RiskReason::SlippageTooHigh => "请求滑点超过风控上限。",
            RiskReason::MarginExceedsEquity => "所需保证金超过账户权益。",
            RiskReason::SnapshotUnavailable => "账户 / 持仓快照不可用，保守拒绝下单。",
            RiskReason::SignalExpired => "信号已过有效期，拒绝提交。",
            RiskReason::SignalDuplicate => "重复信号，拒绝再次提交。",
        }
    }
}

/// 下单前风控请求。`reference_price` 用于市价单名义估算与价格偏离校验。
#[derive(Debug, Clone)]
pub struct RiskRequest {
    pub symbol: String,
    pub side: Side,
    pub qty: f64,
    pub entry: Option<f64>,
    pub reference_price: Option<f64>,
    pub leverage: f64,
    pub requested_slippage_bps: Option<f64>,
    pub min_notional: f64,
    /// 调用方根据客户端订单号 / 活动订单表判定为重复委托时置 true。
    pub duplicate_client_order_id: bool,
}

impl RiskRequest {
    /// 估算订单名义价值；价格或数量非法时返回 None。
    pub fn notional(&self) -> Option<f64> {
        let price = self.entry.or(self.reference_price)?;
        if !self.qty.is_finite() || self.qty <= 0.0 || !price.is_finite() || price <= 0.0 {
            return None;
        }
        Some(self.qty * price)
    }
}

/// 风控决策：`approved=false` 时 `reason` 必为拒绝原因；`warnings` 仅记录可继续交易的保守提示。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RiskDecision {
    pub approved: bool,
    pub reason: Option<RiskReason>,
    pub warnings: Vec<&'static str>,
}

impl RiskDecision {
    pub fn allow() -> Self {
        Self {
            approved: true,
            reason: None,
            warnings: Vec::new(),
        }
    }

    pub fn reject(reason: RiskReason) -> Self {
        Self {
            approved: false,
            reason: Some(reason),
            warnings: Vec::new(),
        }
    }
}

/// 统一风控检查接口。`RiskManager` 为默认实现；测试可提供桩实现。
pub trait RiskGate {
    fn check(&self, request: &RiskRequest, account: &Account) -> RiskDecision;
}

#[derive(Debug, Clone)]
pub struct RiskManager {
    limits: RiskLimits,
    kill_switch: bool,
    /// 限额检查开关。关闭后仅保留一键熔断（用于回测/自定义策略）。
    enabled: bool,
}

impl RiskManager {
    pub fn new(limits: RiskLimits) -> Self {
        Self {
            limits,
            kill_switch: false,
            enabled: true,
        }
    }

    /// 一键熔断：禁止所有新开仓/下单（撤单等风控动作由上层处理）。
    pub fn kill(&mut self) {
        self.kill_switch = true;
    }

    pub fn resume(&mut self) {
        self.kill_switch = false;
    }

    pub fn is_killed(&self) -> bool {
        self.kill_switch
    }

    /// 开启/关闭数值限额检查。熔断（kill switch）不受此开关影响，始终生效。
    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    pub fn limits(&self) -> &RiskLimits {
        &self.limits
    }

    /// 更新限额（调用方需保证数值合法）。
    pub fn set_limits(&mut self, limits: RiskLimits) {
        self.limits = limits;
    }

    /// 下单前校验。`order_notional` 为该笔订单的名义价值。
    pub fn approve(&self, order_notional: f64, account: &Account) -> Result<(), RiskError> {
        if self.kill_switch {
            return Err(RiskError::KillSwitchActive);
        }
        // 限额可在回测/自定义策略中关闭；熔断始终拦截。
        if !self.enabled {
            return Ok(());
        }
        if order_notional > self.limits.max_order_notional {
            return Err(RiskError::OrderNotionalTooLarge);
        }
        // 简化口径：新增名义价值叠加当前持仓；净持仓/对冲口径后续细化。
        if account.position_notional + order_notional > self.limits.max_position_notional {
            return Err(RiskError::PositionNotionalTooLarge);
        }
        if account.realized_pnl_today <= -self.limits.max_daily_loss {
            return Err(RiskError::DailyLossExceeded);
        }
        Ok(())
    }

    /// 账户 / 持仓快照可用性决策：网络、鉴权或读取失败导致状态未知时，保守拒绝下单。
    pub fn snapshot_decision(available: bool) -> RiskDecision {
        if available {
            RiskDecision::allow()
        } else {
            RiskDecision::reject(RiskReason::SnapshotUnavailable)
        }
    }

    fn evaluate(&self, request: &RiskRequest, account: &Account) -> RiskDecision {
        if self.kill_switch {
            return RiskDecision::reject(RiskReason::KillSwitchActive);
        }
        // 与历史行为一致：关闭数值限额后跳过敞口/杠杆等业务校验；熔断仍在上一步拦截。
        if !self.enabled {
            return RiskDecision::allow();
        }

        if let Err(input) = validate_order_inputs(request.qty, request.entry, request.min_notional)
        {
            return RiskDecision::reject(RiskReason::InvalidInput(input));
        }

        if request.duplicate_client_order_id {
            return RiskDecision::reject(RiskReason::DuplicateClientOrder);
        }

        let Some(notional) = request.notional() else {
            return RiskDecision::reject(RiskReason::InvalidInput(
                crate::validation::OrderInputError::NonFinitePrice,
            ));
        };

        if notional > self.limits.max_order_notional {
            return RiskDecision::reject(RiskReason::OrderNotionalTooLarge);
        }
        if account.position_notional + notional > self.limits.max_position_notional {
            return RiskDecision::reject(RiskReason::PositionNotionalTooLarge);
        }
        if account.realized_pnl_today <= -self.limits.max_daily_loss {
            return RiskDecision::reject(RiskReason::DailyLossExceeded);
        }

        if request.leverage > 0.0
            && self.limits.max_leverage > 0.0
            && request.leverage > self.limits.max_leverage
        {
            return RiskDecision::reject(RiskReason::LeverageTooHigh);
        }

        if request.leverage > 0.0 && account.equity > 0.0 {
            let margin = notional / request.leverage;
            if margin > account.equity {
                return RiskDecision::reject(RiskReason::MarginExceedsEquity);
            }
        }

        if let (Some(entry), Some(reference)) = (request.entry, request.reference_price) {
            if entry.is_finite() && reference.is_finite() && reference > 0.0 && entry > 0.0 {
                let deviation_bps = (entry - reference).abs() / reference * 10_000.0;
                if self.limits.max_price_deviation_bps > 0.0
                    && deviation_bps > self.limits.max_price_deviation_bps
                {
                    return RiskDecision::reject(RiskReason::PriceDeviationTooLarge);
                }
            }
        }

        if let Some(slippage) = request.requested_slippage_bps {
            if !slippage.is_finite() {
                return RiskDecision::reject(RiskReason::SlippageTooHigh);
            }
            if self.limits.max_slippage_bps > 0.0 && slippage > self.limits.max_slippage_bps {
                return RiskDecision::reject(RiskReason::SlippageTooHigh);
            }
        }

        RiskDecision::allow()
    }
}

impl RiskGate for RiskManager {
    fn check(&self, request: &RiskRequest, account: &Account) -> RiskDecision {
        self.evaluate(request, account)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::validation::OrderInputError;

    fn account(position: f64, pnl: f64) -> Account {
        Account {
            cash: 100_000.0,
            equity: 100_000.0,
            realized_pnl_today: pnl,
            position_notional: position,
        }
    }

    fn request(qty: f64, entry: Option<f64>) -> RiskRequest {
        RiskRequest {
            symbol: "BTCUSDT".to_string(),
            side: Side::Long,
            qty,
            entry,
            reference_price: None,
            leverage: 0.0,
            requested_slippage_bps: None,
            min_notional: 0.0,
            duplicate_client_order_id: false,
        }
    }

    #[test]
    fn approve_normal_order() {
        let rm = RiskManager::new(RiskLimits::default());
        assert!(rm.approve(1_000.0, &account(0.0, 0.0)).is_ok());
    }

    #[test]
    fn kill_switch_blocks() {
        let mut rm = RiskManager::new(RiskLimits::default());
        rm.kill();
        assert_eq!(
            rm.approve(100.0, &account(0.0, 0.0)).unwrap_err(),
            RiskError::KillSwitchActive
        );
        rm.resume();
        assert!(rm.approve(100.0, &account(0.0, 0.0)).is_ok());
    }

    #[test]
    fn order_too_large() {
        let rm = RiskManager::new(RiskLimits::default());
        assert_eq!(
            rm.approve(20_000.0, &account(0.0, 0.0)).unwrap_err(),
            RiskError::OrderNotionalTooLarge
        );
    }

    #[test]
    fn position_limit() {
        let rm = RiskManager::new(RiskLimits::default());
        // 单笔 5000 未超单笔限额，但 48000+5000=53000 超过持仓上限 50000。
        assert_eq!(
            rm.approve(5_000.0, &account(48_000.0, 0.0)).unwrap_err(),
            RiskError::PositionNotionalTooLarge
        );
    }

    #[test]
    fn daily_loss_blocks() {
        let rm = RiskManager::new(RiskLimits::default());
        assert_eq!(
            rm.approve(100.0, &account(0.0, -1_500.0)).unwrap_err(),
            RiskError::DailyLossExceeded
        );
    }

    #[test]
    fn disabled_limits_but_kill_switch_still_blocks() {
        let mut rm = RiskManager::new(RiskLimits::default());
        rm.set_enabled(false);
        // 限额关闭：大额、亏损都放行。
        assert!(rm.approve(999_999.0, &account(0.0, -999_999.0)).is_ok());
        // 但熔断仍然拦截。
        rm.kill();
        assert_eq!(
            rm.approve(1.0, &account(0.0, 0.0)).unwrap_err(),
            RiskError::KillSwitchActive
        );
    }

    #[test]
    fn risk_error_rejection_uses_forbidden_status_and_message() {
        let cases = [
            RiskError::KillSwitchActive,
            RiskError::OrderNotionalTooLarge,
            RiskError::PositionNotionalTooLarge,
            RiskError::DailyLossExceeded,
        ];
        for error in cases {
            let rejection = error.rejection();
            assert_eq!(rejection.status, 403);
            assert!(!rejection.message.is_empty());
        }
    }

    #[test]
    fn account_snapshot_constructor_preserves_position_and_pnl() {
        let account = Account::new(123.0, -45.0);
        assert_eq!(account.position_notional, 123.0);
        assert_eq!(account.realized_pnl_today, -45.0);
        assert_eq!(account.cash, 0.0);
        assert_eq!(account.equity, 0.0);
    }

    #[test]
    fn risk_request_notional_falls_back_to_reference_price() {
        let mut request = request(2.0, None);
        request.reference_price = Some(50.0);
        assert_eq!(request.notional(), Some(100.0));
    }

    #[test]
    fn unified_check_allows_normal_limit_order() {
        let rm = RiskManager::new(RiskLimits::default());
        let req = request(1.0, Some(1_000.0));
        assert!(rm.check(&req, &account(0.0, 0.0)).approved);
    }

    #[test]
    fn unified_check_rejects_invalid_input() {
        let rm = RiskManager::new(RiskLimits::default());
        let mut req = request(0.0, Some(100.0));
        let decision = rm.check(&req, &account(0.0, 0.0));
        assert!(!decision.approved);
        assert_eq!(
            decision.reason,
            Some(RiskReason::InvalidInput(OrderInputError::NonPositiveQty))
        );

        req = request(0.1, Some(f64::NAN));
        let decision = rm.check(&req, &account(0.0, 0.0));
        assert!(!decision.approved);
        assert_eq!(
            decision.reason,
            Some(RiskReason::InvalidInput(OrderInputError::NonFinitePrice))
        );
    }

    #[test]
    fn unified_check_rejects_duplicate_client_order() {
        let rm = RiskManager::new(RiskLimits::default());
        let mut req = request(1.0, Some(1_000.0));
        req.duplicate_client_order_id = true;
        let decision = rm.check(&req, &account(0.0, 0.0));
        assert!(!decision.approved);
        assert_eq!(decision.reason, Some(RiskReason::DuplicateClientOrder));
    }

    #[test]
    fn unified_check_rejects_excessive_leverage_and_margin() {
        let limits = RiskLimits {
            max_leverage: 5.0,
            ..Default::default()
        };
        let rm = RiskManager::new(limits);

        let mut req = request(1.0, Some(1_000.0));
        req.leverage = 10.0;
        let decision = rm.check(&req, &account(0.0, 0.0));
        assert!(!decision.approved);
        assert_eq!(decision.reason, Some(RiskReason::LeverageTooHigh));

        let rm = RiskManager::new(RiskLimits::default());
        req.leverage = 10.0;
        let mut low_equity = account(0.0, 0.0);
        low_equity.equity = 50.0;
        let decision = rm.check(&req, &low_equity);
        assert!(!decision.approved);
        assert_eq!(decision.reason, Some(RiskReason::MarginExceedsEquity));
    }

    #[test]
    fn unified_check_rejects_position_notional_overflow() {
        let rm = RiskManager::new(RiskLimits::default());
        let req = request(5.0, Some(1_000.0));
        let decision = rm.check(&req, &account(48_000.0, 0.0));
        assert!(!decision.approved);
        assert_eq!(decision.reason, Some(RiskReason::PositionNotionalTooLarge));
    }

    #[test]
    fn unified_check_rejects_daily_loss_breach() {
        let rm = RiskManager::new(RiskLimits::default());
        let req = request(1.0, Some(1_000.0));
        let decision = rm.check(&req, &account(0.0, -1_001.0));
        assert!(!decision.approved);
        assert_eq!(decision.reason, Some(RiskReason::DailyLossExceeded));
    }

    #[test]
    fn unified_check_rejects_order_below_min_notional() {
        let rm = RiskManager::new(RiskLimits::default());
        let mut req = request(0.01, Some(100.0));
        req.min_notional = 10.0;
        let decision = rm.check(&req, &account(0.0, 0.0));
        assert!(!decision.approved);
        assert_eq!(
            decision.reason,
            Some(RiskReason::InvalidInput(OrderInputError::NotionalBelowMin))
        );
    }

    #[test]
    fn unavailable_snapshot_is_conservatively_blocked() {
        assert!(RiskManager::snapshot_decision(true).approved);
        let blocked = RiskManager::snapshot_decision(false);
        assert!(!blocked.approved);
        assert_eq!(blocked.reason, Some(RiskReason::SnapshotUnavailable));
    }

    #[test]
    fn unified_check_rejects_price_deviation_and_slippage() {
        let limits = RiskLimits {
            max_price_deviation_bps: 10.0,
            max_slippage_bps: 20.0,
            ..Default::default()
        };
        let rm = RiskManager::new(limits);

        let mut req = request(1.0, Some(101.0));
        req.reference_price = Some(100.0);
        let decision = rm.check(&req, &account(0.0, 0.0));
        assert!(!decision.approved);
        assert_eq!(decision.reason, Some(RiskReason::PriceDeviationTooLarge));

        req.entry = Some(100.0);
        req.requested_slippage_bps = Some(30.0);
        let decision = rm.check(&req, &account(0.0, 0.0));
        assert!(!decision.approved);
        assert_eq!(decision.reason, Some(RiskReason::SlippageTooHigh));
    }

    #[test]
    fn unified_check_skips_optional_limits_when_disabled() {
        let rm = RiskManager::new(RiskLimits::default());
        let mut req = request(1.0, Some(101.0));
        req.reference_price = Some(100.0);
        req.requested_slippage_bps = Some(30.0);
        req.leverage = 20.0;
        let decision = rm.check(&req, &account(0.0, 0.0));
        assert!(decision.approved);
    }
}
