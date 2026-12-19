//! 状态化、可逐根喂入的实时模拟引擎。
//!
//! 与一次性批量跑完整段 K 线的 [`crate::BacktestRunner`] 不同，[`LiveEngine`]
//! 保留券商、持仓、挂单、成交、交易日志与经验卡状态，调用方每收到一根**已收盘**
//! K 线就喂入：
//! 1. 上一根收盘产生的信号在本根开盘提交（避免未来函数）；
//! 2. 推进本根撮合（挂单成交、止盈/止损/超时）；
//! 3. 本根收盘后可调用 [`LiveEngine::generate_signal`] 产生下一根待成交信号。
//!
//! 批量回测只是“连续喂入 + 末尾强平”的特例，因此两者共用同一套逐根逻辑，
//! 保证实时与回测口径一致。

use std::collections::{HashMap, HashSet};

use set_broker::{
    enforce_levels, ExitReason, ExitRecord, Order, OrderKind, PaperBroker, RiskDecision, RiskError,
    RiskReason, Side, TradeJournal,
};
use set_core::model::Bar;
use set_decision::ExperienceCard;

use crate::signal::{Signal, SignalOutcome, SignalReject, SOURCE_EMA};
use crate::strategy::{Strategy, StrategySignal};
use crate::EngineConfig;

/// 信号风控闸门：输入待成交信号，输出统一风控决策（复用 broker 的 `RiskGate` 口径）。
pub type SignalRiskGate = Box<dyn FnMut(&Signal) -> RiskDecision + Send>;

/// 一次逐根推进的结果（便于调用方打印/落库）。
#[derive(Debug, Clone, Default)]
pub struct LiveStep {
    /// 本根发生的平仓事件（止损/止盈/超时）。
    pub exits: Vec<ExitRecord>,
    /// 本根收盘新产生、等待下一根开盘成交的信号。
    pub signal: Option<Signal>,
    /// 本根处理后是否仍有持仓。
    pub position_open: bool,
}

/// 实时会话的可持久化快照（不含策略对象；策略由 K 线重新预热重建）。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct LiveSnapshot {
    /// 信号源模式：`ema` / `ai`。
    pub mode: String,
    pub symbol: String,
    pub qty: f64,
    pub fast: usize,
    pub slow: usize,
    pub cycle: String,
    pub strategy_name: String,
    pub bars: Vec<Bar>,
    pub broker: PaperBroker,
    pub journal_records: Vec<set_broker::TradeRecord>,
    pub cards: Vec<ExperienceCard>,
    pub orders: HashMap<u64, Order>,
    pub opened: HashSet<u64>,
    pub seen_fills: usize,
    pub open_id: Option<u64>,
    pub entry_bar: Option<usize>,
    pub pending: Option<Signal>,
    pub signals: usize,
    pub last_reason: Option<String>,
}

/// 实时/增量模拟引擎。
pub struct LiveEngine {
    cfg: EngineConfig,
    strategy: Box<dyn Strategy + Send>,
    bars: Vec<Bar>,
    broker: PaperBroker,
    journal: TradeJournal,
    cards: Vec<ExperienceCard>,
    orders: HashMap<u64, Order>,
    opened: HashSet<u64>,
    seen_fills: usize,
    open_id: Option<u64>,
    entry_bar: Option<usize>,
    pending: Option<Signal>,
    signals: usize,
    last_reason: Option<String>,
    /// 已处理信号的身份键（重复信号拒绝依据；不持久化，恢复后按待成交信号去重）。
    processed_keys: HashSet<String>,
    /// 可选开仓风控闸门：在订单提交前调用，返回 Err 则放弃本笔开仓。
    /// 由 Web 层注入共享 RiskManager；回测/未注入时为 None（不拦截）。
    risk_gate: Option<Box<dyn FnMut(f64) -> Result<(), RiskError> + Send>>,
    /// 统一信号风控闸门：返回结构化 `RiskDecision`（复用 broker `RiskGate` / `RiskReason`）。
    signal_risk_gate: Option<SignalRiskGate>,
    /// 被风控 / 校验拒绝的信号次数。
    risk_rejections: u64,
    /// 最近一次拦截原因（可读消息）。
    last_risk_block: Option<String>,
    /// 最近一次信号拒绝的结构化原因。
    last_reject: Option<SignalReject>,
    /// 已平仓交易累计净 R（逐根盯市用，避免每根重算日志）。
    closed_running: f64,
    /// 是否记录逐根盯市权益（回测开启；实时会话默认关闭以省内存）。
    record_mtm: bool,
    /// 逐根盯市权益曲线（每根收盘一个点）。
    mtm_curve: Vec<set_broker::EquityPoint>,
}

