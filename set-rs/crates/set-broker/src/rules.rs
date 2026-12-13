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
}
