//! 信号复盘记录与离线账本摘要。
//!
//! 记录信号从生成、风控接受、成交到平仓的状态迁移；本模块只维护本地纸面复盘状态，
//! 不回填真实交易所成交，也不代表策略在样本外市场有效。

use crate::types::Side;

/// 信号复盘状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewStatus {
    /// 已进入复盘账本，等待风控 / 撮合结果。
    Pending,
    /// 风控通过，尚未生成成交回报。
    Accepted,
    /// 模拟或手动委托已成交。
    Filled,
    /// 持仓已平仓，可读取净 R 与退出原因。
    Closed,
    /// 被风控、幂等、过期或输入校验拒绝。
    Rejected,
}

impl ReviewStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            ReviewStatus::Pending => "pending",
            ReviewStatus::Accepted => "accepted",
            ReviewStatus::Filled => "filled",
            ReviewStatus::Closed => "closed",
            ReviewStatus::Rejected => "rejected",
        }
    }
}

/// 待记录信号的离线字段；价格、数量、置信度未知时保留 `None`，不臆造默认值。
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct NewSignal {
    pub source: String,
    pub model: Option<String>,
    pub symbol: String,
    pub side: Side,
    pub entry: Option<f64>,
    pub stop_loss: Option<f64>,
    pub take_profit_1: Option<f64>,
    pub take_profit_2: Option<f64>,
    pub quantity: Option<f64>,
    pub confidence: Option<f64>,
    pub reason: String,
    pub created_at: i64,
    pub expires_at: Option<i64>,
}

/// 单笔信号的完整复盘记录。
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct SignalReviewRecord {
    pub id: u64,
    pub signal_key: String,
    pub source: String,
    pub model: Option<String>,
    pub symbol: String,
    pub side: Side,
    pub entry: Option<f64>,
    pub stop_loss: Option<f64>,
    pub take_profit_1: Option<f64>,
    pub take_profit_2: Option<f64>,
    pub quantity: Option<f64>,
    pub confidence: Option<f64>,
    pub reason: String,
    pub created_at: i64,
    pub expires_at: Option<i64>,
    pub status: ReviewStatus,
    pub reject_kind: Option<String>,
    pub reject_message: Option<String>,
    pub order_id: Option<u64>,
    pub opened_time: Option<i64>,
    pub exit_price: Option<f64>,
    pub closed_time: Option<i64>,
    pub exit_reason: Option<String>,
    pub net_r: Option<f64>,
}

/// 复盘摘要：按状态与已平仓盈亏分类。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ReviewSummary {
    pub total: usize,
    pub pending: usize,
    pub accepted: usize,
    pub filled: usize,
    pub closed: usize,
    pub rejected: usize,
    pub wins: usize,
    pub losses: usize,
    pub flat: usize,
}

/// 信号复盘账本；可序列化为本地 JSON / JSONL，供重启后展示历史决策。
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ReviewJournal {
    records: Vec<SignalReviewRecord>,
    next_id: u64,
}

impl Default for ReviewJournal {
    fn default() -> Self {
        Self::new()
    }
}

impl ReviewJournal {
    pub fn new() -> Self {
        Self {
            records: Vec::new(),
            next_id: 1,
        }
    }

    /// 从既有记录恢复；缺失 ID 时按最大 ID + 1 续号。
    pub fn from_records(records: Vec<SignalReviewRecord>) -> Self {
        let next_id = records
            .iter()
            .map(|record| record.id)
            .max()
            .map_or(1, |id| id + 1);
        Self { records, next_id }
    }

    /// 追加一条待处理信号，返回复盘记录 ID。
    pub fn record(&mut self, signal: NewSignal) -> u64 {
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        let signal_key = format!("{}:{}:{}", signal.source, signal.symbol, id);
        let record = SignalReviewRecord {
            id,
            signal_key,
            source: signal.source,
            model: signal.model,
            symbol: signal.symbol,
            side: signal.side,
            entry: signal.entry,
            stop_loss: signal.stop_loss,
            take_profit_1: signal.take_profit_1,
            take_profit_2: signal.take_profit_2,
            quantity: signal.quantity,
            confidence: signal.confidence,
            reason: signal.reason,
            created_at: signal.created_at,
            expires_at: signal.expires_at,
            status: ReviewStatus::Pending,
            reject_kind: None,
            reject_message: None,
            order_id: None,
            opened_time: None,
            exit_price: None,
            closed_time: None,
            exit_reason: None,
            net_r: None,
        };
        self.records.push(record);
        id
    }

    /// 将信号标记为拒绝；不存在或已平仓时返回 `false`。
    pub fn reject(&mut self, id: u64, kind: impl Into<String>, message: impl Into<String>) -> bool {
        let Some(record) = self.records.iter_mut().find(|record| record.id == id) else {
            return false;
        };
        if matches!(record.status, ReviewStatus::Closed | ReviewStatus::Filled) {
            return false;
        }
        record.status = ReviewStatus::Rejected;
        record.reject_kind = Some(kind.into());
        record.reject_message = Some(message.into());
        true
    }

    /// 风控通过后标记为已接受；仅 `Pending` 可迁移到 `Accepted`。
    pub fn accept(&mut self, id: u64) -> bool {
        let Some(record) = self.records.iter_mut().find(|record| record.id == id) else {
            return false;
        };
        if record.status != ReviewStatus::Pending {
            return false;
        }
        record.status = ReviewStatus::Accepted;
        true
    }

    /// 提交后把交易所/模拟订单号绑定到已接受的复盘记录（挂单等待成交时）。
    /// 已平仓或已拒绝的记录不再绑定。
    pub fn bind_order(&mut self, id: u64, order_id: u64) -> bool {
        let Some(record) = self.records.iter_mut().find(|record| record.id == id) else {
            return false;
        };
        if matches!(record.status, ReviewStatus::Closed | ReviewStatus::Rejected) {
            return false;
        }
        record.order_id = Some(order_id);
        true
    }

