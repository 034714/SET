//! 下单意图：区分 AI 推荐与用户手动修改。
//!
//! AI 给出的价位会经过 [`crate::rules::RulePolicy`] 校验/修正；
//! 用户在界面手动改价/手动下单时，标记为 [`OrderSource::Manual`]，
//! 默认跳过 AI 规则的自动修正（但仍保留价格合法性等基础检查），
//! 并在日志中记录来源，便于复盘"哪些是 AI 单、哪些是人工单"。

use crate::types::{Order, OrderKind, Side};

/// 订单来源。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OrderSource {
    /// AI 决策生成（受规则约束）。
    Ai,
    /// 用户手动创建/修改（默认不做自动盈亏比修正）。
    Manual,
}

/// 一笔下单意图（尚未提交给券商）。
#[derive(Debug, Clone)]
pub struct OrderIntent {
    pub source: OrderSource,
    pub symbol: String,
    pub side: Side,
    pub kind: OrderKind,
    pub qty: f64,
    pub entry: Option<f64>,
    pub sl: Option<f64>,
    pub tp1: Option<f64>,
    pub tp2: Option<f64>,
    pub created_time: i64,
}

impl OrderIntent {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        source: OrderSource,
        symbol: impl Into<String>,
        side: Side,
        kind: OrderKind,
        qty: f64,
        entry: Option<f64>,
        sl: Option<f64>,
        tp1: Option<f64>,
        tp2: Option<f64>,
        created_time: i64,
    ) -> Self {
        Self {
            source,
            symbol: symbol.into(),
            side,
            kind,
            qty,
            entry,
            sl,
            tp1,
            tp2,
            created_time,
        }
    }

    /// 用户手动限价/挂单。
    #[allow(clippy::too_many_arguments)]
    pub fn manual(
        symbol: impl Into<String>,
        side: Side,
        kind: OrderKind,
        qty: f64,
        entry: Option<f64>,
        sl: Option<f64>,
        tp1: Option<f64>,
        tp2: Option<f64>,
        created_time: i64,
    ) -> Self {
        Self::new(
            OrderSource::Manual,
            symbol,
            side,
            kind,
            qty,
            entry,
            sl,
            tp1,
            tp2,
            created_time,
        )
    }

    pub fn is_manual(&self) -> bool {
        self.source == OrderSource::Manual
    }

    /// 转换为待提交订单（id 由券商分配；这里传 0）。
    pub fn to_order(&self, id: u64) -> Order {
        Order::new(
            id,
            self.symbol.clone(),
            self.side,
            self.kind,
            self.qty,
            self.entry,
            self.sl,
            self.tp1,
            self.tp2,
            self.created_time,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manual_intent_keeps_levels_and_source() {
        let intent = OrderIntent::manual(
            "BTCUSDT",
            Side::Long,
            OrderKind::Limit,
            0.5,
            Some(100.0),
            Some(97.0),
            Some(104.0),
            Some(108.0),
            1234,
        );
        assert!(intent.is_manual());
        let order = intent.to_order(7);
        assert_eq!(order.id, 7);
        assert_eq!(order.entry, Some(100.0));
        assert_eq!(order.tp1, Some(104.0));
        assert_eq!(order.tp2, Some(108.0));
        assert_eq!(order.qty, 0.5);
    }

    #[test]
    fn ai_intent_not_manual() {
        let intent = OrderIntent::new(
            OrderSource::Ai,
            "BTCUSDT",
            Side::Short,
            OrderKind::Stop,
            1.0,
            Some(100.0),
            Some(103.0),
            Some(96.0),
            Some(92.0),
            0,
        );
        assert!(!intent.is_manual());
    }
}
