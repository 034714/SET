//! 模拟券商（PaperBroker）：用 K 线 OHLC 做保守成交与出场推进。
//!
//! 口径对齐 Python `sim/engine.py`：
//! - 挂单成交：向上触发（买入止损 / 卖出限价）看 `high >= entry`，
//!   向下触发（买入限价 / 卖出止损）看 `low <= entry`；
//! - TP1 平半仓，剩余半仓保留原始止损扛到 TP2（不保本）；
//! - 同一根 K 线同时触及止损与止盈、且没有 tick 能判定先后时，**保守按止损先成交**；
//! - 成本按名义金额折算为 R（`ExecutionCosts::cost_r`）。
//!
//! 与 Python 的差异（已知、后续补 tick 判先后）：
//! - Python 在“成交当根”会用开盘价与触发方向极值精细推断可成交区间；
//!   本实现采用统一的保守 OHLC 规则，可能略微高估不利成交，但不会产生未来函数利润。
//! - tick 级先后判定（`USE_TICK_FOR_SAME_BAR`）待接入 `set-data` 的 tick 读取后补齐。

use set_core::model::Bar;

use crate::types::{Fill, Order, OrderKind, OrderStatus, Side};

/// 每笔成交的摩擦成本（基点 bps）。默认全 0，与 Python `ExecutionCosts` 一致。
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ExecutionCosts {
    pub spread_bps: f64,
    pub slippage_bps: f64,
    pub commission_bps: f64,
}

impl Default for ExecutionCosts {
    fn default() -> Self {
        Self {
            spread_bps: 0.0,
            slippage_bps: 0.0,
            commission_bps: 0.0,
        }
    }
}

impl ExecutionCosts {
    pub fn new(spread_bps: f64, slippage_bps: f64, commission_bps: f64) -> Self {
        Self {
            spread_bps,
            slippage_bps,
            commission_bps,
        }
    }

    /// 单边综合费率：点差只计一半（开/平各承担一半），加滑点与佣金。
    pub fn rate(self) -> f64 {
        (self.spread_bps / 2.0 + self.slippage_bps + self.commission_bps) / 10_000.0
    }

    /// 把一笔完整交易的摩擦成本折算为 R。
    ///
    /// `avg_exit` 为平均出场价（已平半仓时为 (tp1 + 最终出场价)/2）；
    /// `risk` 为初始每单位风险 |entry-sl|。
    pub fn cost_r(self, entry: f64, avg_exit: f64, risk: f64) -> f64 {
        if risk <= 0.0 {
            return 0.0;
        }
        (entry + avg_exit) * self.rate() / risk
    }
}

/// 持仓。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Position {
    pub order_id: u64,
    pub symbol: String,
    pub side: Side,
    pub entry: f64,
    pub sl: f64,
    pub tp1: f64,
    pub tp2: f64,
    /// 当前剩余数量（TP1 平半后减半）。
    pub qty: f64,
    /// 初始数量。
    pub initial_qty: f64,
    /// 初始每单位风险 |entry-sl|。
    pub initial_risk: f64,
    /// 是否已在 TP1 平掉半仓。
    pub half_closed: bool,
    /// 已实现 R（含 TP1 半仓与最终出场）。
    pub realized_r: f64,
    pub opened_time: i64,
}

impl Position {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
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
        let initial_risk = (entry - sl).abs();
        Self {
            order_id,
            symbol: symbol.into(),
            side,
            entry,
            sl,
            tp1,
            tp2,
            qty,
            initial_qty: qty,
            initial_risk,
            half_closed: false,
            realized_r: 0.0,
            opened_time,
        }
    }

    /// 平均出场价：已平半仓时为 (tp1 + 剩余出场价)/2。
    pub fn avg_exit(&self, final_exit: f64) -> f64 {
        if self.half_closed {
            (self.tp1 + final_exit) / 2.0
        } else {
            final_exit
        }
    }

    /// 按出场价推进剩余仓位的 R（半仓口径）。
    fn apply_final_exit(&mut self, exit_px: f64) {
        let sign = self.side.sign();
        let risk = self.initial_risk;
        if risk <= 0.0 {
            return;
        }
        let fraction = if self.half_closed { 0.5 } else { 1.0 };
        self.realized_r += fraction * sign * (exit_px - self.entry) / risk;
    }
}

/// 出场原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ExitReason {
    None,
    StopLoss,
    TakeProfit1,
    TakeProfit2,
    Timeout,
}

