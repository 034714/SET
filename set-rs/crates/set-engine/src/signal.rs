//! 统一交易信号结构与信号级校验。
//!
//! EMA 基线、规则脚本与 AI 决策都通过同一套 [`Signal`] 契约进入引擎；信号只描述
//! 方向、价位、仓位建议与元数据，**不直接调用任何真实交易所私有下单接口**。
//! 真实合约订单只能由 Web 层在凭据开关、二次确认、风控与幂等校验通过后人工提交；
//! 本结构在 PaperBroker 闭环中用于产生本地模拟订单草稿。
//!
//! 风控限额 / 熔断 / 敞口口径复用 `set-broker` 的 [`RiskManager`](set_broker::RiskManager) /
//! [`RiskGate`](set_broker::RiskGate) / [`RiskReason`](set_broker::RiskReason)；本模块只做
//! 信号自身的有效期、重复与输入合法性检查，不另起一套限额逻辑。

use serde::{Deserialize, Serialize};
use set_broker::{OrderInputError, RiskReason, Side};

/// 信号来源：确定性 EMA 基线。
pub const SOURCE_EMA: &str = "ema";
/// 信号来源：规则脚本 / 历史决策回放。
pub const SOURCE_RULE: &str = "rule";
/// 信号来源：LLM AI 决策（可插拔来源，模型调用不在撮合层内硬编码）。
pub const SOURCE_AI: &str = "ai";

/// 统一交易信号。
///
/// `exchange` 为公共行情 / 合约短码；本地纸面模拟使用 `local`。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Signal {
    /// 行情 / 合约短码；Paper 闭环为 `local`。
    pub exchange: String,
    /// 合约 / 交易对规范字符串。
    pub symbol: String,
    pub side: Side,
    /// 显式入场价；`None` 表示以下一根开盘价成交。
    pub entry: Option<f64>,
    /// 止损价。
    pub stop_loss: Option<f64>,
    /// 第一止盈价。
    pub take_profit_1: Option<f64>,
    /// 第二止盈价。
    pub take_profit_2: Option<f64>,
    /// 数量 / 仓位建议；`None` 时使用引擎默认配置数量。
    pub quantity: Option<f64>,
    /// 模型 / 策略置信度（0~1，可选）。
    pub confidence: Option<f64>,
    /// 信号生成时间（秒）。
    pub created_at: i64,
    /// 有效期截止时间（秒）；`None` 表示不设过期约束。
    pub expires_at: Option<i64>,
    /// 信号来源：`ema` / `rule` / `ai`。
    pub source: String,
    /// 模型名称（仅 AI 来源携带）。
    pub model: Option<String>,
    /// 信号理由（可写入经验卡 / 日志）。
    pub reason: String,
    /// 当根 ATR；价位缺失时由引擎按 ATR 推导止损 / 止盈，也用于规则校验。
    #[serde(default)]
    pub atr: f64,
}

impl Signal {
    /// 构造一条信号；`source` 取 [`SOURCE_EMA`] / [`SOURCE_RULE`] / [`SOURCE_AI`]。
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        exchange: impl Into<String>,
        symbol: impl Into<String>,
        side: Side,
        entry: Option<f64>,
        stop_loss: Option<f64>,
        take_profit_1: Option<f64>,
        take_profit_2: Option<f64>,
        quantity: Option<f64>,
        confidence: Option<f64>,
        created_at: i64,
        expires_at: Option<i64>,
        source: impl Into<String>,
        model: Option<String>,
        reason: impl Into<String>,
        atr: f64,
    ) -> Self {
        Self {
            exchange: exchange.into(),
            symbol: symbol.into(),
            side,
            entry,
            stop_loss,
            take_profit_1,
            take_profit_2,
            quantity,
            confidence,
            created_at,
            expires_at,
            source: source.into(),
            model,
            reason: reason.into(),
            atr,
        }
    }

    /// 是否为 AI 来源。
    pub fn is_ai(&self) -> bool {
        self.source == SOURCE_AI
    }

    /// 信号是否已过期（当前时间晚于 `expires_at`）。
    pub fn is_expired(&self, now: i64) -> bool {
        matches!(self.expires_at, Some(until) if now > until)
    }

    /// 信号身份键：用于重复信号识别（同来源 / 交易对 / 方向 / 价位 / 理由）。
    pub fn identity_key(&self) -> String {
        let price = |v: &Option<f64>| v.map(|p| format!("{p:.10}")).unwrap_or_else(|| "-".into());
        format!(
            "{}|{}|{:?}|{}|{}|{}|{}|{}",
            self.source,
            self.symbol,
            self.side,
            price(&self.entry),
            price(&self.stop_loss),
            price(&self.take_profit_1),
            price(&self.take_profit_2),
            self.reason,
        )
    }

    /// 信号自身校验：有效期、数量 / 价位有限性与符号。
    ///
    /// 限额、熔断、敞口等业务风控由注入的风控闸门复用 `set-broker` 完成，不在此重复。
    pub fn validate(&self, now: i64) -> Result<(), SignalReject> {
        if self.symbol.trim().is_empty() {
            return Err(SignalReject::InvalidInput(OrderInputError::NonPositiveQty));
        }
        if self.is_expired(now) {
            return Err(SignalReject::Risk(RiskReason::SignalExpired));
        }
        if let Some(qty) = self.quantity {
            if !qty.is_finite() {
                return Err(SignalReject::InvalidInput(OrderInputError::NonFiniteQty));
            }
            if qty <= 0.0 {
                return Err(SignalReject::InvalidInput(OrderInputError::NonPositiveQty));
            }
        }
        for price in [
            self.entry,
            self.stop_loss,
            self.take_profit_1,
            self.take_profit_2,
        ] {
            if let Some(p) = price {
                if !p.is_finite() {
                    return Err(SignalReject::InvalidInput(OrderInputError::NonFinitePrice));
                }
                if p <= 0.0 {
                    return Err(SignalReject::InvalidInput(
                        OrderInputError::NonPositivePrice,
                    ));
                }
            }
        }
        if let Some(conf) = self.confidence {
            if !conf.is_finite() || !(0.0..=1.0).contains(&conf) {
                return Err(SignalReject::InvalidInput(OrderInputError::NonPositiveQty));
            }
        }
        Ok(())
    }
}

