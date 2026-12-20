//! 离线 K 线回放游标与确定性历史行情。
//!
//! 本模块不访问网络、不使用系统随机数；同一 `seed` / 参数重复生成的 K 线序列完全一致，
//! 供 PaperBroker 回测、复盘测试与离线演示使用。真实行情可用性、限频与断线恢复仍需后续联调。

use set_core::model::Bar;
use std::collections::BTreeMap;

const BASE_TIME: i64 = 1_700_000_000;

/// 按固定种子生成确定性 OHLCV 序列。
///
/// `count <= 0` 返回空序列；价格非法时回退到 `0.01`；高低价始终包住开收盘价。
pub fn seeded_bars(seed: u64, count: usize, base_price: f64, interval_secs: i64) -> Vec<Bar> {
    let mut state = seed.max(1);
    let mut price = if base_price.is_finite() && base_price > 0.0 {
        base_price
    } else {
        0.01
    };
    let interval = interval_secs.max(1);
    let mut bars = Vec::with_capacity(count);

    for i in 0..count {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        let random = ((state >> 33) as f64) / (u32::MAX as f64);
        let drift = (random - 0.5) * 0.02;
        let open = price;
        let close = (open * (1.0 + drift)).max(0.01);
        let high = open.max(close) * (1.0 + random * 0.005);
        let low = open.min(close) * (1.0 - (1.0 - random) * 0.005);
        let volume = 100.0 + random * 900.0;
        let time = BASE_TIME + i64::try_from(i).unwrap_or(0) * interval;
        bars.push(Bar::new(time, open, high, low, close, volume));
        price = close;
    }

    bars
}

/// 按时间升序、去重后的回放游标；同一时间戳保留最后一根。
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ReplayCursor {
    bars: Vec<Bar>,
    index: usize,
}

impl ReplayCursor {
    /// 从任意 K 线序列构造；构造时排序并去重，保证后续回放顺序确定。
    pub fn new(bars: Vec<Bar>) -> Self {
        Self {
            bars: sort_dedup(bars),
            index: 0,
        }
    }

    /// 尚未回放的 K 线数量。
    pub fn remaining(&self) -> usize {
        self.bars.len().saturating_sub(self.index)
    }

    /// 已回放的 K 线数量。
    pub fn replayed(&self) -> usize {
        self.index
    }

    /// 读取下一根 K 线；耗尽后返回 `None`，再次调用 `reset` 可从头回放。
    pub fn next_bar(&mut self) -> Option<Bar> {
        let bar = self.bars.get(self.index).copied()?;
        self.index += 1;
        Some(bar)
    }

    /// 回到序列开头，重复回放同一历史快照。
    pub fn reset(&mut self) {
        self.index = 0;
    }

    /// 只读访问全部已排序 K 线。
    pub fn bars(&self) -> &[Bar] {
        &self.bars
    }
}

fn sort_dedup(mut bars: Vec<Bar>) -> Vec<Bar> {
    bars.sort_by_key(|bar| bar.time);
    let mut map = BTreeMap::new();
    for bar in bars {
        map.insert(bar.time, bar);
    }
    map.into_values().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seeded_bars_are_deterministic_and_ohlcv_valid() {
        let first = seeded_bars(42, 12, 100.0, 900);
        let second = seeded_bars(42, 12, 100.0, 900);
        assert_eq!(first, second);
        assert_eq!(first.len(), 12);

        for bar in &first {
            assert!(bar.high >= bar.open.min(bar.close));
            assert!(bar.low <= bar.open.max(bar.close));
            assert!(bar.high >= bar.open && bar.high >= bar.close);
            assert!(bar.low > 0.0 && bar.volume > 0.0);
        }
        assert_eq!(first[1].time - first[0].time, 900);
    }

    #[test]
    fn cursor_replays_in_order_and_reset_is_repeatable() {
        let bars = seeded_bars(7, 5, 50.0, 300);
        let mut cursor = ReplayCursor::new(bars);

        let first_pass: Vec<Bar> = std::iter::from_fn(|| cursor.next_bar()).collect();
        assert_eq!(cursor.remaining(), 0);
        assert_eq!(cursor.replayed(), 5);

        cursor.reset();
        let second_pass: Vec<Bar> = std::iter::from_fn(|| cursor.next_bar()).collect();
        assert_eq!(first_pass, second_pass);
    }

    #[test]
    fn duplicate_timestamps_keep_last_bar_and_empty_cursor_yields_none() {
        let bars = vec![
            Bar::new(2, 1.0, 2.0, 0.5, 1.0, 1.0),
            Bar::new(2, 1.0, 2.0, 0.5, 1.5, 2.0),
            Bar::new(1, 3.0, 4.0, 2.5, 3.5, 3.0),
        ];
        let mut cursor = ReplayCursor::new(bars);
        assert_eq!(cursor.bars().len(), 2);
        assert_eq!(cursor.next_bar().unwrap().close, 3.5);
        assert_eq!(cursor.next_bar().unwrap().close, 1.5);
        assert!(cursor.next_bar().is_none());

        let mut empty = ReplayCursor::new(Vec::new());
        assert!(empty.next_bar().is_none());
    }
}
