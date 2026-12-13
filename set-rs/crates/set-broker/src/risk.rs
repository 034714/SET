//! 风控：下单前限额检查与一键熔断（Kill Switch）。
//!
//! 这是真实交易的强制安全层。默认限额应保守；实盘前需结合账户规模、
//! 品种波动率与交易所规则校准。

use crate::types::Account;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RiskLimits {
    /// 单笔订单名义价值上限（按入场价 × 数量）。
    pub max_order_notional: f64,
    /// 累计持仓名义价值上限（含本笔新增）。
    pub max_position_notional: f64,
    /// 当日最大亏损（正数）；当日已实现盈亏 <= -该值时禁止新开仓。
    pub max_daily_loss: f64,
}

impl Default for RiskLimits {
    fn default() -> Self {
        Self {
            max_order_notional: 10_000.0,
            max_position_notional: 50_000.0,
            max_daily_loss: 1_000.0,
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
}

#[cfg(test)]
mod tests {
    use super::*;

    fn account(position: f64, pnl: f64) -> Account {
        Account {
            cash: 100_000.0,
            equity: 100_000.0,
            realized_pnl_today: pnl,
            position_notional: position,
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
}
