//! 交易规则校验。对应 Python `sim/engine.py` 与 `sim/config.py` 中的硬规则：
//! - 多头 tp1>entry 且 sl<entry；空头反之；
//! - TP1 盈亏比目标区间（默认 1.0–1.5）；
//! - TP1 最小点距 = MIN_TP1_ATR × ATR。
//!
//! 注意：Python 中 TP1 越界时是“移动止损”来把盈亏比拉回区间，而不是改 TP1；
//! 这里先提供判定函数，止损调整逻辑在引擎迁移时补齐。

use set_core::config::StrategyConfig;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LevelError {
    /// 方向错误：多头要求 tp1>entry、sl<entry（空头相反）。
    WrongDirection,
    /// 缺少 entry/sl/tp1 之一。
    MissingLevel,
    /// TP1 盈亏比不在目标区间。
    Tp1RrOutOfRange,
    /// TP1 距入场不足最小 ATR 倍数。
    Tp1TooClose,
}

/// 校验入场/止损/止盈的方向关系。
pub fn check_direction(
    side: crate::types::Side,
    entry: f64,
    sl: f64,
    tp1: f64,
) -> Result<(), LevelError> {
    if !entry.is_finite() || !sl.is_finite() || !tp1.is_finite() {
        return Err(LevelError::MissingLevel);
    }
    let ok = match side {
        crate::types::Side::Long => tp1 > entry && sl < entry,
        crate::types::Side::Short => tp1 < entry && sl > entry,
    };
    if ok {
        Ok(())
    } else {
        Err(LevelError::WrongDirection)
    }
}

/// TP1 盈亏比 R = |tp1-entry| / |entry-sl|。风险为 0 时返回 None。
pub fn tp1_r_multiple(entry: f64, sl: f64, tp1: f64) -> Option<f64> {
    let risk = (entry - sl).abs();
    if risk <= 0.0 {
        return None;
    }
    Some((tp1 - entry).abs() / risk)
}

/// TP1 盈亏比是否落在目标区间（默认 1.0–1.5）。
pub fn tp1_r_in_range(r: f64, cfg: &StrategyConfig) -> bool {
    // Python 目标为 1.0–1.5；上下限目前未单独配置，使用常量。
    let _ = cfg;
    (1.0..=1.5).contains(&r)
}

/// TP1 与入场的距离是否达到最小 ATR 倍数。
pub fn tp1_distance_ok(
    side: crate::types::Side,
    entry: f64,
    tp1: f64,
    atr: f64,
    cfg: &StrategyConfig,
) -> bool {
    if !atr.is_finite() || atr <= 0.0 {
        return false;
    }
    let dist = match side {
        crate::types::Side::Long => tp1 - entry,
        crate::types::Side::Short => entry - tp1,
    };
    dist >= cfg.min_tp1_atr * atr
}

/// 下单规则开关与参数。默认与 Python 版一致：方向校验、TP2 顺序、
/// TP1 盈亏比区间（1.0–1.5）、最小 ATR 点距全部开启。
///
/// 关闭某一项后，对应约束不再报错/不再自动修正；这是给回测与自定义策略的
/// 逃生口。注意：价格有限性、非零风险等基础合法性始终保留。
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct RulePolicy {
    /// 校验多空方向（多头 tp1>entry、sl<entry；空头相反）。
    pub enforce_direction: bool,
    /// 把 TP1 盈亏比夹到 [`RulePolicy::rr_min`]..[`RulePolicy::rr_max`]（移动止损）。
    pub enforce_rr: bool,
    /// 保证 TP2 比 TP1 更远（多头 tp2>=tp1，空头 tp2<=tp1）。
    pub enforce_tp2_order: bool,
    /// 校验 TP1 距入场至少 `min_tp1_atr * ATR`（仅拒绝，不自动改价）。
    pub enforce_min_tp1_distance: bool,
    pub rr_min: f64,
    pub rr_max: f64,
    pub min_tp1_atr: f64,
}

impl Default for RulePolicy {
    fn default() -> Self {
        Self {
            enforce_direction: true,
            enforce_rr: true,
            enforce_tp2_order: true,
            enforce_min_tp1_distance: true,
            rr_min: 1.0,
            rr_max: 1.5,
            min_tp1_atr: 3.0,
        }
    }
}

