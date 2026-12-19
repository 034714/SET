//! 可替换的交易信号源。
//!
//! 引擎只负责"信号在收盘确认、下一根开盘/限价成交、撮合与风控"，具体何时开仓、
//! 给什么价位由实现 [`Strategy`] 的信号源决定：
//! - [`EmaStrategy`]：确定性 EMA 金叉/死叉，价位由引擎按 ATR 推导；
//! - [`ScriptedStrategy`]：测试/回放用，按指定 K 线索引返回预设信号；
//! - 后续的 LLM 策略（`set-decision` 决策结果）实现同一 trait 即可接入。

use std::collections::{HashMap, HashSet};

use set_broker::Side;
use set_core::indicators::{atr, ema};
use set_core::model::Bar;
use set_decision::AiDecision;

use crate::signal::{Signal, SOURCE_AI, SOURCE_EMA};

/// 一根 K 线收盘时产生的开仓信号（历史兼容结构）。
///
/// 新代码应优先使用 [`Signal`]；本结构保留原有构造函数与字段，供策略 trait 与旧测试
/// 使用，并提供双向转换（[`StrategySignal::to_signal`] / [`StrategySignal::from_signal`]）。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct StrategySignal {
    pub side: Side,
    /// 当根 ATR；显式价位缺失时用于推导止损/止盈，也用于规则校验。
    pub atr: f64,
    /// 显式入场价（限价）。`None` 表示以下一根开盘价成交。
    pub entry: Option<f64>,
    /// 显式止损价。
    pub sl: Option<f64>,
    /// 显式第一止盈价。
    pub tp1: Option<f64>,
    /// 显式第二止盈价。
    pub tp2: Option<f64>,
    /// 信号来源说明（如 "EMA金叉" / "LLM: ..."），可写入经验卡。
    pub reason: String,
    /// 信号来源短码：`ema` / `rule` / `ai`（旧调用未设置时按 `ema` 处理）。
    #[serde(default = "default_source")]
    pub source: String,
    /// 模型名称（仅 AI 来源）。
    #[serde(default)]
    pub model: Option<String>,
    /// 数量 / 仓位建议；`None` 使用引擎默认数量。
    #[serde(default)]
    pub quantity: Option<f64>,
    /// 置信度（0~1，可选）。
    #[serde(default)]
    pub confidence: Option<f64>,
    /// 信号生成时间（秒）；0 表示旧信号未携带时间。
    #[serde(default)]
    pub created_at: i64,
    /// 有效期截止时间（秒）；`None` 不设过期约束。
    #[serde(default)]
    pub expires_at: Option<i64>,
}

fn default_source() -> String {
    SOURCE_EMA.to_string()
}

impl StrategySignal {
    /// 仅给方向、价位由引擎按 ATR 推导的信号。
    pub fn market(side: Side, atr: f64, reason: impl Into<String>) -> Self {
        Self {
            side,
            atr,
            entry: None,
            sl: None,
            tp1: None,
            tp2: None,
            reason: reason.into(),
            source: SOURCE_EMA.to_string(),
            model: None,
            quantity: None,
            confidence: None,
            created_at: 0,
            expires_at: None,
        }
    }

    /// 带完整价位的信号（LLM 决策）。
    pub fn with_levels(
        side: Side,
        atr: f64,
        entry: f64,
        sl: f64,
        tp1: f64,
        tp2: f64,
        reason: impl Into<String>,
    ) -> Self {
        Self {
            side,
            atr,
            entry: Some(entry),
            sl: Some(sl),
            tp1: Some(tp1),
            tp2: Some(tp2),
            reason: reason.into(),
            source: SOURCE_AI.to_string(),
            model: None,
            quantity: None,
            confidence: None,
            created_at: 0,
            expires_at: None,
        }
    }

    /// 是否给出了完整的显式价位（入场/止损/TP1/TP2）。
    pub fn has_full_levels(&self) -> bool {
        self.entry.is_some() && self.sl.is_some() && self.tp1.is_some() && self.tp2.is_some()
    }

