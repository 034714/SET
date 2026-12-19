//! 逐根 K 线回测/模拟运行器。
//!
//! 当前内置一个**确定性的 EMA 金叉/死叉 + ATR 止损止盈**基线策略，用于在没有
//! LLM 时也能跑通"信号→挂单→撮合→TP1 半仓/TP2/止损/超时→交易日志"的完整闭环。
//! 后续会把 LLM 决策（`set-decision`）作为可替换的信号源接入同一运行器。
//!
//! 口径：信号在第 i 根收盘确认，订单在第 i+1 根开盘提交（避免未来函数）；
//! 成交与出场由 [`set_broker::PaperBroker`] 按保守 OHLC 规则处理。

use serde::Serialize;

use set_broker::{
    EquityPoint, ExecutionCosts, FundingConfig, MarginConfig, Performance, RulePolicy, Side,
    SlippageModel, TradeJournal, TradeRecord,
};
use set_core::model::Bar;
use set_decision::{CardDecision, CardResult, ExperienceCard};

mod live;
mod signal;
mod strategy;
pub use live::{LiveEngine, LiveSnapshot, LiveStep};
pub use signal::{Signal, SignalOutcome, SignalReject, SOURCE_AI, SOURCE_EMA, SOURCE_RULE};
pub use strategy::{DecisionMapStrategy, EmaStrategy, ScriptedStrategy, Strategy, StrategySignal};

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
    /// 成交价滑点模型（默认 Fixed(0)，不改变成交价）。
    pub slippage: SlippageModel,
    /// 单笔最多吃当根成交量的比例；`0.0` 表示不限制。
    pub participation_rate: f64,
    /// 单笔最大成交数量；`None` 表示不限制。
    pub max_fill_qty: Option<f64>,
    /// 资金费计提配置（默认 rate = 0，关闭）。
    pub funding: FundingConfig,
    /// 保证金 / 强平近似配置（默认 leverage = 0，关闭）。
    pub margin: MarginConfig,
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
            slippage: SlippageModel::default(),
            participation_rate: 0.0,
            max_fill_qty: None,
            funding: FundingConfig::default(),
            margin: MarginConfig::default(),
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
        format!(
            "bt_{}_{}",
            r.order_id,
            r.closed_time.unwrap_or(r.opened_time)
        ),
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

/// 逐根权益曲线的最大回撤（R，非负）。
fn max_drawdown_r(curve: &[EquityPoint]) -> f64 {
    let mut peak = f64::NEG_INFINITY;
    let mut dd: f64 = 0.0;
    for p in curve {
        peak = peak.max(p.equity_r);
        dd = dd.max(peak - p.equity_r);
    }
    dd
}

/// 由逐根权益的差分收益计算年化夏普（样本标准差）。
/// 周期无法解析或有效样本不足时返回 None。
fn sharpe_annualized_r(curve: &[EquityPoint], cycle: &str) -> Option<f64> {
    if curve.len() < 3 {
        return None;
    }
    let rets: Vec<f64> = curve
        .windows(2)
        .map(|w| w[1].equity_r - w[0].equity_r)
        .collect();
    let n = rets.len() as f64;
    let mean = rets.iter().sum::<f64>() / n;
    let var = rets.iter().map(|r| (r - mean).powi(2)).sum::<f64>() / (n - 1.0);
    let sd = var.sqrt();
    if sd <= 0.0 {
        return None;
    }
    let per_bar = mean / sd;
    let secs = interval_seconds(cycle)?;
    let bars_per_year = (365.0 * 24.0 * 3600.0) / secs as f64;
    Some(per_bar * bars_per_year.sqrt())
}

