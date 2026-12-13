//! 三重障碍标签。移植自 Python `sim/labels.py`。
//!
//! 对一笔已成交交易，用入场之后的 K 线客观计算：
//! - `tb_label`：先碰到 TP1、止损还是时间障碍（同根双触保守记为止损）；
//! - `mfe_r` / `mae_r`：最大浮盈 / 最大浮亏（R，浮亏为负）；
//! - `mfe_bar`：到达最大浮盈的相对根序号（从入场后第 1 根开始）；
//! - `hold_to_time_r`：一直持有到时间障碍（局末收盘）的 R。
//!
//! R = 方向符号 * (价格 - entry) / risk，risk = |entry - sl|。

use set_core::model::Bar;
use set_broker::Side;

/// 一笔成交的关键价位与所在根。
#[derive(Debug, Clone, Copy)]
pub struct TradeParams {
    pub side: Side,
    pub entry: f64,
    pub sl: f64,
    pub tp1: f64,
    /// 成交所在 K 线的下标（标签从它的下一根开始）。
    pub fill_bar: usize,
}

/// 三重障碍类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TbLabel {
    /// 时间障碍（走到局末仍未碰 TP1/止损）。
    Time,
    /// 先碰 TP1。
    Tp,
    /// 先碰止损（同根双触也保守记为止损）。
    Sl,
}

impl TbLabel {
    pub fn as_str(self) -> &'static str {
        match self {
            TbLabel::Time => "time",
            TbLabel::Tp => "tp",
            TbLabel::Sl => "sl",
        }
    }
}

/// 一局的客观标签。
#[derive(Debug, Clone, PartialEq)]
pub struct Labels {
    pub tb_label: TbLabel,
    pub tb_bar: usize,
    pub mfe_r: f64,
    pub mae_r: f64,
    pub mfe_bar: usize,
    pub hold_to_time_r: f64,
    pub entry: f64,
    pub risk: f64,
}

/// 计算标签。`end_bar` 为时间障碍对应的最后一根下标（含）。
/// 若 risk<=0、入场后无有效 K 线，返回 `None`（与 Python 返回空 dict 对应）。
pub fn compute_labels(bars: &[Bar], end_bar: usize, p: &TradeParams) -> Option<Labels> {
    let risk = (p.entry - p.sl).abs();
    if risk <= 0.0 {
        return None;
    }

    // 入场后第一根到 end_bar（含）。
    let start = p.fill_bar + 1;
    if start > end_bar || end_bar >= bars.len() {
        return None;
    }
    let seg = &bars[start..=end_bar];
    if seg.is_empty() {
        return None;
    }

    let r_of = |px: f64| -> f64 {
        match p.side {
            Side::Long => (px - p.entry) / risk,
            Side::Short => (p.entry - px) / risk,
        }
    };

    let mut mfe_r = 0.0_f64;
    let mut mae_r = 0.0_f64;
    let mut mfe_bar = 0_usize;
    let mut tb_label = TbLabel::Time;
    let mut tb_bar = seg.len();

    for (k, bar) in seg.iter().enumerate() {
        let k1 = k + 1;
        let (up_r, dn_r) = match p.side {
            Side::Long => (r_of(bar.high), r_of(bar.low)),
            Side::Short => (r_of(bar.low), r_of(bar.high)),
        };

        if up_r > mfe_r {
            mfe_r = up_r;
            mfe_bar = k1;
        }
        if dn_r < mae_r {
            mae_r = dn_r;
        }

        if tb_label == TbLabel::Time {
            let hit_tp = match p.side {
                Side::Long => bar.high >= p.tp1,
                Side::Short => bar.low <= p.tp1,
            };
            let hit_sl = match p.side {
                Side::Long => bar.low <= p.sl,
                Side::Short => bar.high >= p.sl,
            };
            if hit_tp && hit_sl {
                tb_label = TbLabel::Sl;
                tb_bar = k1;
            } else if hit_tp {
                tb_label = TbLabel::Tp;
                tb_bar = k1;
            } else if hit_sl {
                tb_label = TbLabel::Sl;
                tb_bar = k1;
            }
        }
    }

    let last_close = seg.last()?.close;
    let hold_to_time_r = r_of(last_close);

    Some(Labels {
        tb_label,
        tb_bar,
        mfe_r: round3(mfe_r),
        mae_r: round3(mae_r),
        mfe_bar,
        hold_to_time_r: round3(hold_to_time_r),
        entry: round3(p.entry),
        risk: round3(risk),
    })
}

