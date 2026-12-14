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

/// 成交价滑点模型（基点 bps，1 bp = 0.01%）。默认 [`SlippageModel::Fixed`] 为 0，
/// 与旧行为完全一致：不改变成交价，只经 [`ExecutionCosts`] 折算费用与 R。
///
/// 滑点作用于**实际成交价**：买入方向（多头开仓、空头平仓）成交价上移，
/// 卖出方向（空头开仓、多头平仓）成交价下移。止损/止盈的触发判定仍使用原始 OHLC，
/// 触发后再按方向加滑点成交（保守，不引入未来函数）。
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SlippageModel {
    /// 固定不利滑点。
    Fixed { bps: f64 },
    /// 成交量冲击：`bps = base_bps + impact_coef × (order_qty / bar_volume)`，
    /// 受 `max_bps` 封顶；`bar_volume <= 0` 时回退 `base_bps`（不除零、不 panic）。
    VolumeImpact {
        base_bps: f64,
        impact_coef: f64,
        max_bps: f64,
    },
}

impl Default for SlippageModel {
    fn default() -> Self {
        Self::Fixed { bps: 0.0 }
    }
}

impl SlippageModel {
    /// 本笔成交适用的滑点 bps（非负）。
    pub fn bps(self, qty: f64, bar_volume: f64) -> f64 {
        match self {
            Self::Fixed { bps } => bps.max(0.0),
            Self::VolumeImpact {
                base_bps,
                impact_coef,
                max_bps,
            } => {
                let ratio = if bar_volume > 0.0 {
                    qty / bar_volume
                } else {
                    0.0
                };
                let raw = base_bps.max(0.0) + impact_coef.max(0.0) * ratio;
                raw.min(max_bps.max(0.0))
            }
        }
    }

