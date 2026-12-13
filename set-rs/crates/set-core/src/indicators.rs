//! 技术指标。数值口径必须与 Python `sim/data.py` 完全一致：
//! - EMA：`pandas.Series.ewm(span=n, adjust=False, min_periods=n)`
//! - ATR：先算 Wilder 真实波幅 TR，再 `ewm(alpha=1/n, adjust=False, min_periods=n)`
//!
//! 注意：这里**不是**经典的“前 n 根简单平均做种子”的 Wilder ATR，
//! 而是 pandas 的指数加权实现；首个有效值位于下标 `n-1`，其值等于序列首值。

/// 指数移动平均。前 `period-1` 个位置为 `f64::NAN`（对应 min_periods=n）。
pub fn ema(values: &[f64], period: usize) -> Vec<f64> {
    let n = values.len();
    let mut out = vec![f64::NAN; n];
    if period == 0 || n < period {
        return out;
    }
    let alpha = 2.0 / (period as f64 + 1.0);
    // adjust=False：y[0] = x[0]；min_periods=n 使前 n-1 个结果被掩码。
    let mut prev = values[0];
    out[period - 1] = prev;
    for i in period..n {
        prev = alpha * values[i] + (1.0 - alpha) * prev;
        out[i] = prev;
    }
    out
}

/// 真实波幅 TR。下标 0 没有前收盘价，等价于 `high - low`。
pub fn true_range(high: &[f64], low: &[f64], close: &[f64]) -> Vec<f64> {
    let n = high.len().min(low.len()).min(close.len());
    let mut tr = Vec::with_capacity(n);
    for i in 0..n {
        let hl = high[i] - low[i];
        if i == 0 {
            tr.push(hl);
        } else {
            let pc = close[i - 1];
            let hc = (high[i] - pc).abs();
            let lc = (low[i] - pc).abs();
            tr.push(hl.max(hc).max(lc));
        }
    }
    tr
}

/// Wilder ATR（pandas ewm 口径）。前 `period-1` 个位置为 NaN。
pub fn atr(high: &[f64], low: &[f64], close: &[f64], period: usize) -> Vec<f64> {
    let n = high.len().min(low.len()).min(close.len());
    let mut out = vec![f64::NAN; n];
    if period == 0 || n < period {
        return out;
    }
    let tr = true_range(high, low, close);
    let alpha = 1.0 / period as f64;
    let mut prev = tr[0];
    out[period - 1] = prev;
    for i in period..n {
        prev = alpha * tr[i] + (1.0 - alpha) * prev;
        out[i] = prev;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn approx(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-9
    }

    #[test]
    fn ema_matches_pandas_adjust_false() {
        // period=2, alpha=2/3；y0=1, y1=5/3, y2=23/9
        let x = [1.0, 2.0, 3.0];
        let y = ema(&x, 2);
        assert!(y[0].is_nan());
        assert!(approx(y[1], 5.0 / 3.0));
        assert!(approx(y[2], 23.0 / 9.0));
    }

    #[test]
    fn ema_short_series_all_nan() {
        let y = ema(&[1.0, 2.0], 3);
        assert!(y.iter().all(|v| v.is_nan()));
    }

    #[test]
    fn atr_first_valid_and_recurrence() {
        // 两根 K 线，period=2：
        // bar0 h=1,l=0,c=1 -> TR0=1
        // bar1 h=2,l=1,c=2, prev c=1 -> max(1,1,0)=1
        // alpha=0.5：y1 = 0.5*1+0.5*1 = 1
        let h = [1.0, 2.0];
        let l = [0.0, 1.0];
        let c = [1.0, 2.0];
        let a = atr(&h, &l, &c, 2);
        assert!(a[0].is_nan());
        assert!(approx(a[1], 1.0));
    }

    #[test]
    fn true_range_uses_prev_close() {
        let h = [10.0, 11.0];
        let l = [9.0, 9.5];
        let c = [10.0, 10.5];
        let tr = true_range(&h, &l, &c);
        assert!(approx(tr[0], 1.0));
        // max(1.5, |11-10|=1, |9.5-10|=0.5) = 1.5
        assert!(approx(tr[1], 1.5));
    }
}