/// 解析 `1m/5m/15m/1h/4h/1d/1w` 等周期为秒数。
fn interval_seconds(cycle: &str) -> Option<i64> {
    let s = cycle.trim().to_ascii_lowercase();
    let unit = s.chars().last()?;
    let num: i64 = s[..s.len().checked_sub(1)?].parse().ok()?;
    let mult = match unit {
        'm' => 60,
        'h' => 3600,
        'd' => 86400,
        'w' => 604_800,
        _ => return None,
    };
    Some(num * mult)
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
    /// 绩效指标：平均盈亏、盈亏比、最大回撤、权益曲线（R 口径）。
    pub performance: Performance,
    pub records: Vec<TradeRecord>,
    /// 每笔平仓自动生成的经验卡。
    pub cards: Vec<ExperienceCard>,
    /// 回测结束仍未成交（含部分成交后剩余）的挂单笔数。
    pub unfilled_orders: usize,
    /// 回测结束仍持有的数量（末尾强平后通常为 0；用于显式暴露残留持仓）。
    pub open_qty_at_end: f64,
    /// 累计资金费成本（计价币，正数为支出；空头收取为负）。
    pub funding_cost: f64,
    /// 强平事件次数。
    pub liquidation_count: usize,
    /// 保证金参数校验警告（无效配置时给出中文说明；无问题为 None）。
    pub margin_warning: Option<String>,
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
        // 复用状态化增量引擎，保证实时模拟与批量回测逐根口径一致。
        let mut eng = LiveEngine::new(self.cfg.clone(), self.strategy.clone_box());
        eng.set_mtm_recording(true);
        eng.feed(bars);
        eng.finalize();

        let summary = eng.summary();
        let records = eng.records().to_vec();
        let mut performance = TradeJournal::from_records(records.clone()).performance();

        // 逐根盯市指标：权益曲线含持仓浮动盈亏与估算成本。
        let mtm = eng.mtm_curve();
        performance.mtm_equity_curve = mtm.to_vec();
        performance.max_drawdown_mtm_r = max_drawdown_r(mtm);
        performance.sharpe_annualized = sharpe_annualized_r(mtm, &self.cfg.cycle);
        BacktestResult {
            bars: n,
            signals: eng.signals_count(),
            closed: summary.closed,
            final_net_r: summary.total_net_r,
            win_rate: summary.win_rate,
            total_net_r: summary.total_net_r,
            performance,
            records,
            cards: eng.cards().to_vec(),
            unfilled_orders: eng.broker().pending_count(),
            open_qty_at_end: eng.broker().open_qty(),
            funding_cost: eng.broker().funding_cost(),
            liquidation_count: eng.broker().liquidation_count(),
            margin_warning: self.cfg.margin.validate(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use set_core::model::Bar;
    use std::collections::HashMap;

    fn synthetic_bars() -> Vec<Bar> {
        // 先跌后涨再跌，制造若干交叉；价格在 100 附近。
        let mut bars = Vec::new();
        let mut price: f64 = 100.0;
        let seq = [
            -1.0, -0.8, -0.6, -0.4, -0.2, 0.1, 0.3, 0.5, 0.7, 0.9, 1.1, 1.0, 0.8, 0.5, 0.2, -0.1,
            -0.3, -0.5, -0.7, -0.9, -1.0, -0.8, -0.5, -0.2, 0.1, 0.4, 0.7, 1.0, 1.2, 1.1,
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
        // 默认参数下无残留挂单与持仓。
        assert_eq!(result.unfilled_orders, 0);
        assert_eq!(result.open_qty_at_end, 0.0);
        // 默认关闭资金费与保证金模型。
        assert_eq!(result.funding_cost, 0.0);
        assert_eq!(result.liquidation_count, 0);
        assert!(result.margin_warning.is_none());
        if let Some(c) = result.cards.first() {
            assert!(c.decision.is_some());
            assert!(c.result.is_some());
        }
    }

    #[test]
    fn permissive_policy_still_runs() {
        let cfg = EngineConfig {
            policy: RulePolicy::permissive(),
            ..Default::default()
        };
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
        let mut runner = BacktestRunner::with_strategy(EngineConfig::default(), Box::new(strategy));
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
        let mut runner = BacktestRunner::with_strategy(EngineConfig::default(), Box::new(strategy));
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

    #[test]
    fn engine_passes_slippage_and_participation_to_broker() {
        let cfg = EngineConfig {
            slippage: SlippageModel::Fixed { bps: 20.0 },
            participation_rate: 0.3,
            max_fill_qty: Some(5.0),
            ..Default::default()
        };
        let live = LiveEngine::new(cfg, Box::new(EmaStrategy::new(9, 21, 14)));
        assert_eq!(live.broker().participation_rate, 0.3);
        assert_eq!(live.broker().max_fill_qty, Some(5.0));
        assert_eq!(live.broker().slippage, SlippageModel::Fixed { bps: 20.0 });
    }
}