    /// 转换为统一 [`Signal`]；`exchange` / `symbol` / `now` 由调用方按会话上下文补充。
    pub fn to_signal(&self, exchange: &str, symbol: &str, now: i64) -> Signal {
        Signal::new(
            exchange,
            symbol,
            self.side,
            self.entry,
            self.sl,
            self.tp1,
            self.tp2,
            self.quantity,
            self.confidence,
            if self.created_at > 0 {
                self.created_at
            } else {
                now
            },
            self.expires_at,
            self.source.clone(),
            self.model.clone(),
            self.reason.clone(),
            self.atr,
        )
    }

    /// 从统一 [`Signal`] 还原历史兼容结构。
    pub fn from_signal(sig: Signal) -> Self {
        Self {
            side: sig.side,
            atr: sig.atr,
            entry: sig.entry,
            sl: sig.stop_loss,
            tp1: sig.take_profit_1,
            tp2: sig.take_profit_2,
            reason: sig.reason,
            source: sig.source,
            model: sig.model,
            quantity: sig.quantity,
            confidence: sig.confidence,
            created_at: sig.created_at,
            expires_at: sig.expires_at,
        }
    }
}

/// 交易信号源。
pub trait Strategy {
    /// 回测开始前调用一次，可预计算指标。
    fn prepare(&mut self, _bars: &[Bar]) {}

    /// 预热根数：此索引之前不产生信号。
    fn warmup(&self) -> usize;

    /// 第 `i` 根 K 线收盘时调用；返回的信号在下一根成交。
    fn evaluate(&mut self, bars: &[Bar], i: usize) -> Option<StrategySignal>;

    /// 克隆为 trait object（用于把策略移入增量引擎而不消耗原 runner）。
    fn clone_box(&self) -> Box<dyn Strategy + Send>;
}

/// EMA 金叉/死叉基线策略。
#[derive(Debug, Clone)]
pub struct EmaStrategy {
    fast: usize,
    slow: usize,
    atr_period: usize,
    ema_f: Vec<f64>,
    ema_s: Vec<f64>,
    atr_v: Vec<f64>,
}

impl EmaStrategy {
    pub fn new(fast: usize, slow: usize, atr_period: usize) -> Self {
        Self {
            fast,
            slow,
            atr_period,
            ema_f: Vec::new(),
            ema_s: Vec::new(),
            atr_v: Vec::new(),
        }
    }
}

impl Strategy for EmaStrategy {
    fn prepare(&mut self, bars: &[Bar]) {
        let closes: Vec<f64> = bars.iter().map(|b| b.close).collect();
        let highs: Vec<f64> = bars.iter().map(|b| b.high).collect();
        let lows: Vec<f64> = bars.iter().map(|b| b.low).collect();
        self.ema_f = ema(&closes, self.fast);
        self.ema_s = ema(&closes, self.slow);
        self.atr_v = atr(&highs, &lows, &closes, self.atr_period);
    }

    fn warmup(&self) -> usize {
        self.fast.max(self.slow).max(self.atr_period) + 1
    }

    fn evaluate(&mut self, _bars: &[Bar], i: usize) -> Option<StrategySignal> {
        let (Some(f0), Some(f1), Some(s0), Some(s1), Some(a)) = (
            self.ema_f.get(i - 1).copied(),
            self.ema_f.get(i).copied(),
            self.ema_s.get(i - 1).copied(),
            self.ema_s.get(i).copied(),
            self.atr_v.get(i).copied(),
        ) else {
            return None;
        };
        if !(f0.is_finite() && f1.is_finite() && s0.is_finite() && s1.is_finite() && a > 0.0) {
            return None;
        }
        if f0 <= s0 && f1 > s1 {
            Some(StrategySignal::market(Side::Long, a, "EMA金叉"))
        } else if f0 >= s0 && f1 < s1 {
            Some(StrategySignal::market(Side::Short, a, "EMA死叉"))
        } else {
            None
        }
    }

    fn clone_box(&self) -> Box<dyn Strategy + Send> {
        Box::new(self.clone())
    }
}

/// 按预设 K 线索引返回信号的脚本策略（测试/确定性回放）。
#[derive(Debug, Clone, Default)]
pub struct ScriptedStrategy {
    warmup: usize,
    events: Vec<(usize, StrategySignal)>,
    fired: HashSet<usize>,
}

impl ScriptedStrategy {
    pub fn new(warmup: usize) -> Self {
        Self {
            warmup,
            ..Default::default()
        }
    }