impl LiveEngine {
    pub fn new(cfg: EngineConfig, strategy: Box<dyn Strategy + Send>) -> Self {
        let mut broker = PaperBroker::new(cfg.costs);
        broker.slippage = cfg.slippage;
        broker.participation_rate = cfg.participation_rate;
        broker.max_fill_qty = cfg.max_fill_qty;
        broker.funding = cfg.funding;
        broker.margin = cfg.margin;
        Self {
            cfg,
            strategy,
            bars: Vec::new(),
            broker,
            journal: TradeJournal::new(),
            cards: Vec::new(),
            orders: HashMap::new(),
            opened: HashSet::new(),
            seen_fills: 0,
            open_id: None,
            entry_bar: None,
            pending: None,
            signals: 0,
            last_reason: None,
            processed_keys: HashSet::new(),
            risk_gate: None,
            signal_risk_gate: None,
            risk_rejections: 0,
            last_risk_block: None,
            last_reject: None,
            closed_running: 0.0,
            record_mtm: false,
            mtm_curve: Vec::new(),
        }
    }

    /// 开启/关闭逐根盯市权益记录（回测时开启）。
    pub fn set_mtm_recording(&mut self, on: bool) {
        self.record_mtm = on;
    }

    /// 逐根盯市权益曲线。
    pub fn mtm_curve(&self) -> &[set_broker::EquityPoint] {
        &self.mtm_curve
    }

    /// 注入开仓风控闸门（历史兼容口径：入参为订单名义价值，返回 `Err` 放弃本笔开仓）。
    pub fn set_risk_gate(&mut self, gate: Box<dyn FnMut(f64) -> Result<(), RiskError> + Send>) {
        self.risk_gate = Some(gate);
    }

    /// 注入统一信号风控闸门：返回结构化 `RiskDecision`；风控限额 / 熔断逻辑复用 broker。
    pub fn set_signal_risk_gate(&mut self, gate: SignalRiskGate) {
        self.signal_risk_gate = Some(gate);
    }

    /// 累计被风控 / 校验拒绝的信号次数。
    pub fn risk_rejections(&self) -> u64 {
        self.risk_rejections
    }

    /// 最近一次风控拦截原因（可读消息）。
    pub fn last_risk_block(&self) -> Option<&str> {
        self.last_risk_block.as_deref()
    }

    /// 最近一次信号拒绝的结构化原因。
    pub fn last_signal_reject(&self) -> Option<&SignalReject> {
        self.last_reject.as_ref()
    }

    /// 导出可落盘的完整状态快照。
    pub fn snapshot(&self, mode: &str) -> LiveSnapshot {
        LiveSnapshot {
            mode: mode.to_string(),
            symbol: self.cfg.symbol.clone(),
            qty: self.cfg.qty,
            fast: self.cfg.fast,
            slow: self.cfg.slow,
            cycle: self.cfg.cycle.clone(),
            strategy_name: self.cfg.strategy_name.clone(),
            bars: self.bars.clone(),
            broker: self.broker.clone(),
            journal_records: self.journal.records().to_vec(),
            cards: self.cards.clone(),
            orders: self.orders.clone(),
            opened: self.opened.clone(),
            seen_fills: self.seen_fills,
            open_id: self.open_id,
            entry_bar: self.entry_bar,
            pending: self.pending.clone(),
            signals: self.signals,
            last_reason: self.last_reason.clone(),
        }
    }

    /// 从快照恢复引擎；策略用给定实例重建并对历史 K 线重新预热。
    pub fn restore(snap: LiveSnapshot, strategy: Box<dyn Strategy + Send>) -> Self {
        let cfg = EngineConfig {
            symbol: snap.symbol,
            qty: snap.qty,
            fast: snap.fast,
            slow: snap.slow,
            cycle: snap.cycle,
            strategy_name: snap.strategy_name,
            ..EngineConfig::default()
        };
        let closed_running: f64 = snap
            .journal_records
            .iter()
            .filter(|r| r.is_closed())
            .map(|r| r.net_r.unwrap_or(0.0))
            .sum();
        let mut engine = Self {
            cfg,
            strategy,
            bars: snap.bars,
            broker: snap.broker,
            journal: TradeJournal::from_records(snap.journal_records),
            cards: snap.cards,
            orders: snap.orders,
            opened: snap.opened,
            seen_fills: snap.seen_fills,
            open_id: snap.open_id,
            entry_bar: snap.entry_bar,
            pending: snap.pending,
            signals: snap.signals,
            last_reason: snap.last_reason,
            // 已处理信号键是运行期状态，不进快照；待成交信号在恢复后仍占用空闲槽位。
            processed_keys: HashSet::new(),
            // 风控闸门是运行期注入的，不进快照；恢复后由 Web 层重新挂载。
            risk_gate: None,
            signal_risk_gate: None,
            risk_rejections: 0,
            last_risk_block: None,
            last_reject: None,
            // 已实现 R 从快照日志还原；盯市曲线不持久化（实时会话默认不记录）。
            closed_running,
            record_mtm: false,
            mtm_curve: Vec::new(),
        };
        engine.strategy.prepare(&engine.bars);
        engine
    }