impl ExitReason {
    pub fn as_str(self) -> &'static str {
        match self {
            ExitReason::None => "none",
            ExitReason::StopLoss => "止损",
            ExitReason::TakeProfit1 => "止盈1",
            ExitReason::TakeProfit2 => "止盈2",
            ExitReason::Timeout => "超时平仓",
        }
    }
}

/// 一笔完整平仓事件（用于交易日志/复盘）。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ExitRecord {
    pub order_id: u64,
    pub reason: ExitReason,
    pub price: f64,
    pub time: i64,
    /// 已扣成本的净 R。
    pub net_r: f64,
}

/// 一根 K 线的出场推进结果。
#[derive(Debug, Clone)]
pub struct ExitAdvance {
    pub reason: ExitReason,
    pub price: Option<f64>,
    /// 本根是否刚触发 TP1 半仓。
    pub half_tp1: bool,
}

impl ExitAdvance {
    fn none() -> Self {
        Self {
            reason: ExitReason::None,
            price: None,
            half_tp1: false,
        }
    }
}

/// 模拟券商：维护挂单、单一持仓与成交记录。
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct PaperBroker {
    pub costs: ExecutionCosts,
    pub pending: Vec<Order>,
    pub position: Option<Position>,
    pub fills: Vec<Fill>,
    /// 每次完整平仓产生的事件（TP1 半仓不在这里，仅最终平仓）。
    pub exits: Vec<ExitRecord>,
    next_order_id: u64,
}

impl PaperBroker {
    pub fn new(costs: ExecutionCosts) -> Self {
        Self {
            costs,
            ..Default::default()
        }
    }

    /// 提交一笔挂单（风控由上层 RiskManager 负责）。
    pub fn submit(&mut self, mut order: Order) -> u64 {
        if order.id == 0 {
            self.next_order_id += 1;
            order.id = self.next_order_id;
        }
        order.status = OrderStatus::Pending;
        let id = order.id;
        self.pending.push(order);
        id
    }

    pub fn has_position(&self) -> bool {
        self.position.is_some()
    }

    /// 强制平仓（超时/手动）。
    pub fn force_close(&mut self, price: f64, time: i64) -> Option<Fill> {
        let pos = self.position.take()?;
        Some(self.finalize(pos, price, time, ExitReason::Timeout))
    }

    /// 推进一根已收盘 K 线：先处理挂单成交，再处理持仓出场。
    pub fn on_bar(&mut self, bar: &Bar) -> Vec<Fill> {
        let mut produced = Vec::new();

        // 1) 无持仓时，检查挂单成交（策略为单仓，同一根只成交第一笔）。
        if self.position.is_none() {
            if let Some(idx) = self.pending.iter().position(|o| fill_pending(o, bar)) {
                let order = self.pending.remove(idx);
                if let Some(entry) = order.entry {
                    let pos = Position::new(
                        order.id,
                        order.symbol.clone(),
                        order.side,
                        entry,
                        order.sl.unwrap_or(entry),
                        order.tp1.unwrap_or(entry),
                        order.tp2.unwrap_or(entry),
                        order.qty,
                        bar.time,
                    );
                    let fee = order.qty * entry * self.costs.rate();
                    let fill = Fill {
                        order_id: order.id,
                        symbol: order.symbol,
                        side: order.side,
                        qty: order.qty,
                        price: entry,
                        fee,
                        time: bar.time,
                    };
                    self.fills.push(fill.clone());
                    produced.push(fill);
                    self.position = Some(pos);
                }
            }
        }

        // 2) 持仓出场推进。
        let Some(mut pos) = self.position.take() else {
            return produced;
        };

        let advance = advance_exit(&pos, bar);
        if advance.reason == ExitReason::None {
            self.position = Some(pos);
            return produced;
        }

        if advance.half_tp1 {
            // TP1 平半仓：记录半仓成交与 R，剩余继续看 TP2/止损。
            let half_qty = pos.qty / 2.0;
            let tp1 = pos.tp1;
            let fee = half_qty * tp1 * self.costs.rate();
            let half_fill = Fill {
                order_id: pos.order_id,
                symbol: pos.symbol.clone(),
                side: pos.side,
                qty: half_qty,
                price: tp1,
                fee,
                time: bar.time,
            };
            self.fills.push(half_fill.clone());
            produced.push(half_fill);

            let risk = pos.initial_risk;
            if risk > 0.0 {
                let rr1 = (pos.tp1 - pos.entry).abs() / risk;
                pos.realized_r += 0.5 * rr1;
            }
            pos.half_closed = true;
            pos.qty = half_qty;

            // 同一根继续判断剩余半仓。
            let remaining = advance_remaining(&pos, bar);
            if remaining.reason == ExitReason::None {
                self.position = Some(pos);
                return produced;
            }
            let px = remaining.price.unwrap_or(bar.close);
            let fill = self.finalize(pos, px, bar.time, remaining.reason);
            produced.push(fill);
            return produced;
        }

        // 全仓出场（止损 / TP2 / tp2==tp1）。
        let px = advance.price.unwrap_or(bar.close);
        let fill = self.finalize(pos, px, bar.time, advance.reason);
        produced.push(fill);
        produced
    }

