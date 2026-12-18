//! 离线确定性模拟 K 线源。
//!
//! 仅用于本地 PaperBroker / 回测演示；不连接交易所，也不代表真实合约行情。
//! 同一交易对、周期与时间桶生成的 K 线可复现，避免前端占位柱与后端引擎使用两套数据。

use set_core::model::Bar;

fn interval_seconds(interval: &str) -> i64 {
    match interval {
        "1m" => 60,
        "5m" => 300,
        "15m" => 900,
        "30m" => 1800,
        "1h" => 3600,
        "4h" => 14_400,
        "1d" => 86_400,
        _ => 900,
    }
}

fn hash_str(input: &str) -> u64 {
    let mut hash: u64 = 14_695_981_039_346_656_037;
    for byte in input.bytes() {
        hash ^= byte as u64;
        hash = hash.wrapping_mul(1_099_511_628_211);
    }
    hash
}

fn xorshift(mut seed: u64) -> u64 {
    seed ^= seed >> 12;
    seed ^= seed << 25;
    seed ^= seed >> 27;
    seed.wrapping_mul(2_685_821_657_736_338_717)
}

fn base_price(symbol: &str) -> f64 {
    let upper = symbol.to_ascii_uppercase();
    if upper.starts_with("BTC") {
        60_000.0
    } else if upper.starts_with("ETH") {
        3_000.0
    } else if upper.starts_with("SOL") {
        150.0
    } else if upper.starts_with("BNB") {
        600.0
    } else {
        100.0
    }
}

/// 生成 `limit` 根已收盘模拟 K 线，时间对齐到周期边界。
pub fn sim_bars(symbol: &str, interval: &str, limit: u32) -> Vec<Bar> {
    let secs = interval_seconds(interval);
    let limit = limit.clamp(10, 1000) as i64;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let bucket = now / secs * secs;
    let seed = hash_str(&format!("{symbol}|{interval}"));
    let base = base_price(symbol);
    let mut bars = Vec::with_capacity(limit as usize);
    let mut price = base;

    for idx in (0..limit).rev() {
        let time = bucket - idx * secs;
        let noise_seed = xorshift(seed.wrapping_add(idx as u64));
        let rnd = (noise_seed >> 11) as f64 / u32::MAX as f64;
        let cycle = ((limit - idx) as f64 / 12.0).sin() * 0.012;
        let drift = cycle + (rnd - 0.48) * 0.004;
        let open = price;
        let close = (open * (1.0 + drift)).max(base * 0.2);
        let high = open.max(close) * (1.0 + rnd * 0.0025);
        let low = open.min(close) * (1.0 - (1.0 - rnd) * 0.0025);
        let volume = 50.0 + rnd * 400.0 * (1.0 + drift.abs() * 40.0);
        bars.push(Bar::new(time, open, high, low, close, volume));
        price = close;
    }
    bars
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sim_bars_are_ascending_and_valid() {
        let bars = sim_bars("BTC/USDT", "15m", 40);
        assert_eq!(bars.len(), 40);
        for pair in bars.windows(2) {
            assert!(pair[0].time < pair[1].time);
        }
        for bar in &bars {
            assert!(bar.high >= bar.open.min(bar.low));
            assert!(bar.low <= bar.open.max(bar.high));
            assert!(bar.high >= bar.close);
            assert!(bar.low <= bar.close);
            assert!(bar.volume > 0.0);
            assert!(bar.close > 0.0);
        }
    }

    #[test]
    fn sim_bars_are_deterministic_for_same_input() {
        let a = sim_bars("ETH/USDT", "1h", 30);
        let b = sim_bars("ETH/USDT", "1h", 30);
        assert_eq!(a.len(), b.len());
        for (x, y) in a.iter().zip(b.iter()) {
            assert_eq!(x.time, y.time);
            assert_eq!(x.open, y.open);
            assert_eq!(x.close, y.close);
        }
    }
}
