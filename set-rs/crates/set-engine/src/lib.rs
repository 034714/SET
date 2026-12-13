//! 逐根 K 线回测/模拟运行器。
//!
//! 当前内置一个**确定性的 EMA 金叉/死叉 + ATR 止损止盈**基线策略，用于在没有
//! LLM 时也能跑通"信号→挂单→撮合→TP1 半仓/TP2/止损/超时→交易日志"的完整闭环。
//! 后续会把 LLM 决策（`set-decision`）作为可替换的信号源接入同一运行器。
//!
//! 口径：信号在第 i 根收盘确认，订单在第 i+1 根开盘提交（避免未来函数）；
//! 成交与出场由 [`set_broker::PaperBroker`] 按保守 OHLC 规则处理。

use std::collections::{HashMap, HashSet};

use serde::Serialize;

use set_broker::{
    enforce_levels, ExecutionCosts, ExitReason, Order, OrderKind, RulePolicy, Side,
    TradeJournal, TradeRecord,
};
use set_core::model::Bar;
use set_decision::{CardDecision, CardResult, ExperienceCard};

mod strategy;
pub use strategy::{
    DecisionMapStrategy, EmaStrategy, ScriptedStrategy, Strategy, StrategySignal,
};

/// 回测引擎参数。
#[derive(Debug, Clone)]
pub struct EngineConfig {
    pub symbol: String,
    pub fast: usize,
    pub slow: usize,
    pub atr_period: usize,
    /// 止损距离 = atr_sl_mult × ATR。
    pub atr_sl_mult: f64,
    /// TP1 盈亏比（相对初始风险）。
    pub rr: f64,
    /// TP2 盈亏比（相对初始风险）。
    pub tp2_r_mult: f64,
    /// 最大持仓 K 线数，超时按当根收盘强平。
    pub max_hold_bars: usize,
    pub qty: f64,
    pub costs: ExecutionCosts,
    pub policy: RulePolicy,
    /// 经验卡周期标签（如 15m / 1h）。
    pub cycle: String,
    /// 策略名称（写入经验卡理由，区分 AI 与基线）。
    pub strategy_name: String,
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            symbol: "BTCUSDT".to_string(),
            fast: 9,
            slow: 21,
            atr_period: 14,
            atr_sl_mult: 1.5,
            rr: 1.2,
            tp2_r_mult: 2.0,
            max_hold_bars: 50,
            qty: 0.1,
            costs: ExecutionCosts::default(),
            policy: RulePolicy::default(),
            cycle: "15m".to_string(),
            strategy_name: "EMA基线".to_string(),
        }
    }
}

/// 平仓并同步沉淀经验卡。
fn close_and_card(
    journal: &mut TradeJournal,
    cards: &mut Vec<ExperienceCard>,
    id: u64,
    price: f64,
    time: i64,
    outcome: &str,
    net_r: f64,
    cycle: &str,
    strategy: &str,
) {
    journal.close(id, price, time, outcome, net_r);
    if let Some(r) = journal.records().iter().find(|x| x.order_id == id) {
        cards.push(card_from_record(r, cycle, strategy));
    }
}

/// 由一笔已平仓交易生成经验卡（Rust 侧简化版，可在界面备注/编辑）。
fn card_from_record(r: &TradeRecord, cycle: &str, strategy: &str) -> ExperienceCard {
    let outcome = r.outcome.clone().unwrap_or_else(|| "平仓".to_string());
    let mut card = ExperienceCard::new(
        format!("bt_{}_{}", r.order_id, r.closed_time.unwrap_or(r.opened_time)),
        cycle,
        format!(
            "{strategy}：{outcome}；入场 {:.2}，止损 {:.2}，TP1 {:.2}，TP2 {:.2}",
            r.entry, r.sl, r.tp1, r.tp2
        ),
    );
    card.created_time = r.closed_time.unwrap_or(r.opened_time);
    card.decision = Some(CardDecision {
        action: "place_limit".to_string(),
        side: match r.side {
            Side::Long => "long".to_string(),
            Side::Short => "short".to_string(),
        },
        entry: r.entry,
        sl: r.sl,
        tp1: r.tp1,
        tp2: r.tp2,
    });
    card.result = Some(CardResult {
        outcome,
        r: r.net_r,
        net_r: r.net_r,
    });
    card
}

