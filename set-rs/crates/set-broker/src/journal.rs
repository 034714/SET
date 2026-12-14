//! 交易日志：记录每笔订单的开仓、平仓、结果与净 R，供界面"一键看清 AI 下了什么单、
//! 什么时候平、盈亏如何"。
//!
//! 与 [`crate::paper::PaperBroker`] 的成交记录互补：Fills 是逐笔成交，
//! [`TradeJournal`] 是按"一笔完整交易（含 TP1 半仓与最终平仓）"聚合的视图。

use serde::Serialize;

use crate::types::{Account, Side};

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

/// 改单失败原因。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AmendError {
    /// 找不到该订单。
    NotFound,
    /// 订单已平仓，不能再改止损/止盈。
    AlreadyClosed,
    /// 价格为负。
    InvalidPrice,
}

/// 手动平仓失败原因。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CloseError {
    NotFound,
    AlreadyClosed,
    InvalidPrice,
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

/// 权益曲线的一个点（按平仓时间排序的累计已实现 R）。
#[derive(Debug, Clone, Serialize)]
pub struct EquityPoint {
    pub time: i64,
    pub order_id: u64,
    pub equity_r: f64,
}

/// 基于已平仓交易的绩效指标（R 口径，非逐根盯市）。
#[derive(Debug, Clone, Default, Serialize)]
pub struct Performance {
    pub wins: usize,
    pub losses: usize,
    pub gross_profit_r: f64,
    pub gross_loss_r: f64,
    pub avg_win_r: f64,
    pub avg_loss_r: f64,
    /// 盈利总额 / 亏损总额；无亏损交易时为 None（避免除零）。
    pub profit_factor: Option<f64>,
    /// 累计 R 权益曲线的最大回撤（非负）。
    pub max_drawdown_r: f64,
    pub equity_curve: Vec<EquityPoint>,
    /// 逐根盯市（mark-to-market）权益曲线：每根 K 线收盘一个点，
    /// 含持仓浮动盈亏与估算成本；由回测引擎填充，交易级口径下为空。
    pub mtm_equity_curve: Vec<EquityPoint>,
    /// 逐根盯市权益的最大回撤（非负），区别于已实现交易级回撤。
    pub max_drawdown_mtm_r: f64,
    /// 逐根盯市权益的年化夏普（按 K 线周期年化）；周期无法解析或样本不足时为 None。
    pub sharpe_annualized: Option<f64>,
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

    /// 修改一笔未平仓交易的止损/止盈价（仅更新传入的字段；传 `0.0` 表示清除该价位）。
    ///
    /// 不允许改入场价与数量：已成交仓位的入场价是既成事实，改动会扭曲风险与盈亏口径；
    /// 如需调整入场/数量，应先平仓再重新下单。
    pub fn amend_levels(
        &mut self,
        order_id: u64,
        sl: Option<f64>,
        tp1: Option<f64>,
        tp2: Option<f64>,
    ) -> Result<&TradeRecord, AmendError> {
        let r = self
            .records
            .iter_mut()
            .find(|r| r.order_id == order_id)
            .ok_or(AmendError::NotFound)?;
        if r.is_closed() {
            return Err(AmendError::AlreadyClosed);
        }
        if let Some(v) = sl {
            if v < 0.0 {
                return Err(AmendError::InvalidPrice);
            }
            r.sl = v;
        }
        if let Some(v) = tp1 {
            if v < 0.0 {
                return Err(AmendError::InvalidPrice);
            }
            r.tp1 = v;
        }
        if let Some(v) = tp2 {
            if v < 0.0 {
                return Err(AmendError::InvalidPrice);
            }
            r.tp2 = v;
        }
        Ok(r)
    }

    /// 手动市价平仓：按出场价与初始风险（`|entry-sl|`）计算净 R。
    ///
    /// 未设止损（sl=0）时无法还原每单位风险，`net_r` 记为 `None`（仍记录出场价与结果）。
    /// 这里不额外扣手续费（手动单未记录费率）；与实时引擎的成本口径差异在界面注明。
    pub fn close_manual(
        &mut self,
        order_id: u64,
        exit_price: f64,
        time: i64,
        outcome: impl Into<String>,
    ) -> Result<&TradeRecord, CloseError> {
        if !(exit_price > 0.0) {
            return Err(CloseError::InvalidPrice);
        }
        let net_r = {
            let r = self
                .records
                .iter()
                .find(|r| r.order_id == order_id)
                .ok_or(CloseError::NotFound)?;
            if r.is_closed() {
                return Err(CloseError::AlreadyClosed);
            }
            // sl<=0 表示未设止损，无法还原每单位风险，净 R 留空。
            if r.sl <= 0.0 {
                None
            } else {
                let risk = (r.entry - r.sl).abs();
                if risk <= 0.0 {
                    None
                } else {
                    Some(r.side.sign() * (exit_price - r.entry) / risk)
                }
            }
        };
        let r = self
            .records
            .iter_mut()
            .find(|r| r.order_id == order_id)
            .unwrap();
        r.exit_price = Some(exit_price);
        r.closed_time = Some(time);
        r.outcome = Some(outcome.into());
        r.net_r = net_r;
        Ok(r)
    }