    /// 应用滑点后的成交价。`buy_side` 为买入方向（多头开仓 / 空头平仓）。
    pub fn apply(self, price: f64, qty: f64, bar_volume: f64, buy_side: bool) -> f64 {
        let bps = self.bps(qty, bar_volume);
        let factor = 1.0 + (bps / 10_000.0) * if buy_side { 1.0 } else { -1.0 };
        price * factor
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
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct PaperBroker {
    pub costs: ExecutionCosts,
    /// 成交价滑点模型（默认 0，不改变成交价）。
    pub slippage: SlippageModel,
    /// 单笔最多吃当根成交量的比例；`0.0` 表示不限制（沿用全成语义）。
    pub participation_rate: f64,
    /// 单笔最大成交数量；`None` 表示不限制。
    pub max_fill_qty: Option<f64>,
    pub pending: Vec<Order>,
    pub position: Option<Position>,
    pub fills: Vec<Fill>,
    /// 每次完整平仓产生的事件（TP1 半仓不在这里，仅最终平仓）。
    pub exits: Vec<ExitRecord>,
    next_order_id: u64,
}

impl Default for PaperBroker {
    fn default() -> Self {
        Self {
            costs: ExecutionCosts::default(),
            slippage: SlippageModel::default(),
            participation_rate: 0.0,
            max_fill_qty: None,
            pending: Vec::new(),
            position: None,
            fills: Vec::new(),
            exits: Vec::new(),
            next_order_id: 0,
        }
    }
}

impl PaperBroker {
    pub fn new(costs: ExecutionCosts) -> Self {
        Self {
            costs,
            ..Default::default()
        }
    }

    /// 本根可成交数量：参与率限制 + 单笔上限；`participation_rate <= 0` 时不按成交量限制。
    fn available_qty(&self, wanted: f64, bar_volume: f64) -> f64 {
        let mut avail = wanted;
        if self.participation_rate > 0.0 {
            avail = avail.min(bar_volume * self.participation_rate);
        }
        if let Some(max) = self.max_fill_qty {
            avail = avail.min(max);
        }
        avail.max(0.0)
    }

    /// 加权平均价；无既有数量时直接返回新价。
    fn weighted_avg(prev_price: f64, prev_qty: f64, new_price: f64, new_qty: f64) -> f64 {
        let total = prev_qty + new_qty;
        if total <= 0.0 {
            return new_price;
        }
        (prev_price * prev_qty + new_price * new_qty) / total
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

    /// 撤销挂单：剩余数量不再成交，订单标记为 `Canceled`。
    pub fn cancel_pending(&mut self, order_id: u64) {
        if let Some(idx) = self.pending.iter().position(|o| o.id == order_id) {
            self.pending[idx].status = OrderStatus::Canceled;
            self.pending.remove(idx);
        }
    }

    pub fn has_position(&self) -> bool {
        self.position.is_some()
    }

    /// 尚未成交（含部分成交后剩余）的挂单笔数。
    pub fn pending_count(&self) -> usize {
        self.pending.len()
    }

    /// 尚未成交的剩余挂单数量合计。
    pub fn pending_remaining_qty(&self) -> f64 {
        self.pending
            .iter()
            .map(|o| (o.qty - o.filled_qty).max(0.0))
            .sum()
    }

    /// 当前持仓数量（无持仓为 0）。
    pub fn open_qty(&self) -> f64 {
        self.position.as_ref().map(|p| p.qty).unwrap_or(0.0)
    }

    /// 强制平仓（超时/手动）。`bar_volume` 仅用于冲击滑点模型；无 K 线上下文时传 0。
    pub fn force_close(&mut self, price: f64, time: i64) -> Option<Fill> {
        let pos = self.position.take()?;
        Some(self.finalize(pos, price, time, ExitReason::Timeout, 0.0))
    }

    /// 推进一根已收盘 K 线：先处理挂单成交（含部分成交续填），再处理持仓出场。
    pub fn on_bar(&mut self, bar: &Bar) -> Vec<Fill> {
        let mut produced = Vec::new();

        // 1) 挂单成交：首笔建仓；部分成交后的剩余数量在后续 K 线继续并入同一持仓。
        if let Some(idx) = self
            .pending
            .iter()
            .position(|o| o.is_active() && fill_pending(o, bar))
        {
            let mut order = self.pending[idx].clone();
            let Some(base_entry) = order.entry else {
                self.pending.remove(idx);
                return self.advance_position(bar, produced);
            };
            let remaining = (order.qty - order.filled_qty).max(0.0);
            let avail = self.available_qty(remaining, bar.volume);
            if avail > 0.0 && remaining > 0.0 {
                let fill_qty = avail.min(remaining);
                let buy_side = order.side == Side::Long;
                let fill_price = self
                    .slippage
                    .apply(base_entry, fill_qty, bar.volume, buy_side);

                let prev_qty = order.filled_qty;
                order.filled_qty += fill_qty;
                order.avg_fill_price =
                    Self::weighted_avg(order.avg_fill_price, prev_qty, fill_price, fill_qty);
                let full = order.filled_qty >= order.qty - f64::EPSILON;
                order.status = if full {
                    OrderStatus::Filled
                } else {
                    OrderStatus::PartiallyFilled
                };

                let fee = fill_qty * fill_price * self.costs.rate();
                let fill = Fill {
                    order_id: order.id,
                    symbol: order.symbol.clone(),
                    side: order.side,
                    qty: fill_qty,
                    price: fill_price,
                    fee,
                    time: bar.time,
                };
                self.fills.push(fill.clone());
                produced.push(fill);

                match &mut self.position {
                    Some(pos) if pos.order_id == order.id => {
                        pos.entry = Self::weighted_avg(pos.entry, pos.qty, fill_price, fill_qty);
                        pos.qty += fill_qty;
                    }
                    _ => {
                        let pos = Position::new(
                            order.id,
                            order.symbol.clone(),
                            order.side,
                            fill_price,
                            order.sl.unwrap_or(base_entry),
                            order.tp1.unwrap_or(base_entry),
                            order.tp2.unwrap_or(base_entry),
                            fill_qty,
                            bar.time,
                        );
                        self.position = Some(pos);
                    }
                }

                if full {
                    self.pending.remove(idx);
                } else {
                    self.pending[idx] = order;
                }
            }
        }

        self.advance_position(bar, produced)
    }

    /// 持仓出场推进（TP1 半仓 / 止损 / TP2 / 超时）。
    fn advance_position(&mut self, bar: &Bar, mut produced: Vec<Fill>) -> Vec<Fill> {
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
            let buy_side = pos.side == Side::Short;
            let half_price = self.slippage.apply(pos.tp1, half_qty, bar.volume, buy_side);
            let fee = half_qty * half_price * self.costs.rate();
            let half_fill = Fill {
                order_id: pos.order_id,
                symbol: pos.symbol.clone(),
                side: pos.side,
                qty: half_qty,
                price: half_price,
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
            let fill = self.finalize(pos, px, bar.time, remaining.reason, bar.volume);
            produced.push(fill);
            return produced;
        }

        // 全仓出场（止损 / TP2 / tp2==tp1）。
        let px = advance.price.unwrap_or(bar.close);
        let fill = self.finalize(pos, px, bar.time, advance.reason, bar.volume);
        produced.push(fill);
        produced
    }

    fn finalize(
        &mut self,
        mut pos: Position,
        price: f64,
        time: i64,
        reason: ExitReason,
        bar_volume: f64,
    ) -> Fill {
        let buy_side = pos.side == Side::Short;
        let exit_price = self.slippage.apply(price, pos.qty, bar_volume, buy_side);
        pos.apply_final_exit(exit_price);
        let fee = pos.qty * exit_price * self.costs.rate();
        let fill = Fill {
            order_id: pos.order_id,
            symbol: pos.symbol.clone(),
            side: pos.side,
            qty: pos.qty,
            price: exit_price,
            fee,
            time,
        };
        self.fills.push(fill.clone());

        let avg_exit = pos.avg_exit(exit_price);
        let cost_r = self.costs.cost_r(pos.entry, avg_exit, pos.initial_risk);
        let net_r = pos.realized_r - cost_r;
        self.exits.push(ExitRecord {
            order_id: pos.order_id,
            reason,
            price: exit_price,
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
        bar_v(time, o, h, l, c, 0.0)
    }

    fn bar_v(time: i64, o: f64, h: f64, l: f64, c: f64, vol: f64) -> Bar {
        Bar::new(time, o, h, l, c, vol)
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

    #[test]
    fn fixed_slippage_moves_entry_and_exit_price_by_side() {
        // 多头开仓 = 买入方向，成交价上移；空头开仓 = 卖出方向，成交价下移。
        let mut long = PaperBroker::new(ExecutionCosts::default());
        long.slippage = SlippageModel::Fixed { bps: 100.0 };
        long.submit(long_order(100.0, 95.0, 105.0, 110.0));
        let lf = long.on_bar(&bar(1, 100.0, 101.0, 99.5, 100.5));
        assert!((lf[0].price - 101.0).abs() < 1e-9);

        let mut short = PaperBroker::new(ExecutionCosts::default());
        short.slippage = SlippageModel::Fixed { bps: 100.0 };
        let so = Order::new(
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
        short.submit(so);
        let sf = short.on_bar(&bar(1, 99.0, 100.5, 98.0, 100.0));
        assert!((sf[0].price - 99.0).abs() < 1e-9);

        // 多头平仓 = 卖出方向，出场价下移。
        let exit = long.force_close(95.0, 2).unwrap();
        assert!((exit.price - 94.05).abs() < 1e-9);
    }

    #[test]
    fn impact_slippage_scales_with_qty_volume_and_caps() {
        let impact = SlippageModel::VolumeImpact {
            base_bps: 10.0,
            impact_coef: 200.0,
            max_bps: 50.0,
        };
        // ratio = 10/20 = 0.5 → 10 + 100 = 110，封顶 50。
        assert!((impact.bps(10.0, 20.0) - 50.0).abs() < 1e-9);
        // volume <= 0 回退 base_bps，不除零。
        assert!((impact.bps(10.0, 0.0) - 10.0).abs() < 1e-9);

        let uncapped = SlippageModel::VolumeImpact {
            base_bps: 10.0,
            impact_coef: 20.0,
            max_bps: 500.0,
        };
        assert!((uncapped.bps(10.0, 20.0) - 20.0).abs() < 1e-9);
    }

    #[test]
    fn zero_slippage_leaves_price_unchanged() {
        let zero = SlippageModel::default();
        assert!((zero.apply(100.0, 1.0, 50.0, true) - 100.0).abs() < 1e-9);
        assert!((zero.apply(100.0, 1.0, 50.0, false) - 100.0).abs() < 1e-9);
        assert_eq!(zero.bps(1.0, 0.0), 0.0);
    }

    #[test]
    fn partial_fill_then_remaining_fills_on_next_bar() {
        let mut broker = PaperBroker::new(ExecutionCosts::default());
        broker.participation_rate = 0.5;
        let mut order = long_order(100.0, 95.0, 105.0, 110.0);
        order.qty = 2.0;
        broker.submit(order);

        let first = broker.on_bar(&bar_v(1, 100.0, 101.0, 99.5, 100.5, 2.0));
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].qty, 1.0);
        let pos = broker.position.as_ref().unwrap();
        assert_eq!(pos.qty, 1.0);
        let pending = &broker.pending[0];
        assert_eq!(pending.status, OrderStatus::PartiallyFilled);
        assert_eq!(pending.filled_qty, 1.0);

        let second = broker.on_bar(&bar_v(2, 100.5, 101.5, 100.0, 101.0, 2.0));
        assert_eq!(second.len(), 1);
        assert_eq!(second[0].qty, 1.0);
        assert_eq!(broker.pending_count(), 0);
        let pos = broker.position.as_ref().unwrap();
        assert_eq!(pos.qty, 2.0);
        // 零滑点两笔同价，加权均价仍为 100。
        assert!((pos.entry - 100.0).abs() < 1e-9);
    }

    #[test]
    fn participation_gates_zero_volume_and_unlimited_when_zero() {
        // 参与率 > 0 且 volume = 0：本根不可成交，挂单继续等待。
        let mut gated = PaperBroker::new(ExecutionCosts::default());
        gated.participation_rate = 0.5;
        gated.submit(long_order(100.0, 95.0, 105.0, 110.0));
        let fills = gated.on_bar(&bar(1, 100.0, 101.0, 99.5, 100.5));
        assert!(fills.is_empty());
        assert_eq!(gated.pending_count(), 1);
        assert!(!gated.has_position());

        // 参与率 = 0：不按成交量限制，volume = 0 也照常成交（旧语义）。
        let mut unlimited = PaperBroker::new(ExecutionCosts::default());
        unlimited.submit(long_order(100.0, 95.0, 105.0, 110.0));
        let fills = unlimited.on_bar(&bar(1, 100.0, 101.0, 99.5, 100.5));
        assert_eq!(fills.len(), 1);
        assert!(unlimited.has_position());
    }

    #[test]
    fn participation_one_eats_full_bar_volume() {
        let mut broker = PaperBroker::new(ExecutionCosts::default());
        broker.participation_rate = 1.0;
        let mut order = long_order(100.0, 95.0, 105.0, 110.0);
        order.qty = 2.0;
        broker.submit(order);
        let fills = broker.on_bar(&bar_v(1, 100.0, 101.0, 99.5, 100.5, 1.0));
        assert_eq!(fills[0].qty, 1.0);
        assert_eq!(broker.pending[0].status, OrderStatus::PartiallyFilled);
    }

    #[test]
    fn leftover_pending_and_open_qty_reported() {
        let mut broker = PaperBroker::new(ExecutionCosts::default());
        let id = broker.submit(long_order(100.0, 95.0, 105.0, 110.0));
        // 价格区间不跨 entry，挂单全程未成交。
        broker.on_bar(&bar(1, 90.0, 95.0, 89.0, 94.0));
        assert_eq!(broker.pending_count(), 1);
        assert_eq!(broker.pending_remaining_qty(), 1.0);
        assert_eq!(broker.open_qty(), 0.0);

        broker.cancel_pending(id);
        assert_eq!(broker.pending_count(), 0);
        assert_eq!(broker.pending_remaining_qty(), 0.0);
    }
}