/// 回测结果。
#[derive(Debug, Clone, Serialize)]
pub struct BacktestResult {
    pub bars: usize,
    pub signals: usize,
    pub closed: usize,
    pub final_net_r: f64,
    pub win_rate: f64,
    pub total_net_r: f64,
    pub records: Vec<TradeRecord>,
    /// 每笔平仓自动生成的经验卡。
    pub cards: Vec<ExperienceCard>,
}

/// 回测运行器。
pub struct BacktestRunner {
    cfg: EngineConfig,
    strategy: Box<dyn Strategy>,
}

impl BacktestRunner {
    /// 使用默认 EMA 金叉/死叉基线策略。
    pub fn new(cfg: EngineConfig) -> Self {
        let strategy = EmaStrategy::new(cfg.fast, cfg.slow, cfg.atr_period);
        Self::with_strategy(cfg, Box::new(strategy))
    }

    /// 使用自定义信号源（如 LLM 策略、脚本回放）。
    pub fn with_strategy(cfg: EngineConfig, strategy: Box<dyn Strategy>) -> Self {
        Self { cfg, strategy }
    }

    pub fn run(&mut self, bars: &[Bar]) -> BacktestResult {
        let n = bars.len();
        self.strategy.prepare(bars);
        let warmup = self.strategy.warmup();

        let mut broker = set_broker::PaperBroker::new(self.cfg.costs);
        let mut journal = TradeJournal::new();
        let mut cards: Vec<ExperienceCard> = Vec::new();

        // 已提交订单的价位（成交当根可能已平仓，需保留用于建交易记录）。
        let mut orders: HashMap<u64, Order> = HashMap::new();
        let mut opened: HashSet<u64> = HashSet::new();
        let mut seen_fills = 0usize;
        let mut open_id: Option<u64> = None;
        let mut entry_bar: Option<usize> = None;

        // 上一根收盘产生、待本根开盘提交的信号。
        let mut pending: Option<StrategySignal> = None;
        let mut signals = 0usize;

        for i in 0..n {
            // 1) 信号在本根开盘提交（避免用当根收盘成交的未来函数）。
            if let Some(sig) = pending.take() {
                if broker.position.is_none() && broker.pending.is_empty() {
                    let entry = sig.entry.unwrap_or(bars[i].open);

                    // 显式完整价位（LLM）优先；否则按 ATR 推导（EMA 基线）。
                    let derived: Option<(f64, f64, f64, f64)> = if sig.has_full_levels() {
                        Some((
                            sig.sl.unwrap(),
                            sig.tp1.unwrap(),
                            sig.tp2.unwrap(),
                            sig.atr,
                        ))
                    } else if sig.atr > 0.0 {
                        let risk = self.cfg.atr_sl_mult * sig.atr;
                        let (sl, tp1, tp2) = match sig.side {
                            Side::Long => (
                                entry - risk,
                                entry + self.cfg.rr * risk,
                                entry + self.cfg.tp2_r_mult * risk,
                            ),
                            Side::Short => (
                                entry + risk,
                                entry - self.cfg.rr * risk,
                                entry - self.cfg.tp2_r_mult * risk,
                            ),
                        };
                        Some((sl, tp1, tp2, sig.atr))
                    } else {
                        // 既无显式价位、也无有效 ATR，无法定义风险，跳过本信号。
                        None
                    };

                    if let Some((raw_sl, raw_tp1, raw_tp2, atr_value)) = derived {
                        // 应用规则（方向/盈亏比/TP2 顺序/最小距离）；规则报错时回退原始价位。
                        let (sl, tp1, tp2) = if atr_value > 0.0 {
                            match enforce_levels(
                                sig.side,
                                entry,
                                raw_sl,
                                raw_tp1,
                                raw_tp2,
                                atr_value,
                                &self.cfg.policy,
                            ) {
                                Ok(e) => (e.sl, e.tp1, e.tp2),
                                Err(_) => (raw_sl, raw_tp1, raw_tp2),
                            }
                        } else {
                            (raw_sl, raw_tp1, raw_tp2)
                        };
                        let order = Order::new(
                            0,
                            self.cfg.symbol.clone(),
                            sig.side,
                            OrderKind::Limit,
                            self.cfg.qty,
                            Some(entry),
                            Some(sl),
                            Some(tp1),
                            Some(tp2),
                            bars[i].time,
                        );
                        let id = broker.submit(order.clone());
                        orders.insert(id, order);
                    }
                }
            }

            // 2) 推进本根 K 线（挂单成交 + 持仓出场）。
            broker.on_bar(&bars[i]);

            // 3) 处理新增成交：首笔为开仓，建立交易记录。
            for fill in &broker.fills[seen_fills..] {
                if !opened.contains(&fill.order_id) {
                    opened.insert(fill.order_id);
                    if let Some(order) = orders.get(&fill.order_id) {
                        let rec = TradeRecord::open(
                            fill.order_id,
                            order.symbol.clone(),
                            order.side,
                            fill.price,
                            order.sl.unwrap_or(fill.price),
                            order.tp1.unwrap_or(fill.price),
                            order.tp2.unwrap_or(fill.price),
                            order.qty,
                            fill.time,
                        );
                        journal.open(rec);
                        open_id = Some(fill.order_id);
                        entry_bar = Some(i);
                    }
                }
            }
            seen_fills = broker.fills.len();

            // 4) 处理平仓事件。
            while let Some(ex) = broker.exits.pop() {
                if let Some(id) = open_id {
                    if id == ex.order_id {
                        close_and_card(
                            &mut journal,
                            &mut cards,
                            id,
                            ex.price,
                            ex.time,
                            ex.reason.as_str(),
                            ex.net_r,
                            &self.cfg.cycle,
                            &self.cfg.strategy_name,
                        );
                        open_id = None;
                        entry_bar = None;
                    }
                }
            }

            // 5) 超时强平（按当根收盘）。
            if broker.has_position() {
                if let Some(eb) = entry_bar {
                    if i - eb >= self.cfg.max_hold_bars {
                        broker.force_close(bars[i].close, bars[i].time);
                        while let Some(ex) = broker.exits.pop() {
                            if let Some(id) = open_id {
                                if id == ex.order_id {
                                    close_and_card(
                                        &mut journal,
                                        &mut cards,
                                        id,
                                        ex.price,
                                        ex.time,
                                        ExitReason::Timeout.as_str(),
                                        ex.net_r,
                                        &self.cfg.cycle,
                                        &self.cfg.strategy_name,
                                    );
                                    open_id = None;
                                    entry_bar = None;
                                }
                            }
                        }
                    }
                }
            }

            // 6) 收盘由策略产生信号，延迟到下一根开盘成交。
            if i >= warmup && i + 1 < n && broker.position.is_none() && broker.pending.is_empty() {
                if let Some(sig) = self.strategy.evaluate(bars, i) {
                    pending = Some(sig);
                    signals += 1;
                }
            }
        }

        // 7) 末尾按最后收盘价强平剩余持仓。
        if broker.has_position() {
            if let Some(last) = bars.last() {
                broker.force_close(last.close, last.time);
                while let Some(ex) = broker.exits.pop() {
                    if let Some(id) = open_id {
                        if id == ex.order_id {
                            close_and_card(
                                &mut journal,
                                &mut cards,
                                id,
                                ex.price,
                                ex.time,
                                ex.reason.as_str(),
                                ex.net_r,
                                &self.cfg.cycle,
                                &self.cfg.strategy_name,
                            );
                        }
                    }
                }
            }
        }

        let summary = journal.summary();
        BacktestResult {
            bars: n,
            signals,
            closed: summary.closed,
            final_net_r: summary.total_net_r,
            win_rate: summary.win_rate,
            total_net_r: summary.total_net_r,
            records: journal.records().to_vec(),
            cards,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use set_core::model::Bar;

    fn synthetic_bars() -> Vec<Bar> {
        // 先跌后涨再跌，制造若干交叉；价格在 100 附近。
        let mut bars = Vec::new();
        let mut price: f64 = 100.0;
        let seq = [
            -1.0, -0.8, -0.6, -0.4, -0.2, 0.1, 0.3, 0.5, 0.7, 0.9, 1.1, 1.0, 0.8,
            0.5, 0.2, -0.1, -0.3, -0.5, -0.7, -0.9, -1.0, -0.8, -0.5, -0.2, 0.1,
            0.4, 0.7, 1.0, 1.2, 1.1,
        ];
        for (i, d) in seq.iter().enumerate() {
            let open = price;
            let close = price + d;
            let high = open.max(close) + 0.1;
            let low = open.min(close) - 0.1;
            bars.push(Bar {
                time: 1_700_000_000 + (i as i64) * 900,
                open,
                high,
                low,
                close,
                volume: 100.0,
            });
            price = close;
        }
        bars
    }

    #[test]
    fn runs_without_panic_and_produces_summary() {
        let mut runner = BacktestRunner::new(EngineConfig::default());
        let result = runner.run(&synthetic_bars());
        assert_eq!(result.bars, 30);
        // 结果可序列化。
        let json = serde_json::to_value(&result).unwrap();
        assert!(json["bars"].is_number());
        // 所有记录要么已平仓，要么在末尾被强平（不应残留未闭合）。
        for r in &result.records {
            assert!(r.is_closed(), "存在未平仓记录: {}", r.order_id);
        }
        // 每笔平仓都应沉淀一张经验卡。
        assert_eq!(result.cards.len(), result.closed);
        if let Some(c) = result.cards.first() {
            assert!(c.decision.is_some());
            assert!(c.result.is_some());
        }
    }

    #[test]
    fn permissive_policy_still_runs() {
        let mut cfg = EngineConfig::default();
        cfg.policy = RulePolicy::permissive();
        let mut runner = BacktestRunner::new(cfg);
        let result = runner.run(&synthetic_bars());
        assert_eq!(result.bars, 30);
    }

    #[test]
    fn scripted_strategy_uses_explicit_levels() {
        let bars = synthetic_bars();
        // 在第 5 根收盘给一个带完整价位的做多信号，下一根开盘成交。
        let sig = StrategySignal::with_levels(
            Side::Long,
            1.0,
            bars[6].open,
            bars[6].open - 1.0,
            bars[6].open + 1.2,
            bars[6].open + 2.4,
            "脚本做多",
        );
        let strategy = ScriptedStrategy::new(0).at(5, sig);
        let mut runner =
            BacktestRunner::with_strategy(EngineConfig::default(), Box::new(strategy));
        let result = runner.run(&bars);
        assert_eq!(result.signals, 1);
        assert_eq!(result.closed, 1);
        let rec = &result.records[0];
        assert_eq!(rec.side, Side::Long);
        // 显式止损/止盈被保留（未被 ATR 推导覆盖）。
        assert!((rec.sl - (bars[6].open - 1.0)).abs() < 1e-9);
        assert_eq!(result.cards.len(), 1);
    }

    #[test]
    fn decision_map_strategy_parses_ai_json() {
        use set_decision::parse_ai_decision;
        let bars = synthetic_bars();
        let ai = parse_ai_decision(
            r#"{"action":"place_limit","side":"long","entry":100.0,"sl":99.0,"tp1":101.2,"tp2":102.4,"reason":"AI"}"#,
        )
        .unwrap();
        let mut map = HashMap::new();
        map.insert(5, ai);
        let strategy = DecisionMapStrategy::with_decisions(0, 14, map);
        let mut runner =
            BacktestRunner::with_strategy(EngineConfig::default(), Box::new(strategy));
        let result = runner.run(&bars);
        assert_eq!(result.signals, 1);
        assert_eq!(result.closed, 1);
        // skip 动作不应产生信号。
        let skip = parse_ai_decision(r#"{"action":"skip","side":"long"}"#).unwrap();
        let mut map2 = HashMap::new();
        map2.insert(5, skip);
        let strategy2 = DecisionMapStrategy::with_decisions(0, 14, map2);
        let mut runner2 =
            BacktestRunner::with_strategy(EngineConfig::default(), Box::new(strategy2));
        let r2 = runner2.run(&bars);
        assert_eq!(r2.signals, 0);
    }
}