    /// 当前是否完全空仓且无挂单/待成交信号（可用于清理快照）。
    pub fn is_idle(&self) -> bool {
        self.broker.position.is_none() && self.broker.pending.is_empty() && self.pending.is_none()
    }

    /// 已喂入的 K 线数。
    pub fn bar_count(&self) -> usize {
        self.bars.len()
    }

    /// 最近一根 K 线的时间（秒），无数据时为 None。
    pub fn last_bar_time(&self) -> Option<i64> {
        self.bars.last().map(|b| b.time)
    }

    /// 最近一根 K 线收盘价。
    pub fn last_close(&self) -> Option<f64> {
        self.bars.last().map(|b| b.close)
    }

    /// 仅灌入历史 K 线用于指标预热，不产生成交/信号（实盘启动时避免把历史当新交易）。
    pub fn warmup_history(&mut self, bars: &[Bar]) {
        self.bars.extend(bars.iter().cloned());
        self.strategy.prepare(&self.bars);
    }

    /// 当前已喂入的全部 K 线（供 AI 取最近窗口）。
    pub fn bars(&self) -> &[Bar] {
        &self.bars
    }

    /// 最近一次产生信号的来源说明。
    pub fn last_signal_reason(&self) -> Option<&str> {
        self.last_reason.as_deref()
    }

    /// 是否可以接受新信号：已过预热期、无持仓、无待成交挂单。
    pub fn can_accept_signal(&self) -> bool {
        let Some(i) = self.bars.len().checked_sub(1) else {
            return false;
        };
        i >= self.strategy.warmup()
            && self.broker.position.is_none()
            && self.broker.pending.is_empty()
            && self.pending.is_none()
    }

    /// 注入外部信号（历史兼容入口：接收策略层 [`StrategySignal`]，返回是否被接受）。
    ///
    /// 新代码优先使用 [`LiveEngine::inject_unified`]，可获得结构化拒绝原因。
    pub fn inject_signal(&mut self, legacy: StrategySignal) -> bool {
        let now = self.last_bar_time().unwrap_or(0);
        let sig = legacy.to_signal("local", &self.cfg.symbol, now);
        self.inject_unified(sig, now).accepted
    }

    /// 注入统一信号；返回结构化结果（接受 / 拒绝原因）。
    ///
    /// 校验顺序：重复信号去重 → 空闲槽位 → 信号自身合法性（有效期 / 数量 / 价位）。
    /// 限额、熔断、敞口等业务风控在订单提交前由注入的风控闸门完成。
    pub fn inject_unified(&mut self, sig: Signal, now: i64) -> SignalOutcome {
        let key = sig.identity_key();
        let pending_key = self.pending.as_ref().map(|p| p.identity_key());
        if self.processed_keys.contains(&key) || pending_key == Some(key.clone()) {
            let outcome = SignalOutcome::rejected(SignalReject::Duplicate);
            self.record_reject(&outcome);
            return outcome;
        }
        if !self.can_accept_signal() {
            let outcome = SignalOutcome::rejected(SignalReject::NotIdle);
            self.record_reject(&outcome);
            return outcome;
        }
        if let Err(reject) = sig.validate(now) {
            let outcome = SignalOutcome::rejected(reject);
            self.record_reject(&outcome);
            return outcome;
        }
        self.signals += 1;
        self.last_reason = Some(sig.reason.clone());
        self.processed_keys.insert(key);
        self.pending = Some(sig);
        SignalOutcome::accepted()
    }

    /// 记录一次信号拒绝（计数 + 结构化原因 + 可读消息；Debug 变体一并保留便于日志检索）。
    fn record_reject(&mut self, outcome: &SignalOutcome) {
        self.risk_rejections += 1;
        if let Some(reject) = &outcome.reject {
            self.last_reject = Some(reject.clone());
            self.last_risk_block = Some(format!("{} [{:?}]", outcome.message, reject));
        }
    }

    pub fn has_position(&self) -> bool {
        self.broker.has_position()
    }

    pub fn signals_count(&self) -> usize {
        self.signals
    }

    pub fn records(&self) -> &[set_broker::TradeRecord] {
        self.journal.records()
    }

    /// 交易汇总（平仓数、胜率、累计净 R）。
    pub fn summary(&self) -> set_broker::JournalSummary {
        self.journal.summary()
    }

    pub fn cards(&self) -> &[ExperienceCard] {
        &self.cards
    }