    /// 在第 `bar` 根收盘时返回该信号（链式）。
    pub fn at(mut self, bar: usize, signal: StrategySignal) -> Self {
        self.events.push((bar, signal));
        self
    }
}

impl Strategy for ScriptedStrategy {
    fn warmup(&self) -> usize {
        self.warmup
    }

    fn evaluate(&mut self, _bars: &[Bar], i: usize) -> Option<StrategySignal> {
        if self.fired.contains(&i) {
            return None;
        }
        if let Some(pos) = self.events.iter().position(|(b, _)| *b == i) {
            self.fired.insert(i);
            Some(self.events[pos].1.clone())
        } else {
            None
        }
    }

    fn clone_box(&self) -> Box<dyn Strategy + Send> {
        Box::new(self.clone())
    }
}

/// 由 AI 决策（按 K 线索引）驱动的策略。
///
/// 适用于离线批量调用 LLM 后回放：把每根（或仅在空仓时）得到的
/// [`AiDecision`] 按索引放入；`skip/modify/cancel` 与无法识别方向的决策被忽略。
/// 缺失的价位由引擎按 ATR 推导（需提供 ATR 周期）。
#[derive(Debug, Clone)]
pub struct DecisionMapStrategy {
    warmup: usize,
    atr_period: usize,
    decisions: HashMap<usize, AiDecision>,
    atr_v: Vec<f64>,
    fired: HashSet<usize>,
}

impl DecisionMapStrategy {
    pub fn new(warmup: usize, atr_period: usize) -> Self {
        Self {
            warmup,
            atr_period,
            decisions: HashMap::new(),
            atr_v: Vec::new(),
            fired: HashSet::new(),
        }
    }

    pub fn insert(&mut self, bar: usize, decision: AiDecision) {
        self.decisions.insert(bar, decision);
    }

    pub fn with_decisions(
        warmup: usize,
        atr_period: usize,
        decisions: HashMap<usize, AiDecision>,
    ) -> Self {
        Self {
            warmup,
            atr_period,
            decisions,
            atr_v: Vec::new(),
            fired: HashSet::new(),
        }
    }

    /// 把一条 AI 决策转换为引擎信号；非开仓动作或方向非法时返回 None。
    pub fn signal_from_decision(d: &AiDecision, atr: f64) -> Option<StrategySignal> {
        Self::signal_from_decision_with_model(d, atr, None)
    }

    /// 同上，并附带模型名称（实时 AI 会话传入；离线回放可传 None）。
    pub fn signal_from_decision_with_model(
        d: &AiDecision,
        atr: f64,
        model: Option<String>,
    ) -> Option<StrategySignal> {
        if !d.is_entry_action() {
            return None;
        }
        let side = if d.is_long() {
            Side::Long
        } else if d.is_short() {
            Side::Short
        } else {
            return None;
        };
        let mut sig = StrategySignal::market(side, atr, d.reason.clone());
        sig.source = SOURCE_AI.to_string();
        sig.model = model;
        sig.confidence = d.confidence;
        if let (Some(e), Some(sl), Some(t1), Some(t2)) = (d.entry, d.sl, d.tp1, d.tp2) {
            sig.entry = Some(e);
            sig.sl = Some(sl);
            sig.tp1 = Some(t1);
            sig.tp2 = Some(t2);
        }
        Some(sig)
    }
}

impl Strategy for DecisionMapStrategy {
    fn prepare(&mut self, bars: &[Bar]) {
        let highs: Vec<f64> = bars.iter().map(|b| b.high).collect();
        let lows: Vec<f64> = bars.iter().map(|b| b.low).collect();
        let closes: Vec<f64> = bars.iter().map(|b| b.close).collect();
        self.atr_v = atr(&highs, &lows, &closes, self.atr_period);
    }

    fn warmup(&self) -> usize {
        self.warmup
    }

    fn evaluate(&mut self, _bars: &[Bar], i: usize) -> Option<StrategySignal> {
        if self.fired.contains(&i) {
            return None;
        }
        let d = self.decisions.get(&i)?;
        let atr = self.atr_v.get(i).copied().unwrap_or(0.0);
        let sig = Self::signal_from_decision(d, atr)?;
        self.fired.insert(i);
        Some(sig)
    }

    fn clone_box(&self) -> Box<dyn Strategy + Send> {
        Box::new(self.clone())
    }
}