impl RulePolicy {
    /// 全部关闭（仅保留基础合法性），用于完全自定义的策略/回测。
    pub fn permissive() -> Self {
        Self {
            enforce_direction: false,
            enforce_rr: false,
            enforce_tp2_order: false,
            enforce_min_tp1_distance: false,
            ..Default::default()
        }
    }
}

/// 规则对价位做的一次自动修正（用于日志/复盘）。
#[derive(Debug, Clone, PartialEq)]
pub enum RuleAdjustment {
    /// 止损被移动以满足盈亏比区间。
    SlMoved {
        from: f64,
        to: f64,
        reason: &'static str,
    },
    /// TP2 被夹到不劣于 TP1。
    Tp2Clamped { from: f64, to: f64 },
}

/// 经规则处理后的价位。
#[derive(Debug, Clone, PartialEq)]
pub struct EnforcedLevels {
    pub sl: f64,
    pub tp1: f64,
    pub tp2: f64,
    pub adjustments: Vec<RuleAdjustment>,
}

/// 按 [`RulePolicy`] 校验并修正一单的价位。
///
/// 与 Python `rules.enforce` 对应：TP1 与入场价不改，只移动止损；
/// 方向/盈亏比/TP2 顺序可通过开关关闭。
pub fn enforce_levels(
    side: crate::types::Side,
    entry: f64,
    mut sl: f64,
    tp1: f64,
    mut tp2: f64,
    atr: f64,
    policy: &RulePolicy,
) -> Result<EnforcedLevels, LevelError> {
    if ![entry, sl, tp1, tp2].iter().all(|x| x.is_finite()) {
        return Err(LevelError::MissingLevel);
    }

    let mut adjustments = Vec::new();

    if policy.enforce_direction {
        check_direction(side, entry, sl, tp1)?;
    }

    if policy.enforce_tp2_order {
        let fixed = match side {
            crate::types::Side::Long if tp2 < tp1 => tp1,
            crate::types::Side::Short if tp2 > tp1 => tp1,
            _ => tp2,
        };
        if (fixed - tp2).abs() > f64::EPSILON {
            adjustments.push(RuleAdjustment::Tp2Clamped {
                from: tp2,
                to: fixed,
            });
            tp2 = fixed;
        }
    }

    if policy.enforce_rr {
        let risk = (entry - sl).abs();
        if risk <= 0.0 {
            return Err(LevelError::MissingLevel);
        }
        let reward = (tp1 - entry).abs();
        let rr = reward / risk;
        if rr < policy.rr_min || rr > policy.rr_max {
            let target = if rr < policy.rr_min {
                policy.rr_min
            } else {
                policy.rr_max
            };
            let new_risk = reward / target;
            let new_sl = match side {
                crate::types::Side::Long => entry - new_risk,
                crate::types::Side::Short => entry + new_risk,
            };
            adjustments.push(RuleAdjustment::SlMoved {
                from: sl,
                to: new_sl,
                reason: if rr < policy.rr_min {
                    "rr_below_min"
                } else {
                    "rr_above_max"
                },
            });
            sl = new_sl;
        }
    }

    if policy.enforce_min_tp1_distance
        && !tp1_distance_ok(
            side,
            entry,
            tp1,
            atr,
            &StrategyConfig {
                min_tp1_atr: policy.min_tp1_atr,
                ..StrategyConfig::default()
            },
        )
    {
        return Err(LevelError::Tp1TooClose);
    }

    Ok(EnforcedLevels {
        sl,
        tp1,
        tp2,
        adjustments,
    })
}

