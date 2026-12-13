//! 交易日志：记录每笔订单的开仓、平仓、结果与净 R，供界面"一键看清 AI 下了什么单、
//! 什么时候平、盈亏如何"。
//!
//! 与 [`crate::paper::PaperBroker`] 的成交记录互补：Fills 是逐笔成交，
//! [`TradeJournal`] 是按"一笔完整交易（含 TP1 半仓与最终平仓）"聚合的视图。

use crate::types::Side;

/// 一笔完整交易（开仓到平仓）。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct TradeRecord {
    pub order_id: u64,
    pub symbol: String,
    pub side: Side,
    pub entry: f64,
    pub sl: f64,
    pub tp1: f64,
    pub tp2: f64,
    pub qty: f64,
    pub opened_time: i64,
    pub closed_time: Option<i64>,
    pub exit_price: Option<f64>,
    /// 止损 / 止盈 / 超时等。
    pub outcome: Option<String>,
    /// 净 R（已扣成本）。
    pub net_r: Option<f64>,
}

impl TradeRecord {
    #[allow(clippy::too_many_arguments)]
    pub fn open(
        order_id: u64,
        symbol: impl Into<String>,
        side: Side,
        entry: f64,
        sl: f64,
        tp1: f64,
        tp2: f64,
        qty: f64,
        opened_time: i64,
    ) -> Self {
        Self {
            order_id,
            symbol: symbol.into(),
            side,
            entry,
            sl,
            tp1,
            tp2,
            qty,
            opened_time,
            closed_time: None,
            exit_price: None,
            outcome: None,
            net_r: None,
        }
    }

    pub fn close(&mut self, exit_price: f64, time: i64, outcome: impl Into<String>, net_r: f64) {
        self.exit_price = Some(exit_price);
        self.closed_time = Some(time);
        self.outcome = Some(outcome.into());
        self.net_r = Some(net_r);
    }

    pub fn is_closed(&self) -> bool {
        self.closed_time.is_some()
    }
}

/// 日志汇总。
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize)]
pub struct JournalSummary {
    pub total: usize,
    pub closed: usize,
    pub open: usize,
    pub wins: usize,
    pub losses: usize,
    pub win_rate: f64,
    pub total_net_r: f64,
    pub avg_net_r: f64,
}

/// 交易日志。
#[derive(Debug, Default)]
pub struct TradeJournal {
    records: Vec<TradeRecord>,
}

impl TradeJournal {
    pub fn new() -> Self {
        Self::default()
    }

    /// 从持久化的记录重建（启动时加载 trades.jsonl）。
    pub fn from_records(records: Vec<TradeRecord>) -> Self {
        Self { records }
    }

    pub fn open(&mut self, rec: TradeRecord) {
        self.records.push(rec);
    }

    /// 按订单号平仓；返回是否找到。
    pub fn close(
        &mut self,
        order_id: u64,
        exit_price: f64,
        time: i64,
        outcome: impl Into<String>,
        net_r: f64,
    ) -> bool {
        if let Some(r) = self.records.iter_mut().find(|r| r.order_id == order_id) {
            r.close(exit_price, time, outcome, net_r);
            return true;
        }
        false
    }

    pub fn records(&self) -> &[TradeRecord] {
        &self.records
    }

    pub fn open_positions(&self) -> Vec<&TradeRecord> {
        self.records.iter().filter(|r| !r.is_closed()).collect()
    }

    pub fn summary(&self) -> JournalSummary {
        let closed: Vec<&TradeRecord> = self.records.iter().filter(|r| r.is_closed()).collect();
        let wins = closed
            .iter()
            .filter(|r| r.net_r.unwrap_or(0.0) > 0.0)
            .count();
        let losses = closed
            .iter()
            .filter(|r| r.net_r.unwrap_or(0.0) < 0.0)
            .count();
        let total_net_r: f64 = closed.iter().map(|r| r.net_r.unwrap_or(0.0)).sum();
        let n = closed.len();
        JournalSummary {
            total: self.records.len(),
            closed: n,
            open: self.records.len() - n,
            wins,
            losses,
            win_rate: if n > 0 { wins as f64 / n as f64 } else { 0.0 },
            total_net_r,
            avg_net_r: if n > 0 { total_net_r / n as f64 } else { 0.0 },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(id: u64) -> TradeRecord {
        TradeRecord::open(id, "BTCUSDT", Side::Long, 100., 95., 105., 110., 1., 1000)
    }

    #[test]
    fn open_and_close() {
        let mut j = TradeJournal::new();
        j.open(rec(1));
        assert_eq!(j.open_positions().len(), 1);
        assert!(j.close(1, 105., 2000, "止盈", 1.0));
        assert_eq!(j.open_positions().len(), 0);
        let r = &j.records()[0];
        assert_eq!(r.exit_price, Some(105.));
        assert_eq!(r.outcome.as_deref(), Some("止盈"));
        assert_eq!(r.net_r, Some(1.0));
    }

    #[test]
    fn close_unknown_returns_false() {
        let mut j = TradeJournal::new();
        assert!(!j.close(99, 1., 1, "x", 0.));
    }

    #[test]
    fn summary_counts_and_r() {
        let mut j = TradeJournal::new();
        j.open(rec(1));
        j.open(rec(2));
        j.close(1, 105., 2000, "止盈", 1.5);
        j.close(2, 95., 2000, "止损", -1.0);
        let s = j.summary();
        assert_eq!(s.total, 2);
        assert_eq!(s.closed, 2);
        assert_eq!(s.wins, 1);
        assert_eq!(s.losses, 1);
        assert!((s.win_rate - 0.5).abs() < 1e-9);
        assert!((s.total_net_r - 0.5).abs() < 1e-9);
        assert!((s.avg_net_r - 0.25).abs() < 1e-9);
    }
}