    /// 模拟券商内部状态（回测残留挂单/持仓统计、测试断言用）。
    pub fn broker(&self) -> &PaperBroker {
        &self.broker
    }

    /// 当前待成交的统一信号（测试 / 状态快照用）。
    pub fn pending_signal(&self) -> Option<&Signal> {
        self.pending.as_ref()
    }

    /// 引擎默认下单数量（信号未携带数量建议时的回退口径）。
    pub fn configured_qty(&self) -> f64 {
        self.cfg.qty
    }

    /// 累计已平仓笔数。
    pub fn closed_count(&self) -> usize {
        self.journal.summary().closed
    }

    /// 喂入一根 K 线并推进撮合；返回本根的平仓事件。
    ///
    /// 调用方应只喂入**已收盘**的 K 线（未收盘的当前根会导致用未来数据成交）。
    pub fn process_bar(&mut self, bar: Bar) -> Vec<ExitRecord> {
        self.bars.push(bar);
        let i = self.bars.len() - 1;
        let mut exited = Vec::new();

        // 1) 上一根收盘产生的信号，在本根开盘提交。
        if let Some(sig) = self.pending.take() {
            if self.broker.position.is_none() && self.broker.pending.is_empty() {
                let entry = sig.entry.unwrap_or(self.bars[i].open);
                let qty = sig.quantity.unwrap_or(self.cfg.qty);
                let full_levels = sig.entry.is_some()
                    && sig.stop_loss.is_some()
                    && sig.take_profit_1.is_some()
                    && sig.take_profit_2.is_some();
                let derived: Option<(f64, f64, f64, f64)> = if full_levels {
                    Some((
                        sig.stop_loss.unwrap(),
                        sig.take_profit_1.unwrap(),
                        sig.take_profit_2.unwrap(),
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
                    None
                };

                if let Some((raw_sl, raw_tp1, raw_tp2, atr_value)) = derived {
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

                    // 风控前置：统一闸门返回结构化 RiskDecision；历史兼容闸门映射为 RiskReason。
                    // 拦截则丢弃本笔待成交信号，不提交订单；信号已在上方 take 消费，不会反复重试。
                    let order_notional = qty * entry;
                    let decision = match &mut self.signal_risk_gate {
                        Some(gate) => gate(&sig),
                        None => match &mut self.risk_gate {
                            Some(old) => match old(order_notional) {
                                Ok(()) => RiskDecision::allow(),
                                Err(e) => RiskDecision::reject(Self::old_error_to_reason(&e)),
                            },
                            None => RiskDecision::allow(),
                        },
                    };
                    if !decision.approved {
                        let reason = decision.reason.unwrap_or(RiskReason::SnapshotUnavailable);
                        let outcome = SignalOutcome::rejected(SignalReject::Risk(reason));
                        self.record_reject(&outcome);
                    } else {
                        let order = Order::new(
                            0,
                            self.cfg.symbol.clone(),
                            sig.side,
                            OrderKind::Limit,
                            qty,
                            Some(entry),
                            Some(sl),
                            Some(tp1),
                            Some(tp2),
                            self.bars[i].time,
                        );
                        let id = self.broker.submit(order.clone());
                        self.orders.insert(id, order);
                    }
                }
            }
        }

        // 2) 推进本根撮合。
        self.broker.on_bar(&self.bars[i]);

        // 3) 处理新增成交，建立交易记录。
        for fill in &self.broker.fills[self.seen_fills..] {
            if !self.opened.contains(&fill.order_id) {
                self.opened.insert(fill.order_id);
                if let Some(order) = self.orders.get(&fill.order_id) {
                    let rec = set_broker::TradeRecord::open(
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
                    self.journal.open(rec);
                    self.open_id = Some(fill.order_id);
                    self.entry_bar = Some(i);
                }
            }
        }
        self.seen_fills = self.broker.fills.len();

        // 4) 处理止盈/止损平仓事件。
        while let Some(ex) = self.broker.exits.pop() {
            if let Some(id) = self.open_id {
                if id == ex.order_id {
                    exited.push(ex.clone());
                    self.closed_running += ex.net_r;
                    super::close_and_card(
                        &mut self.journal,
                        &mut self.cards,
                        id,
                        ex.price,
                        ex.time,
                        ex.reason.as_str(),
                        ex.net_r,
                        &self.cfg.cycle,
                        &self.cfg.strategy_name,
                    );
                    self.open_id = None;
                    self.entry_bar = None;
                }
            }
        }

        // 5) 超时强平（按当根收盘）。
        if self.broker.has_position() {
            if let Some(eb) = self.entry_bar {
                if i - eb >= self.cfg.max_hold_bars {
                    self.broker
                        .force_close(self.bars[i].close, self.bars[i].time);
                    while let Some(ex) = self.broker.exits.pop() {
                        if let Some(id) = self.open_id {
                            if id == ex.order_id {
                                exited.push(ex.clone());
                                self.closed_running += ex.net_r;
                                super::close_and_card(
                                    &mut self.journal,
                                    &mut self.cards,
                                    id,
                                    ex.price,
                                    ex.time,
                                    ExitReason::Timeout.as_str(),
                                    ex.net_r,
                                    &self.cfg.cycle,
                                    &self.cfg.strategy_name,
                                );
                                self.open_id = None;
                                self.entry_bar = None;
                            }
                        }
                    }
                }
            }
        }

        self.record_mtm(self.bars[i].time, self.bars[i].close);
        exited
    }

    /// 记录一根 K 线收盘时的盯市权益：已实现累计 R + 持仓浮动 R（含估算成本）。
    fn record_mtm(&mut self, time: i64, close: f64) {
        if !self.record_mtm {
            return;
        }
        let equity = if self.broker.has_position() {
            self.closed_running + self.broker.net_r(Some(close)).unwrap_or(0.0)
        } else {
            self.closed_running
        };
        let point = set_broker::EquityPoint {
            time,
            order_id: self.open_id.unwrap_or(0),
            equity_r: equity,
        };
        // 同一根 K 线（如末尾强平）覆盖先前的浮动估值点，避免重复。
        if let Some(last) = self.mtm_curve.last_mut() {
            if last.time == time {
                *last = point;
                return;
            }
        }
        self.mtm_curve.push(point);
    }

    /// 本根收盘后评估信号；若空仓且在预热期之后，返回并暂存待下一根成交的信号。
    pub fn generate_signal(&mut self) -> Option<StrategySignal> {
        let i = self.bars.len().checked_sub(1)?;
        if !self.can_accept_signal() {
            return None;
        }
        // 指标随新增 K 线重算（EMA/ATR 为确定性窗口计算，成本可忽略）。
        self.strategy.prepare(&self.bars);
        let legacy = self.strategy.evaluate(&self.bars, i)?;
        let now = self.bars[i].time;
        let mut sig = legacy.to_signal("local", &self.cfg.symbol, now);
        if sig.source.is_empty() {
            sig.source = SOURCE_EMA.to_string();
        }
        self.signals += 1;
        self.last_reason = Some(sig.reason.clone());
        self.processed_keys.insert(sig.identity_key());
        self.pending = Some(sig.clone());
        Some(StrategySignal::from_signal(sig))
    }

    /// 会话结束（或回测末尾）按最后收盘价强平剩余持仓。
    pub fn finalize(&mut self) -> Vec<ExitRecord> {
        let mut exited = Vec::new();
        if self.broker.has_position() {
            if let Some(last) = self.bars.last() {
                self.broker.force_close(last.close, last.time);
                while let Some(ex) = self.broker.exits.pop() {
                    if let Some(id) = self.open_id {
                        if id == ex.order_id {
                            exited.push(ex.clone());
                            self.closed_running += ex.net_r;
                            super::close_and_card(
                                &mut self.journal,
                                &mut self.cards,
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
            // 末尾强平后补一个已实现口径的盯市点，使曲线终点等于最终净 R。
            if let Some(last) = self.bars.last() {
                self.record_mtm(last.time, last.close);
            }
        }
        exited
    }

    /// 历史兼容风控错误映射为统一 `RiskReason`（新代码应直接返回 `RiskDecision`）。
    fn old_error_to_reason(e: &RiskError) -> RiskReason {
        match e {
            RiskError::KillSwitchActive => RiskReason::KillSwitchActive,
            RiskError::OrderNotionalTooLarge => RiskReason::OrderNotionalTooLarge,
            RiskError::PositionNotionalTooLarge => RiskReason::PositionNotionalTooLarge,
            RiskError::DailyLossExceeded => RiskReason::DailyLossExceeded,
        }
    }

    /// 一次性喂入多根 K 线（回测/批量回放用），信号在每根收盘产生、下根成交。
    pub fn feed(&mut self, bars: &[Bar]) {
        let n = bars.len();
        for (idx, bar) in bars.iter().enumerate() {
            self.process_bar(*bar);
            if idx + 1 < n {
                self.generate_signal();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::signal::{Signal, SignalReject, SOURCE_AI};
    use crate::{BacktestRunner, EmaStrategy};
    use set_broker::{RiskDecision, RiskReason};

    fn synth() -> Vec<Bar> {
        let mut bars = Vec::new();
        let mut price = 100.0;
        let seq = [
            -1.0, -0.8, -0.6, -0.4, -0.2, 0.1, 0.3, 0.5, 0.7, 0.9, 1.1, 1.0, 0.8, 0.5, 0.2, -0.1,
            -0.3, -0.5, -0.7, -0.9, -1.0, -0.8, -0.5, -0.2, 0.1, 0.4, 0.7, 1.0, 1.2, 1.1,
        ];
        for (i, d) in seq.iter().enumerate() {
            let open: f64 = price;
            let close: f64 = price + d;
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
    fn incremental_feed_matches_batch() {
        let bars = synth();

        let mut batch = BacktestRunner::new(EngineConfig::default());
        let br = batch.run(&bars);

        let mut live = LiveEngine::new(
            EngineConfig::default(),
            Box::new(EmaStrategy::new(9, 21, 14)),
        );
        for (i, b) in bars.iter().enumerate() {
            live.process_bar(*b);
            if i + 1 < bars.len() {
                live.generate_signal();
            }
        }
        live.finalize();

        assert_eq!(live.bar_count(), bars.len());
        assert_eq!(live.signals_count(), br.signals);
        assert_eq!(live.closed_count(), br.closed);
        assert!((live.summary().total_net_r - br.total_net_r).abs() < 1e-9);
        assert_eq!(live.cards().len(), br.cards.len());
        for (a, b) in live.records().iter().zip(br.records.iter()) {
            assert_eq!(a.order_id, b.order_id);
            assert!((a.net_r.unwrap_or(0.0) - b.net_r.unwrap_or(0.0)).abs() < 1e-9);
        }
    }

    #[test]
    fn mtm_curve_tracks_equity_and_final_matches() {
        let bars = synth();
        let mut live = LiveEngine::new(
            EngineConfig::default(),
            Box::new(EmaStrategy::new(9, 21, 14)),
        );
        live.set_mtm_recording(true);
        live.feed(&bars);
        live.finalize();

        let curve = live.mtm_curve();
        assert_eq!(curve.len(), bars.len());
        // 末尾强平后盯市权益等于已实现累计净 R。
        let final_eq = curve.last().unwrap().equity_r;
        assert!((final_eq - live.summary().total_net_r).abs() < 1e-9);

        let mut peak = f64::NEG_INFINITY;
        let mut dd: f64 = 0.0;
        for p in curve {
            peak = peak.max(p.equity_r);
            dd = dd.max(peak - p.equity_r);
        }
        assert!(dd >= 0.0);
    }

    #[test]
    fn higher_costs_do_not_increase_net_r() {
        let bars = synth();
        let zero = BacktestRunner::new(EngineConfig::default()).run(&bars);

        let cfg = EngineConfig {
            costs: set_broker::ExecutionCosts::new(0.0, 10.0, 10.0),
            ..Default::default()
        };
        let costly = BacktestRunner::new(cfg).run(&bars);

        assert!(costly.total_net_r <= zero.total_net_r + 1e-9);
    }

    #[test]
    fn process_bar_returns_exits_and_keeps_state() {
        let bars = synth();
        let mut live = LiveEngine::new(
            EngineConfig::default(),
            Box::new(EmaStrategy::new(9, 21, 14)),
        );
        let mut total_exits = 0;
        for (i, b) in bars.iter().enumerate() {
            let exits = live.process_bar(*b);
            total_exits += exits.len();
            if i + 1 < bars.len() {
                live.generate_signal();
            }
        }
        let final_exits = live.finalize();
        total_exits += final_exits.len();
        // 每笔平仓都有对应事件。
        assert_eq!(total_exits, live.closed_count());
    }

    #[test]
    fn inject_signal_respects_warmup_and_flat() {
        let bars = synth();
        let mut live = LiveEngine::new(
            EngineConfig::default(),
            Box::new(EmaStrategy::new(9, 21, 14)),
        );
        // 预热前不能接受信号。
        let sig = StrategySignal::market(Side::Long, 1.0, "AI做多");
        assert!(!live.can_accept_signal());
        assert!(!live.inject_signal(sig.clone()));

        live.warmup_history(&bars);
        assert!(live.can_accept_signal());
        assert!(live.inject_signal(sig));
        assert_eq!(live.signals_count(), 1);
        assert_eq!(live.last_signal_reason(), Some("AI做多"));
        // 已有待成交挂单时不能重复注入。
        let sig2 = StrategySignal::market(Side::Short, 1.0, "AI做空");
        assert!(!live.inject_signal(sig2));
        assert_eq!(live.signals_count(), 1);
    }

    #[test]
    fn risk_gate_blocks_new_open() {
        let bars = synth();
        let mut live = LiveEngine::new(
            EngineConfig::default(),
            Box::new(EmaStrategy::new(9, 21, 14)),
        );
        live.warmup_history(&bars);
        assert!(live.inject_signal(StrategySignal::market(Side::Long, 1.0, "AI做多")));

        // 熔断闸门：提交前拦截。
        live.set_risk_gate(Box::new(|_notional| Err(RiskError::KillSwitchActive)));
        let next = Bar::new(
            bars.last().unwrap().time + 900,
            bars.last().unwrap().close,
            bars.last().unwrap().close * 1.01,
            bars.last().unwrap().close * 0.99,
            bars.last().unwrap().close,
            10.0,
        );
        live.process_bar(next);

        assert_eq!(live.risk_rejections(), 1);
        assert!(live
            .last_risk_block()
            .unwrap_or("")
            .contains("KillSwitchActive"));
        // 信号被消费且没有挂单/持仓，引擎回到空闲。
        assert!(live.is_idle());
    }

    #[test]
    fn risk_gate_allows_when_ok() {
        let bars = synth();
        let mut live = LiveEngine::new(
            EngineConfig::default(),
            Box::new(EmaStrategy::new(9, 21, 14)),
        );
        live.warmup_history(&bars);
        assert!(live.inject_signal(StrategySignal::market(Side::Long, 1.0, "AI做多")));
        live.set_risk_gate(Box::new(|_notional| Ok(())));

        let next = Bar::new(
            bars.last().unwrap().time + 900,
            bars.last().unwrap().close,
            bars.last().unwrap().close * 1.01,
            bars.last().unwrap().close * 0.99,
            bars.last().unwrap().close,
            10.0,
        );
        live.process_bar(next);

        assert_eq!(live.risk_rejections(), 0);
        assert!(live.last_risk_block().is_none());
        // 订单已提交（挂单或成交），不再空闲。
        assert!(!live.is_idle());
    }

    #[test]
    fn snapshot_restore_preserves_state_and_continues() {
        let bars = synth();
        let mut live = LiveEngine::new(
            EngineConfig::default(),
            Box::new(EmaStrategy::new(9, 21, 14)),
        );
        live.warmup_history(&bars);
        let sig = StrategySignal::market(Side::Long, 1.0, "AI做多");
        assert!(live.inject_signal(sig));

        let snap = live.snapshot("ai");
        let mut restored = LiveEngine::restore(snap, Box::new(EmaStrategy::new(9, 21, 14)));

        assert_eq!(restored.bar_count(), live.bar_count());
        assert_eq!(restored.signals_count(), live.signals_count());
        assert_eq!(restored.last_bar_time(), live.last_bar_time());
        assert_eq!(restored.records().len(), live.records().len());
        // 待成交信号被保留：恢复后仍不能重复开仓。
        assert!(!restored.can_accept_signal());

        // 喂入同一根新 K 线，两边成交/平仓结果一致。
        let next = Bar::new(
            bars.last().unwrap().time + 900,
            bars.last().unwrap().close,
            bars.last().unwrap().close * 1.01,
            bars.last().unwrap().close * 0.99,
            bars.last().unwrap().close,
            10.0,
        );
        let a_exits = live.process_bar(next);
        let b_exits = restored.process_bar(next);
        assert_eq!(a_exits.len(), b_exits.len());
        assert_eq!(restored.records().len(), live.records().len());
        assert_eq!(restored.closed_count(), live.closed_count());
    }

    fn ai_signal(now: i64, expires_at: Option<i64>) -> Signal {
        Signal::new(
            "local",
            "BTCUSDT",
            Side::Long,
            Some(100.0),
            Some(98.0),
            Some(102.0),
            Some(104.0),
            Some(0.1),
            Some(0.8),
            now,
            expires_at,
            SOURCE_AI,
            Some("test-model".to_string()),
            "AI做多测试",
            1.0,
        )
    }

    #[test]
    fn accepted_signal_produces_fill_and_close_with_net_r() {
        let bars = synth();
        let mut live = LiveEngine::new(
            EngineConfig::default(),
            Box::new(EmaStrategy::new(9, 21, 14)),
        );
        live.warmup_history(&bars);

        let now = bars.last().unwrap().time;
        let outcome = live.inject_unified(ai_signal(now, None), now);
        assert!(outcome.accepted);
        assert!(live.pending_signal().is_some());

        // 逐根喂入定向 K 线：信号 → 风控放行 → 挂单 → 撮合 → 持仓 → 止盈推进。
        let fill_bar = Bar::new(now + 900, 100.0, 100.5, 99.8, 100.2, 100.0);
        live.process_bar(fill_bar);
        assert!(!live.broker().fills.is_empty(), "信号成交后应有 Fill");
        assert!(!live.records().is_empty(), "成交后应有开仓 TradeRecord");

        let tp_bar = Bar::new(now + 1800, 100.2, 102.3, 100.1, 102.0, 100.0);
        live.process_bar(tp_bar);

        // 强平收尾：平仓事件记录盈亏 / R。
        let exits = live.finalize();
        assert!(!exits.is_empty());
        assert!(live.closed_count() >= 1);
        let closed: Vec<&set_broker::TradeRecord> =
            live.records().iter().filter(|r| r.is_closed()).collect();
        assert!(!closed.is_empty());
        assert!(closed.iter().all(|r| r.net_r.is_some()));
        assert!(live.summary().total_net_r.is_finite());
    }

    #[test]
    fn risk_rejection_creates_no_order_and_reason_is_readable() {
        let bars = synth();
        let mut live = LiveEngine::new(
            EngineConfig::default(),
            Box::new(EmaStrategy::new(9, 21, 14)),
        );
        live.warmup_history(&bars);

        let now = bars.last().unwrap().time;
        assert!(live.inject_unified(ai_signal(now, None), now).accepted);

        // 统一风控闸门：熔断拒绝，结构化原因可读取。
        live.set_signal_risk_gate(Box::new(|_sig: &Signal| {
            RiskDecision::reject(RiskReason::KillSwitchActive)
        }));

        let next = Bar::new(
            now + 900,
            bars.last().unwrap().close,
            bars.last().unwrap().close * 1.01,
            bars.last().unwrap().close * 0.99,
            bars.last().unwrap().close,
            10.0,
        );
        live.process_bar(next);

        // 拒绝时不产生挂单、成交或持仓。
        assert_eq!(live.broker().pending_count(), 0);
        assert!(live.broker().fills.is_empty());
        assert!(live.broker().position.is_none());
        assert_eq!(live.risk_rejections(), 1);

        let reject = live.last_signal_reject().expect("拒绝原因应被记录");
        assert_eq!(reject.kind(), "kill_switch");
        assert!(!reject.message().is_empty());
        assert!(live
            .last_risk_block()
            .unwrap_or("")
            .contains("KillSwitchActive"));
        assert!(live.is_idle());
    }

    #[test]
    fn expired_signal_is_rejected_without_order() {
        let bars = synth();
        let mut live = LiveEngine::new(
            EngineConfig::default(),
            Box::new(EmaStrategy::new(9, 21, 14)),
        );
        live.warmup_history(&bars);

        let now = bars.last().unwrap().time;
        let expired = ai_signal(now, Some(now - 1));
        let outcome = live.inject_unified(expired, now);

        assert!(!outcome.accepted);
        assert_eq!(
            outcome.reject,
            Some(SignalReject::Risk(RiskReason::SignalExpired))
        );
        assert!(live.pending_signal().is_none());
        assert_eq!(live.signals_count(), 0);
    }

    #[test]
    fn invalid_quantity_signal_is_rejected_without_order() {
        let bars = synth();
        let mut live = LiveEngine::new(
            EngineConfig::default(),
            Box::new(EmaStrategy::new(9, 21, 14)),
        );
        live.warmup_history(&bars);

        let now = bars.last().unwrap().time;
        let mut sig = ai_signal(now, None);
        sig.quantity = Some(f64::NAN);
        let outcome = live.inject_unified(sig, now);

        assert!(!outcome.accepted);
        assert!(matches!(
            outcome.reject,
            Some(SignalReject::InvalidInput(
                set_broker::OrderInputError::NonFiniteQty
            ))
        ));
        assert!(live.pending_signal().is_none());
        assert!(live.broker().fills.is_empty());
        assert!(live.broker().position.is_none());
        assert_eq!(live.signals_count(), 0);
    }

    #[test]
    fn invalid_price_signal_is_rejected_without_order() {
        let bars = synth();
        let mut live = LiveEngine::new(
            EngineConfig::default(),
            Box::new(EmaStrategy::new(9, 21, 14)),
        );
        live.warmup_history(&bars);

        let now = bars.last().unwrap().time;
        let mut sig = ai_signal(now, None);
        sig.entry = Some(-1.0);
        let outcome = live.inject_unified(sig, now);

        assert!(!outcome.accepted);
        assert!(matches!(
            outcome.reject,
            Some(SignalReject::InvalidInput(
                set_broker::OrderInputError::NonPositivePrice
            ))
        ));
        assert!(live.pending_signal().is_none());
        assert!(live.broker().fills.is_empty());
        assert!(live.broker().position.is_none());
        assert_eq!(live.signals_count(), 0);
    }

    #[test]
    fn duplicate_signal_is_rejected() {
        let bars = synth();
        let mut live = LiveEngine::new(
            EngineConfig::default(),
            Box::new(EmaStrategy::new(9, 21, 14)),
        );
        live.warmup_history(&bars);

        let now = bars.last().unwrap().time;
        let first = live.inject_unified(ai_signal(now, None), now);
        assert!(first.accepted);

        let second = live.inject_unified(ai_signal(now, None), now);
        assert!(!second.accepted);
        assert_eq!(second.reject, Some(SignalReject::Duplicate));
        assert_eq!(live.signals_count(), 1);
    }
}