    /// 计算已平仓交易的绩效：平均盈亏、盈亏比、最大回撤与权益曲线。
    ///
    /// 口径：按平仓时间排序，逐笔累加净 R 得到已实现权益；最大回撤为
    /// 权益曲线相对历史峰值的最大回落（R 单位）。这是交易级口径，不含
    /// 持仓中的浮动盈亏（逐根盯市回撤需引擎额外记录）。
    pub fn performance(&self) -> Performance {
        let mut closed: Vec<&TradeRecord> = self.records.iter().filter(|r| r.is_closed()).collect();
        closed.sort_by_key(|r| r.closed_time.unwrap_or(0));

        let mut gross_profit_r = 0.0;
        let mut gross_loss_r = 0.0;
        let mut wins = 0usize;
        let mut losses = 0usize;
        let mut equity_r: f64 = 0.0;
        let mut peak_r: f64 = 0.0;
        let mut max_drawdown_r: f64 = 0.0;
        let mut equity_curve = Vec::with_capacity(closed.len());

        for r in closed {
            let net = r.net_r.unwrap_or(0.0);
            if net > 0.0 {
                gross_profit_r += net;
                wins += 1;
            } else if net < 0.0 {
                gross_loss_r += net.abs();
                losses += 1;
            }
            equity_r += net;
            peak_r = peak_r.max(equity_r);
            max_drawdown_r = max_drawdown_r.max(peak_r - equity_r);
            equity_curve.push(EquityPoint {
                time: r.closed_time.unwrap_or(0),
                order_id: r.order_id,
                equity_r,
            });
        }

        Performance {
            wins,
            losses,
            gross_profit_r,
            gross_loss_r,
            avg_win_r: if wins > 0 {
                gross_profit_r / wins as f64
            } else {
                0.0
            },
            avg_loss_r: if losses > 0 {
                gross_loss_r / losses as f64
            } else {
                0.0
            },
            profit_factor: if gross_loss_r > 0.0 {
                Some(gross_profit_r / gross_loss_r)
            } else {
                None
            },
            max_drawdown_r,
            equity_curve,
            // 逐根盯市指标由回测引擎在拿到每根权益后填充。
            mtm_equity_curve: Vec::new(),
            max_drawdown_mtm_r: 0.0,
            sharpe_annualized: None,
        }
    }

    pub fn records(&self) -> &[TradeRecord] {
        &self.records
    }