    fn finalize(&mut self, mut pos: Position, price: f64, time: i64, reason: ExitReason) -> Fill {
        pos.apply_final_exit(price);
        let fee = pos.qty * price * self.costs.rate();
        let fill = Fill {
            order_id: pos.order_id,
            symbol: pos.symbol.clone(),
            side: pos.side,
            qty: pos.qty,
            price,
            fee,
            time,
        };
        self.fills.push(fill.clone());

        let avg_exit = pos.avg_exit(price);
        let cost_r = self.costs.cost_r(pos.entry, avg_exit, pos.initial_risk);
        let net_r = pos.realized_r - cost_r;
        self.exits.push(ExitRecord {
            order_id: pos.order_id,
            reason,
            price,
            time,
            net_r,
        });
        fill
    }

    /// 当前持仓的净 R（已实现 R 减去按给定出场价估算的成本）。无持仓返回 None。
    pub fn net_r(&self, exit_px: Option<f64>) -> Option<f64> {
        let pos = self.position.as_ref()?;
        let risk = pos.initial_risk;
        let cost = match exit_px {
            Some(px) if risk > 0.0 => {
                let avg = pos.avg_exit(px);
                (pos.entry + avg) * self.costs.rate() / risk
            }
            _ => 0.0,
        };
        Some(pos.realized_r - cost)
    }
}

/// 挂单是否在本根成交。
///
/// 向上触发：买入止损、卖出限价（价格在当前价上方）；
/// 向下触发：买入限价、卖出止损（价格在当前价下方）。
fn fill_pending(order: &Order, bar: &Bar) -> bool {
    let Some(entry) = order.entry else {
        return false;
    };
    let up = (order.kind == OrderKind::Stop) == (order.side == Side::Long);
    if up {
        bar.high >= entry
    } else {
        bar.low <= entry
    }
}

/// 未平半仓阶段的出场判断（保守：同根双触按止损）。
fn advance_exit(pos: &Position, bar: &Bar) -> ExitAdvance {
    if pos.half_closed {
        return advance_remaining(pos, bar);
    }

    let (hit_sl, hit_tp1) = if pos.side == Side::Long {
        (bar.low <= pos.sl, bar.high >= pos.tp1)
    } else {
        (bar.high >= pos.sl, bar.low <= pos.tp1)
    };

    if hit_sl && hit_tp1 {
        return ExitAdvance {
            reason: ExitReason::StopLoss,
            price: Some(pos.sl),
            half_tp1: false,
        };
    }
    if hit_sl {
        return ExitAdvance {
            reason: ExitReason::StopLoss,
            price: Some(pos.sl),
            half_tp1: false,
        };
    }
    if hit_tp1 {
        return ExitAdvance {
            reason: ExitReason::TakeProfit1,
            price: Some(pos.tp1),
            half_tp1: true,
        };
    }
    ExitAdvance::none()
}