    /// 按订单号查找复盘记录（成交 / 平仓回填用）。
    pub fn find_by_order_id(&self, order_id: u64) -> Option<&SignalReviewRecord> {
        self.records
            .iter()
            .find(|record| record.order_id == Some(order_id))
    }

    /// 记录成交委托号与开仓时间。
    pub fn fill(&mut self, id: u64, order_id: u64, opened_time: i64) -> bool {
        let Some(record) = self.records.iter_mut().find(|record| record.id == id) else {
            return false;
        };
        if !matches!(
            record.status,
            ReviewStatus::Pending | ReviewStatus::Accepted
        ) {
            return false;
        }
        record.status = ReviewStatus::Filled;
        record.order_id = Some(order_id);
        record.opened_time = Some(opened_time);
        true
    }

    /// 记录平仓价格、时间、退出原因与净 R。
    pub fn close(
        &mut self,
        id: u64,
        exit_price: f64,
        closed_time: i64,
        exit_reason: impl Into<String>,
        net_r: f64,
    ) -> bool {
        let Some(record) = self.records.iter_mut().find(|record| record.id == id) else {
            return false;
        };
        if record.status != ReviewStatus::Filled {
            return false;
        }
        record.status = ReviewStatus::Closed;
        record.exit_price = Some(exit_price);
        record.closed_time = Some(closed_time);
        record.exit_reason = Some(exit_reason.into());
        record.net_r = Some(net_r);
        true
    }

    pub fn records(&self) -> &[SignalReviewRecord] {
        &self.records
    }

    pub fn get(&self, id: u64) -> Option<&SignalReviewRecord> {
        self.records.iter().find(|record| record.id == id)
    }

    pub fn summary(&self) -> ReviewSummary {
        let mut summary = ReviewSummary {
            total: self.records.len(),
            pending: 0,
            accepted: 0,
            filled: 0,
            closed: 0,
            rejected: 0,
            wins: 0,
            losses: 0,
            flat: 0,
        };
        for record in &self.records {
            match record.status {
                ReviewStatus::Pending => summary.pending += 1,
                ReviewStatus::Accepted => summary.accepted += 1,
                ReviewStatus::Filled => summary.filled += 1,
                ReviewStatus::Closed => {
                    summary.closed += 1;
                    match record.net_r.map(|net_r| net_r.total_cmp(&0.0)) {
                        Some(std::cmp::Ordering::Greater) => summary.wins += 1,
                        Some(std::cmp::Ordering::Less) => summary.losses += 1,
                        _ => summary.flat += 1,
                    }
                }
                ReviewStatus::Rejected => summary.rejected += 1,
            }
        }
        summary
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_signal() -> NewSignal {
        NewSignal {
            source: "ema".to_string(),
            model: None,
            symbol: "BTCUSDT".to_string(),
            side: Side::Long,
            entry: Some(100.0),
            stop_loss: Some(95.0),
            take_profit_1: Some(105.0),
            take_profit_2: Some(110.0),
            quantity: Some(2.0),
            confidence: Some(0.72),
            reason: "离线测试信号".to_string(),
            created_at: 1000,
            expires_at: Some(1300),
        }
    }

    #[test]
    fn rejected_signal_keeps_risk_reason_and_cannot_fill() {
        let mut journal = ReviewJournal::new();
        let id = journal.record(sample_signal());
        assert!(journal.reject(id, "snapshot_unavailable", "账户快照不可用"));

        let record = journal.get(id).unwrap();
        assert_eq!(record.status, ReviewStatus::Rejected);
        assert_eq!(record.reject_kind.as_deref(), Some("snapshot_unavailable"));
        assert!(!journal.fill(id, 9, 1001));
        assert_eq!(journal.summary().rejected, 1);
    }

    #[test]
    fn accepted_filled_closed_transition_records_net_r() {
        let mut journal = ReviewJournal::new();
        let id = journal.record(sample_signal());
        assert!(journal.accept(id));
        assert!(journal.fill(id, 7, 1002));
        assert!(journal.close(id, 107.0, 1090, "take_profit_1", 1.4));

        let record = journal.get(id).unwrap();
        assert_eq!(record.status, ReviewStatus::Closed);
        assert_eq!(record.order_id, Some(7));
        assert_eq!(record.net_r, Some(1.4));
        let summary = journal.summary();
        assert_eq!(summary.closed, 1);
        assert_eq!(summary.wins, 1);
        assert_eq!(summary.losses, 0);
    }

    #[test]
    fn bind_order_links_pending_record_and_find_by_order_id() {
        let mut journal = ReviewJournal::new();
        let id = journal.record(sample_signal());
        assert!(journal.accept(id));
        assert!(journal.bind_order(id, 42));
        assert_eq!(journal.find_by_order_id(42).unwrap().id, id);
        // 已平仓记录不再绑定。
        assert!(journal.fill(id, 42, 1002));
        assert!(journal.close(id, 107.0, 1090, "take_profit_1", 1.4));
        assert!(!journal.bind_order(id, 99));
        assert!(journal.find_by_order_id(99).is_none());
    }

    #[test]
    fn unknown_id_and_invalid_transitions_return_false() {
        let mut journal = ReviewJournal::new();
        let id = journal.record(sample_signal());
        assert!(!journal.accept(99));
        assert!(journal.fill(id, 1, 1));
        assert!(journal.close(id, 1.0, 2, "x", 0.0));
        assert!(!journal.fill(id, 1, 2));

        let empty = ReviewJournal::from_records(Vec::new());
        assert_eq!(empty.summary().total, 0);
    }
}