/// 最小 TP1 点距检查（受开关控制）。
pub fn min_distance_ok(
    side: crate::types::Side,
    entry: f64,
    tp1: f64,
    atr: f64,
    policy: &RulePolicy,
) -> bool {
    if !policy.enforce_min_tp1_distance {
        return true;
    }
    tp1_distance_ok(
        side,
        entry,
        tp1,
        atr,
        &StrategyConfig {
            min_tp1_atr: policy.min_tp1_atr,
            ..StrategyConfig::default()
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::Side;

    fn cfg() -> StrategyConfig {
        StrategyConfig::default()
    }

    #[test]
    fn long_direction_ok() {
        assert!(check_direction(Side::Long, 100.0, 97.0, 104.0).is_ok());
    }

    #[test]
    fn long_wrong_direction_rejected() {
        assert_eq!(
            check_direction(Side::Long, 100.0, 103.0, 104.0).unwrap_err(),
            LevelError::WrongDirection
        );
    }

    #[test]
    fn short_direction_ok() {
        assert!(check_direction(Side::Short, 100.0, 103.0, 96.0).is_ok());
    }

    #[test]
    fn rr_calculation() {
        // entry=100, sl=97 (risk 3), tp1=104 (reward 4) -> 1.333
        let r = tp1_r_multiple(100.0, 97.0, 104.0).unwrap();
        assert!((r - 4.0 / 3.0).abs() < 1e-9);
        assert!(tp1_r_in_range(r, &cfg()));
    }

    #[test]
    fn rr_out_of_range() {
        let r = tp1_r_multiple(100.0, 99.0, 104.0).unwrap(); // 4.0
        assert!(!tp1_r_in_range(r, &cfg()));
    }

    #[test]
    fn min_tp1_distance() {
        let c = cfg(); // min_tp1_atr = 3.0
                       // atr=1, 需要至少 3 点；tp1=103 恰好满足
        assert!(tp1_distance_ok(Side::Long, 100.0, 103.0, 1.0, &c));
        assert!(!tp1_distance_ok(Side::Long, 100.0, 102.9, 1.0, &c));
    }

    #[test]
    fn zero_atr_rejected() {
        assert!(!tp1_distance_ok(Side::Long, 100.0, 110.0, 0.0, &cfg()));
    }

    #[test]
    fn enforce_rr_too_high_moves_sl() {
        // entry=100, tp1=103(reward3), sl=99(risk1, rr3) -> 拉远止损到 rr1.5
        let out = enforce_levels(
            Side::Long,
            100.0,
            99.0,
            103.0,
            105.0,
            0.1,
            &RulePolicy::default(),
        )
        .unwrap();
        assert!((out.sl - 98.0).abs() < 1e-9); // risk=2
        assert_eq!(out.tp1, 103.0);
        assert!(matches!(out.adjustments[0], RuleAdjustment::SlMoved { .. }));
    }

    #[test]
    fn enforce_rr_too_low_moves_sl_closer() {
        // entry=100, tp1=102(reward2), sl=96(risk4, rr0.5) -> 拉近止损到 rr1.0
        let out = enforce_levels(
            Side::Long,
            100.0,
            96.0,
            102.0,
            104.0,
            0.1,
            &RulePolicy::default(),
        )
        .unwrap();
        assert!((out.sl - 98.0).abs() < 1e-9); // risk=2
    }

    #[test]
    fn tp2_order_clamped() {
        // 多头 tp2<tp1 时夹到 tp1。
        let out = enforce_levels(
            Side::Long,
            100.0,
            98.0,
            103.0,
            102.0,
            1.0,
            &RulePolicy::default(),
        )
        .unwrap();
        assert_eq!(out.tp2, 103.0);
        assert!(matches!(
            out.adjustments[0],
            RuleAdjustment::Tp2Clamped { .. }
        ));
    }

    #[test]
    fn disabled_rules_leave_levels_untouched() {
        let p = RulePolicy::permissive();
        // 方向错误、rr 越界、tp2 倒挂，全部不报错也不修正。
        let out = enforce_levels(Side::Long, 100.0, 103.0, 97.0, 96.0, 1.0, &p).unwrap();
        assert_eq!(out.sl, 103.0);
        assert_eq!(out.tp1, 97.0);
        assert_eq!(out.tp2, 96.0);
        assert!(out.adjustments.is_empty());
    }

    #[test]
    fn direction_check_still_errors_when_enabled() {
        let p = RulePolicy::default();
        assert!(matches!(
            enforce_levels(Side::Long, 100.0, 103.0, 104.0, 105.0, 1.0, &p),
            Err(LevelError::WrongDirection)
        ));
    }

    #[test]
    fn min_distance_toggle() {
        let mut p = RulePolicy::default();
        // atr=1, 距离 2 < 3 倍 -> 拒绝。
        assert!(!min_distance_ok(Side::Long, 100.0, 102.0, 1.0, &p));
        p.enforce_min_tp1_distance = false;
        assert!(min_distance_ok(Side::Long, 100.0, 102.0, 1.0, &p));
    }
}