/// 对齐 Python `round(x, 3)`（四舍五入到三位小数；浮点边界差异可忽略）。
fn round3(x: f64) -> f64 {
    (x * 1000.0).round() / 1000.0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn b(time: i64, o: f64, h: f64, l: f64, c: f64) -> Bar {
        Bar::new(time, o, h, l, c, 0.0)
    }

    fn long_params(entry: f64, sl: f64, tp1: f64, fill_bar: usize) -> TradeParams {
        TradeParams {
            side: Side::Long,
            entry,
            sl,
            tp1,
            fill_bar,
        }
    }

    #[test]
    fn long_tp_hit_and_mfe() {
        // fill_bar=0；第 1 根高点到 tp1=110，收盘 108。
        let bars = vec![
            b(0, 100., 101., 99., 100.),
            b(1, 100., 110., 100., 108.),
        ];
        let p = long_params(100., 95., 110., 0);
        let lab = compute_labels(&bars, 1, &p).unwrap();
        assert_eq!(lab.tb_label, TbLabel::Tp);
        assert_eq!(lab.tb_bar, 1);
        assert_eq!(lab.mfe_bar, 1);
        assert!((lab.mfe_r - 2.0).abs() < 1e-9); // (110-100)/5
        assert!((lab.hold_to_time_r - 1.6).abs() < 1e-9); // (108-100)/5
    }

    #[test]
    fn same_bar_tp_and_sl_conservative_sl() {
        let bars = vec![
            b(0, 100., 101., 99., 100.),
            b(1, 100., 111., 94., 96.), // 同时碰 110 与 95
        ];
        let p = long_params(100., 95., 110., 0);
        let lab = compute_labels(&bars, 1, &p).unwrap();
        assert_eq!(lab.tb_label, TbLabel::Sl);
        assert_eq!(lab.tb_bar, 1);
    }

    #[test]
    fn short_direction() {
        // 做空 entry=100, sl=105, tp1=90；第 1 根低点 90。
        let bars = vec![
            b(0, 100., 101., 99., 100.),
            b(1, 100., 100., 90., 92.),
        ];
        let p = TradeParams {
            side: Side::Short,
            entry: 100.,
            sl: 105.,
            tp1: 90.,
            fill_bar: 0,
        };
        let lab = compute_labels(&bars, 1, &p).unwrap();
        assert_eq!(lab.tb_label, TbLabel::Tp);
        assert!((lab.mfe_r - 2.0).abs() < 1e-9); // (100-90)/5
        assert!((lab.mae_r - 0.0).abs() < 1e-9);
    }

    #[test]
    fn time_bar_when_nothing_hit() {
        let bars = vec![
            b(0, 100., 101., 99., 100.),
            b(1, 100., 103., 98., 102.),
            b(2, 102., 104., 101., 103.),
        ];
        let p = long_params(100., 95., 110., 0);
        let lab = compute_labels(&bars, 2, &p).unwrap();
        assert_eq!(lab.tb_label, TbLabel::Time);
        assert_eq!(lab.tb_bar, 2);
    }

    #[test]
    fn zero_risk_and_empty_return_none() {
        let bars = vec![b(0, 1., 2., 0.5, 1.5)];
        let mut p = long_params(100., 100., 110., 0);
        assert!(compute_labels(&bars, 0, &p).is_none());
        p.sl = 95.;
        assert!(compute_labels(&bars, 0, &p).is_none()); // 入场后无 K 线
    }
}