/// 信号被拒绝的结构化原因。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SignalReject {
    /// 风控闸门拒绝（限额 / 熔断 / 敞口 / 快照不可用等，复用 broker 口径）。
    Risk(RiskReason),
    /// 数量 / 价位 / 置信度非法。
    InvalidInput(OrderInputError),
    /// 引擎非空闲（已有持仓、挂单或待成交信号）。
    NotIdle,
    /// 重复信号。
    Duplicate,
}

impl SignalReject {
    /// 机器可读的原因类别（供 API 响应 / 状态字段展示）。
    pub fn kind(&self) -> &'static str {
        match self {
            SignalReject::Risk(RiskReason::KillSwitchActive) => "kill_switch",
            SignalReject::Risk(RiskReason::OrderNotionalTooLarge) => "order_notional_too_large",
            SignalReject::Risk(RiskReason::PositionNotionalTooLarge) => {
                "position_notional_too_large"
            }
            SignalReject::Risk(RiskReason::DailyLossExceeded) => "daily_loss_exceeded",
            SignalReject::Risk(RiskReason::InvalidInput(_)) => "invalid_input",
            SignalReject::Risk(RiskReason::DuplicateClientOrder) => "duplicate_client_order",
            SignalReject::Risk(RiskReason::LeverageTooHigh) => "leverage_too_high",
            SignalReject::Risk(RiskReason::PriceDeviationTooLarge) => "price_deviation_too_large",
            SignalReject::Risk(RiskReason::SlippageTooHigh) => "slippage_too_high",
            SignalReject::Risk(RiskReason::MarginExceedsEquity) => "margin_exceeds_equity",
            SignalReject::Risk(RiskReason::SnapshotUnavailable) => "snapshot_unavailable",
            SignalReject::Risk(RiskReason::SignalExpired) => "signal_expired",
            SignalReject::Risk(RiskReason::SignalDuplicate) => "signal_duplicate",
            SignalReject::InvalidInput(_) => "invalid_input",
            SignalReject::NotIdle => "not_idle",
            SignalReject::Duplicate => "duplicate_signal",
        }
    }

    /// 可读拒绝原因。
    pub fn message(&self) -> String {
        match self {
            SignalReject::Risk(reason) => reason.message().to_string(),
            SignalReject::InvalidInput(err) => format!("信号输入不合法: {err:?}"),
            SignalReject::NotIdle => "引擎已有持仓 / 挂单 / 待成交信号，忽略新信号。".to_string(),
            SignalReject::Duplicate => "重复信号，拒绝再次提交。".to_string(),
        }
    }
}

/// 信号注入结果：`accepted=true` 时信号进入待成交队列；否则携带结构化拒绝原因。
#[derive(Debug, Clone, PartialEq)]
pub struct SignalOutcome {
    pub accepted: bool,
    pub reject: Option<SignalReject>,
    pub message: String,
}

impl SignalOutcome {
    pub fn accepted() -> Self {
        Self {
            accepted: true,
            reject: None,
            message: "信号已接受，等待下一根 K 线成交。".to_string(),
        }
    }

    pub fn rejected(reject: SignalReject) -> Self {
        let message = reject.message();
        Self {
            accepted: false,
            reject: Some(reject),
            message,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(side: Side, source: &str) -> Signal {
        Signal::new(
            "local",
            "BTCUSDT",
            side,
            Some(100.0),
            Some(98.0),
            Some(102.0),
            Some(104.0),
            Some(0.1),
            Some(0.8),
            1_700_000_000,
            Some(1_700_000_900),
            source,
            None,
            "测试信号",
            1.0,
        )
    }

    #[test]
    fn valid_signal_passes_validation() {
        let sig = sample(Side::Long, SOURCE_AI);
        assert!(sig.validate(1_700_000_000).is_ok());
        assert!(!sig.is_expired(1_700_000_000));
    }

    #[test]
    fn expired_signal_is_rejected() {
        let mut sig = sample(Side::Long, SOURCE_EMA);
        sig.expires_at = Some(1_700_000_000);
        assert!(sig.is_expired(1_700_000_001));
        let err = sig.validate(1_700_000_001).unwrap_err();
        assert_eq!(err, SignalReject::Risk(RiskReason::SignalExpired));
    }

    #[test]
    fn invalid_qty_and_price_are_rejected() {
        let mut sig = sample(Side::Short, SOURCE_RULE);
        sig.quantity = Some(f64::NAN);
        assert!(matches!(
            sig.validate(1_700_000_000),
            Err(SignalReject::InvalidInput(OrderInputError::NonFiniteQty))
        ));

        let mut sig = sample(Side::Short, SOURCE_RULE);
        sig.entry = Some(-1.0);
        assert!(matches!(
            sig.validate(1_700_000_000),
            Err(SignalReject::InvalidInput(
                OrderInputError::NonPositivePrice
            ))
        ));
    }

    #[test]
    fn identity_key_is_stable_for_equal_signal() {
        let a = sample(Side::Long, SOURCE_AI);
        let mut b = sample(Side::Long, SOURCE_AI);
        b.model = Some("gpt-test".to_string());
        assert_eq!(a.identity_key(), b.identity_key());
    }
}