    /// 基于日志估算风控所需的账户快照。
    ///
    /// - `position_notional`：所有未平仓记录的 `qty * entry` 之和（多空均按名义绝对值）。
    /// - `realized_pnl_today`：UTC 当日已平仓记录的已实现盈亏（报价币种）。
    ///   日志只存净 R，故按 `净R × 单笔初始风险(qty*|entry-sl|)` 还原；
    ///   未设止损（sl=0）的记录无法还原金额，不计入当日盈亏。
    /// - `cash`/`equity`：交易日志不跟踪现金余额，置 0；风控当前只使用上面两项。
    pub fn account_snapshot(&self, now_secs: i64) -> Account {
        let day_start = now_secs.rem_euclid(86_400);
        let mut position_notional = 0.0;
        let mut realized_pnl_today = 0.0;
        for r in &self.records {
            if !r.is_closed() {
                position_notional += r.qty * r.entry.abs();
            } else if let Some(ct) = r.closed_time {
                if ct >= day_start {
                    if r.sl > 0.0 {
                        let risk_per_unit = (r.entry - r.sl).abs();
                        realized_pnl_today += r.net_r.unwrap_or(0.0) * r.qty * risk_per_unit;
                    }
                }
            }
        }
        Account {
            cash: 0.0,
            equity: 0.0,
            realized_pnl_today,
            position_notional,
        }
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
    fn amend_open_levels_and_reject_closed() {
        let mut j = TradeJournal::new();
        j.open(rec(1));
        // 只改 SL/TP1，TP2 保持；0 表示清除。
        let r = j.amend_levels(1, Some(96.), Some(106.), None).unwrap();
        assert_eq!(r.sl, 96.);
        assert_eq!(r.tp1, 106.);
        assert_eq!(r.tp2, 110.);
        // 清除 TP2。
        j.amend_levels(1, None, None, Some(0.)).unwrap();
        assert_eq!(j.records()[0].tp2, 0.);
        // 负价非法。
        assert_eq!(
            j.amend_levels(1, Some(-1.), None, None).unwrap_err(),
            AmendError::InvalidPrice
        );
        // 找不到。
        assert_eq!(
            j.amend_levels(99, None, None, None).unwrap_err(),
            AmendError::NotFound
        );
        // 已平仓不能改。
        j.close(1, 105., 2000, "止盈", 1.0);
        assert_eq!(
            j.amend_levels(1, Some(97.), None, None).unwrap_err(),
            AmendError::AlreadyClosed
        );
    }

    #[test]
    fn manual_close_computes_r_and_handles_no_stop() {
        let mut j = TradeJournal::new();
        j.open(rec(1)); // long entry=100 sl=95 risk=5
        let r = j.close_manual(1, 110., 2000, "手动平仓").unwrap();
        assert_eq!(r.exit_price, Some(110.));
        // (110-100)/5 = +2R
        assert_eq!(r.net_r, Some(2.0));
        assert_eq!(r.outcome.as_deref(), Some("手动平仓"));
        // 重复平仓拒绝。
        assert_eq!(
            j.close_manual(1, 111., 2001, "x").unwrap_err(),
            CloseError::AlreadyClosed
        );
        // 无止损：net_r=None，但仍可平仓。
        let mut j2 = TradeJournal::new();
        let mut no_sl = rec(2);
        no_sl.sl = 0.;
        j2.open(no_sl);
        let r2 = j2.close_manual(2, 101., 2000, "手动平仓").unwrap();
        assert_eq!(r2.net_r, None);
        // 非法价格。
        assert_eq!(
            j2.close_manual(2, 0., 2000, "x").unwrap_err(),
            CloseError::InvalidPrice
        );
        // 找不到。
        assert_eq!(
            j2.close_manual(99, 101., 2000, "x").unwrap_err(),
            CloseError::NotFound
        );
    }

    #[test]
    fn performance_drawdown_and_profit_factor() {
        let mut j = TradeJournal::new();
        // 平仓序列（按时间）：+2, -1, +3。权益 2,1,4；峰值 2→1 回撤 1。
        let mut r1 = rec(1);
        j.open(r1);
        j.close(1, 105., 1000, "止盈", 2.0);
        let mut r2 = rec(2);
        j.open(r2);
        j.close(2, 95., 2000, "止损", -1.0);
        let mut r3 = rec(3);
        j.open(r3);
        j.close(3, 110., 3000, "止盈", 3.0);

        let p = j.performance();
        assert_eq!(p.wins, 2);
        assert_eq!(p.losses, 1);
        assert!((p.gross_profit_r - 5.0).abs() < 1e-9);
        assert!((p.gross_loss_r - 1.0).abs() < 1e-9);
        assert!((p.avg_win_r - 2.5).abs() < 1e-9);
        assert!((p.avg_loss_r - 1.0).abs() < 1e-9);
        assert!((p.profit_factor.unwrap() - 5.0).abs() < 1e-9);
        assert!((p.max_drawdown_r - 1.0).abs() < 1e-9);
        assert_eq!(p.equity_curve.len(), 3);
        assert!((p.equity_curve[2].equity_r - 4.0).abs() < 1e-9);

        // 无亏损时 profit_factor 为 None（不除零）。
        let mut j2 = TradeJournal::new();
        let mut a = rec(1);
        j2.open(a);
        j2.close(1, 105., 1000, "止盈", 1.0);
        assert!(j2.performance().profit_factor.is_none());
    }

    #[test]
    fn account_snapshot_position_and_today_pnl() {
        let mut j = TradeJournal::new();
        // 未平仓：qty=1, entry=100 -> 名义 100
        j.open(rec(1));
        // 当日平仓：entry=100, sl=95, qty=1, net_r=1.0 -> 盈亏 +5
        let mut r2 = rec(2);
        r2.opened_time = 1000;
        j.open(r2);
        j.close(2, 105., 2000, "止盈", 1.0);
        // 昨日平仓（closed_time < 当日起点），不应计入今日
        let mut r3 = rec(3);
        r3.opened_time = 100;
        j.open(r3);
        j.close(3, 95., 2000, "止损", -1.0);

        // now=2000，UTC 当日起点为 0（2000 < 86400），故两笔平仓都在"今天"。
        let snap = j.account_snapshot(2000);
        assert!((snap.position_notional - 100.0).abs() < 1e-9);
        // +5（r2）与 -5（r3）抵消为 0
        assert!((snap.realized_pnl_today - 0.0).abs() < 1e-9);

        // now=90000（次日），day_start=86400；两笔平仓时间 2000 均早于起点
        let snap2 = j.account_snapshot(90_000);
        assert!((snap2.realized_pnl_today - 0.0).abs() < 1e-9);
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
