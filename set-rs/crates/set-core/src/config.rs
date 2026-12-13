//! 全局参数与数据路径。对应 Python `sim/config.py`。
//!
//! 与 Python 的差异：
//! - 数据路径支持 `SET_M15_PATH / SET_H1_PATH / SET_TICK_DIR` 环境变量覆盖；
//! - 不再使用模块级可变全局，`set_timeframe` 改为返回新的 [`Timeframe`]，
//!   避免并发回测/实盘互相污染（Python 中 `set_timeframe` 会改写全局）。

use std::path::PathBuf;

/// 本地行情数据路径。默认值与 Python 保持一致（Windows 路径）。
#[derive(Debug, Clone)]
pub struct DataPaths {
    pub m15: PathBuf,
    pub h1: PathBuf,
    pub tick_dir: PathBuf,
}

impl Default for DataPaths {
    fn default() -> Self {
        Self {
            m15: PathBuf::from(r"D:\MT5_K线数据\XAUUSD_M15.parquet"),
            h1: PathBuf::from(r"D:\MT5_K线数据\XAUUSD_H1.parquet"),
            tick_dir: PathBuf::from(r"D:\MT5_tick数据\tickmonths"),
        }
    }
}

impl DataPaths {
    pub fn from_env() -> Self {
        let mut p = Self::default();
        if let Ok(v) = std::env::var("SET_M15_PATH") {
            if !v.is_empty() {
                p.m15 = PathBuf::from(v);
            }
        }
        if let Ok(v) = std::env::var("SET_H1_PATH") {
            if !v.is_empty() {
                p.h1 = PathBuf::from(v);
            }
        }
        if let Ok(v) = std::env::var("SET_TICK_DIR") {
            if !v.is_empty() {
                p.tick_dir = PathBuf::from(v);
            }
        }
        p
    }
}

/// 当前周期与自动配对的大周期（秒数 + 显示标签）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timeframe {
    pub base_secs: u64,
    pub high_secs: u64,
    pub base_label: &'static str,
    pub high_label: &'static str,
}

/// 基础周期 -> 大周期（对应 Python `TF_PAIR`）。
pub fn high_interval(base: &str) -> &'static str {
    match base {
        "1m" => "15m",
        "5m" => "30m",
        "15m" => "1h",
        "30m" => "2h",
        "1h" => "4h",
        "4h" => "1d",
        _ => "1h",
    }
}

/// 周期秒数（对应 Python `TF_SECONDS`）。
pub fn interval_seconds(interval: &str) -> Option<u64> {
    Some(match interval {
        "1m" => 60,
        "5m" => 300,
        "15m" => 900,
        "30m" => 1800,
        "1h" => 3600,
        "2h" => 7200,
        "4h" => 14400,
        "1d" => 86400,
        _ => return None,
    })
}

/// 由基础周期构造 [`Timeframe`]；未知周期回退到 15m/1h。
///
/// 标签口径与 Python `set_timeframe` 一致：运行期 `BASE_TF_LABEL` 直接取
/// 区间 ID（如 `15m`、`1h`）；仅模块初始默认值为 `M15`/`H1`。
pub fn timeframe_for(base: &str) -> Timeframe {
    let high = high_interval(base);
    let base_secs = interval_seconds(base).unwrap_or(900);
    let high_secs = interval_seconds(high).unwrap_or(3600);
    Timeframe {
        base_secs,
        high_secs,
        base_label: interval_label(base),
        high_label: high,
    }
}

fn interval_label(interval: &str) -> &'static str {
    match interval {
        "1m" => "1m",
        "5m" => "5m",
        "15m" => "15m",
        "30m" => "30m",
        "1h" => "1h",
        "2h" => "2h",
        "4h" => "4h",
        "1d" => "1d",
        _ => "15m",
    }
}