/// 已平半仓后的剩余仓位判断（原始止损扛到 TP2）。
fn advance_remaining(pos: &Position, bar: &Bar) -> ExitAdvance {
    if (pos.tp2 - pos.tp1).abs() < f64::EPSILON {
        return ExitAdvance {
            reason: ExitReason::TakeProfit2,
            price: Some(pos.tp2),
            half_tp1: false,
        };
    }

    let (hit_sl, hit_tp2) = if pos.side == Side::Long {
        (bar.low <= pos.sl, bar.high >= pos.tp2)
    } else {
        (bar.high >= pos.sl, bar.low <= pos.tp2)
    };

    if hit_sl && hit_tp2 {
        return ExitAdvance {
            reason: ExitReason::StopLoss,
            price: Some(pos.sl),
            half_tp1: false,
        };
    }
    if hit_tp2 {
        return ExitAdvance {
            reason: ExitReason::TakeProfit2,
            price: Some(pos.tp2),
            half_tp1: false,
        };
    }
    if hit_sl {
        return ExitAdvance {
            reason: ExitReason::StopLoss,
            price: Some(pos.sl),
            half_tp1: false,
        };
    }
    ExitAdvance::none()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bar(time: i64, o: f64, h: f64, l: f64, c: f64) -> Bar {
        Bar::new(time, o, h, l, c, 0.0)
    }

    fn long_order(entry: f64, sl: f64, tp1: f64, tp2: f64) -> Order {
        Order::new(
            1,
            "BTCUSDT",
            Side::Long,
            OrderKind::Stop,
            1.0,
            Some(entry),
            Some(sl),
            Some(tp1),
            Some(tp2),
            0,
        )
    }

    #[test]
    fn long_stop_fills_tp1_half_then_tp2() {
        let mut broker = PaperBroker::new(ExecutionCosts::default());
        broker.submit(long_order(100.0, 95.0, 105.0, 110.0));

        let fills = broker.on_bar(&bar(1, 100.0, 101.0, 99.5, 100.5));
        assert_eq!(fills.len(), 1);
        assert!(broker.has_position());

        // TP1：产生半仓成交，持仓仍在。
        let fills = broker.on_bar(&bar(2, 100.5, 105.5, 100.0, 105.0));
        assert_eq!(fills.len(), 1);
        assert_eq!(fills[0].qty, 0.5);
        let pos = broker.position.as_ref().unwrap();
        assert!(pos.half_closed);
        assert_eq!(pos.qty, 0.5);
        assert!((pos.realized_r - 0.5).abs() < 1e-9);

        // TP2：剩余半仓全平。
        let fills = broker.on_bar(&bar(3, 105.0, 110.5, 104.5, 110.0));
        assert_eq!(fills.len(), 1);
        assert_eq!(fills[0].qty, 0.5);
        assert!(!broker.has_position());
    }

    #[test]
    fn same_bar_sl_and_tp1_conservative_sl_first() {
        let mut broker = PaperBroker::new(ExecutionCosts::default());
        broker.submit(long_order(100.0, 95.0, 105.0, 110.0));
        broker.on_bar(&bar(1, 100.0, 101.0, 99.5, 100.5));

        let fills = broker.on_bar(&bar(2, 100.0, 106.0, 94.0, 96.0));
        assert_eq!(fills.len(), 1);
        assert_eq!(fills[0].price, 95.0);
        assert_eq!(fills[0].qty, 1.0);
        assert!(!broker.has_position());
    }

    #[test]
    fn short_limit_fills_on_high_and_tp1_below() {
        let mut broker = PaperBroker::new(ExecutionCosts::default());
        let order = Order::new(
            2,
            "BTCUSDT",
            Side::Short,
            OrderKind::Limit,
            1.0,
            Some(100.0),
            Some(105.0),
            Some(95.0),
            Some(90.0),
            0,
        );
        broker.submit(order);
        broker.on_bar(&bar(1, 99.0, 100.5, 98.0, 100.0));
        assert!(broker.has_position());

        let fills = broker.on_bar(&bar(2, 100.0, 100.2, 94.5, 95.5));
        assert_eq!(fills.len(), 1);
        assert_eq!(fills[0].qty, 0.5);
        assert!(broker.position.as_ref().unwrap().half_closed);
    }

    #[test]
    fn tp2_equals_tp1_closes_full_at_tp1() {
        let mut broker = PaperBroker::new(ExecutionCosts::default());
        broker.submit(long_order(100.0, 95.0, 105.0, 105.0));
        broker.on_bar(&bar(1, 100.0, 101.0, 99.5, 100.5));
        let fills = broker.on_bar(&bar(2, 100.5, 105.5, 100.0, 105.0));
        // tp2==tp1：半仓 TP1 与剩余半仓 TP2 在同价各记一笔。
        assert_eq!(fills.len(), 2);
        assert!(fills.iter().all(|f| (f.price - 105.0).abs() < 1e-9));
        assert!(fills.iter().all(|f| (f.qty - 0.5).abs() < 1e-9));
        assert!(!broker.has_position());
    }

    #[test]
    fn costs_reduce_r() {
        let costs = ExecutionCosts::new(10.0, 5.0, 2.0);
        assert!(costs.rate() > 0.0);
        // entry=100, avg_exit=105, risk=5 -> (205 * 0.0012)/5
        let c = costs.cost_r(100.0, 105.0, 5.0);
        assert!((c - 0.0492).abs() < 1e-9);
    }

    #[test]
    fn no_fill_when_range_does_not_cross_entry() {
        let mut broker = PaperBroker::new(ExecutionCosts::default());
        broker.submit(long_order(100.0, 95.0, 105.0, 110.0));
        let fills = broker.on_bar(&bar(1, 90.0, 95.0, 89.0, 94.0));
        assert!(fills.is_empty());
        assert!(!broker.has_position());
    }
}
