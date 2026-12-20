//! 异常恢复骨架：风控快照、本地状态缺口报告与离线重试边界。
//!
//! 本模块只定义纯状态与决策规则，不发起网络请求、不等待真实 IO。真实网络错误分类、
//! 服务端幂等补偿、双向成交对账和交易所反向重建，需在可联网环境联调验证。

use crate::risk::{RiskLimits, RiskManager};

/// 网络 / 请求失败类别。鉴权与参数错误默认不重试，避免重复提交或扩大锁定风险。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NetworkErrorClass {
    Timeout,
    ConnectionUnavailable,
    RateLimited,
    AuthRejected,
    ValidationRejected,
    Unknown,
}

/// 离线重试策略；退避时间为上限边界，实际 sleep / 调度由上层异步运行时决定。
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct RetryPolicy {
    pub max_attempts: u32,
    pub initial_backoff_ms: u64,
    pub max_backoff_ms: u64,
    pub retry_timeout: bool,
    pub retry_connection_unavailable: bool,
    pub retry_rate_limited: bool,
    pub retry_auth: bool,
    pub retry_validation: bool,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            max_attempts: 3,
            initial_backoff_ms: 500,
            max_backoff_ms: 5_000,
            retry_timeout: true,
            retry_connection_unavailable: true,
            retry_rate_limited: true,
            retry_auth: false,
            retry_validation: false,
        }
    }
}

impl RetryPolicy {
    /// `attempt` 为当前已失败次数（从 1 开始）；超过最大次数或类别不可重试时返回 `false`。
    pub fn should_retry(&self, class: NetworkErrorClass, attempt: u32) -> bool {
        if attempt == 0 || attempt >= self.max_attempts {
            return false;
        }
        match class {
            NetworkErrorClass::Timeout => self.retry_timeout,
            NetworkErrorClass::ConnectionUnavailable => self.retry_connection_unavailable,
            NetworkErrorClass::RateLimited => self.retry_rate_limited,
            NetworkErrorClass::AuthRejected => self.retry_auth,
            NetworkErrorClass::ValidationRejected => self.retry_validation,
            NetworkErrorClass::Unknown => false,
        }
    }

    /// 指数退避并封顶；非法初始 / 上限由上层配置校验，这里只做饱和运算。
    pub fn backoff_ms(&self, attempt: u32) -> u64 {
        let attempt = attempt.max(1);
        let scale = 2u64.saturating_pow(attempt.saturating_sub(1));
        let raw = self.initial_backoff_ms.saturating_mul(scale);
        raw.min(self.max_backoff_ms.max(self.initial_backoff_ms))
    }
}

/// 可持久化的风控状态快照；重启后用于恢复限额、开关与熔断状态。
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct RiskSnapshot {
    pub kill_switch: bool,
    pub enabled: bool,
    pub limits: RiskLimits,
}

impl From<&RiskManager> for RiskSnapshot {
    fn from(manager: &RiskManager) -> Self {
        Self {
            kill_switch: manager.is_killed(),
            enabled: manager.is_enabled(),
            limits: manager.limits().clone(),
        }
    }
}

impl RiskSnapshot {
    /// 将快照写回风控管理器；熔断优先恢复，不会把已被人工开启的熔断自动解除。
    pub fn restore(&self, manager: &mut RiskManager) {
        manager.set_limits(self.limits.clone());
        manager.set_enabled(self.enabled);
        if self.kill_switch {
            manager.kill();
        } else {
            manager.resume();
        }
    }
}

/// 启动恢复检查结果。存在活动委托、持仓或成交缺口时进入失败保守拒绝状态，
/// 不允许仅凭本地缓存自动补单或恢复实盘新开仓。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RecoveryReport {
    pub restored: bool,
    pub missing_active_orders: usize,
    pub missing_position: bool,
    pub missing_fills: usize,
    pub fail_closed: bool,
    pub message: String,
}

impl RecoveryReport {
    pub fn new(missing_active_orders: usize, missing_position: bool, missing_fills: usize) -> Self {
        let restored = missing_active_orders == 0 && !missing_position && missing_fills == 0;
        let fail_closed = !restored;
        let message = if restored {
            "本地订单、持仓与成交状态完整，可继续离线模拟检查。".to_string()
        } else {
            "本地状态存在缺口；保守拒绝自动新开仓，需人工核对交易所委托与成交后再恢复。".to_string()
        };
        Self {
            restored,
            missing_active_orders,
            missing_position,
            missing_fills,
            fail_closed,
            message,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_policy_retries_transient_errors_but_not_auth_or_validation() {
        let policy = RetryPolicy::default();
        assert!(policy.should_retry(NetworkErrorClass::Timeout, 1));
        assert!(policy.should_retry(NetworkErrorClass::ConnectionUnavailable, 1));
        assert!(policy.should_retry(NetworkErrorClass::RateLimited, 2));
        assert!(!policy.should_retry(NetworkErrorClass::AuthRejected, 1));
        assert!(!policy.should_retry(NetworkErrorClass::ValidationRejected, 1));
        assert!(!policy.should_retry(NetworkErrorClass::Unknown, 1));
        assert!(!policy.should_retry(NetworkErrorClass::Timeout, 3));
    }

    #[test]
    fn backoff_is_capped_and_saturating() {
        let policy = RetryPolicy::default();
        assert_eq!(policy.backoff_ms(1), 500);
        assert_eq!(policy.backoff_ms(2), 1_000);
        assert_eq!(policy.backoff_ms(10), 5_000);
    }

    #[test]
    fn risk_snapshot_restores_kill_switch_and_limits() {
        let mut manager = RiskManager::new(RiskLimits::default());
        manager.kill();
        manager.set_limits(RiskLimits {
            max_order_notional: 800.0,
            ..RiskLimits::default()
        });

        let snapshot = RiskSnapshot::from(&manager);
        let mut restored = RiskManager::new(RiskLimits::default());
        snapshot.restore(&mut restored);

        assert!(restored.is_killed());
        assert_eq!(restored.limits().max_order_notional, 800.0);
    }

    #[test]
    fn missing_position_or_fills_marks_fail_closed() {
        let complete = RecoveryReport::new(0, false, 0);
        assert!(complete.restored);
        assert!(!complete.fail_closed);

        let gap = RecoveryReport::new(1, true, 3);
        assert!(!gap.restored);
        assert!(gap.fail_closed);
        assert_eq!(gap.missing_active_orders, 1);
        assert!(gap.missing_position);
        assert_eq!(gap.missing_fills, 3);
    }
}