/// 一局策略参数。字段与 Python `sim/config.py` 一一对应，默认值保持不变。
#[derive(Debug, Clone, PartialEq)]
pub struct StrategyConfig {
    // 一局流程
    pub warmup_bars: usize,
    pub max_bars: usize,
    pub atr_period: usize,
    pub atr_mult: f64,
    pub min_tp1_atr: f64,
    pub max_tp1_retry: usize,
    pub zone_leave_atr: f64,
    pub context_bars: usize,
    pub h1_context_bars: usize,
    pub rezone_leave_atr: f64,
    pub max_rezone: usize,
    pub skip_min: usize,
    pub skip_max: usize,
    pub max_skip: usize,

    // 经验卡
    pub cards_per_side: usize,
    pub card_win_r: f64,
    pub card_loss_r: f64,
    pub compress_trigger: usize,
    pub compress_keep: usize,
    pub overlap_exclude_days: i64,
    pub card_hist_bars: usize,
    pub card_raw_bars: usize,
    pub card_pivot_atr: f64,
    pub card_pivot_max: usize,
    pub card_vol_spike: f64,
    pub card_vol_max: usize,
    pub card_after_max: usize,

    // 成本（bp = 0.01%）
    pub spread_bps: f64,
    pub slippage_bps: f64,
    pub commission_bps: f64,
    pub use_tick_for_same_bar: bool,
}

impl Default for StrategyConfig {
    fn default() -> Self {
        Self {
            warmup_bars: 200,
            max_bars: 80,
            atr_period: 14,
            atr_mult: 0.75,
            min_tp1_atr: 3.0,
            max_tp1_retry: 2,
            zone_leave_atr: 1.0,
            context_bars: 100,
            h1_context_bars: 80,
            rezone_leave_atr: 2.0,
            max_rezone: 3,
            skip_min: 5,
            skip_max: 50,
            max_skip: 5,

            cards_per_side: 30,
            card_win_r: 0.0,
            card_loss_r: 0.0,
            compress_trigger: 45,
            compress_keep: 30,
            overlap_exclude_days: 0,
            card_hist_bars: 100,
            card_raw_bars: 20,
            card_pivot_atr: 1.5,
            card_pivot_max: 6,
            card_vol_spike: 2.0,
            card_vol_max: 3,
            card_after_max: 10,

            spread_bps: 0.0,
            slippage_bps: 0.0,
            commission_bps: 0.0,
            use_tick_for_same_bar: true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timeframe_pairing_matches_python() {
        let t = timeframe_for("15m");
        assert_eq!(t.base_secs, 900);
        assert_eq!(t.high_secs, 3600);
        assert_eq!(t.base_label, "15m");
        assert_eq!(t.high_label, "1h");

        let t = timeframe_for("1h");
        assert_eq!(t.high_secs, 14400);
        assert_eq!(high_interval("4h"), "1d");
    }

    #[test]
    fn unknown_interval_falls_back() {
        let t = timeframe_for("??");
        assert_eq!(t.base_secs, 900);
        assert_eq!(t.high_label, "1h");
    }

    #[test]
    fn defaults_match_python() {
        let c = StrategyConfig::default();
        assert_eq!(c.warmup_bars, 200);
        assert_eq!(c.max_bars, 80);
        assert_eq!(c.atr_period, 14);
        assert_eq!(c.min_tp1_atr, 3.0);
        assert_eq!(c.max_rezone, 3);
        assert_eq!(c.max_skip, 5);
        assert_eq!(c.compress_trigger, 45);
        assert!(c.use_tick_for_same_bar);
    }

    #[test]
    fn default_paths_match_python() {
        let p = DataPaths::default();
        assert!(p.m15.to_string_lossy().contains("XAUUSD_M15.parquet"));
        assert!(p.h1.to_string_lossy().contains("XAUUSD_H1.parquet"));
        assert!(p.tick_dir.to_string_lossy().contains("tickmonths"));
    }

    #[test]
    fn from_env_does_not_panic() {
        // 仅验证读取环境变量的路径构造不 panic；具体覆盖值由部署环境决定。
        let p = DataPaths::from_env();
        assert!(!p.m15.as_os_str().is_empty());
        assert!(!p.h1.as_os_str().is_empty());
        assert!(!p.tick_dir.as_os_str().is_empty());
    }
}
