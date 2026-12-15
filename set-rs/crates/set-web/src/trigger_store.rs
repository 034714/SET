//! 合约条件单本地记录、状态机与磁盘持久化（不保存 API Key / Secret / Passphrase）。
//!
//! 状态口径：**触发不等于成交**。`Triggered` 仅表示触发事件已被观察到；只有交易所委托 /
//! 成交回报确认后，记录才允许进入 `PartiallyFilled` / `Filled`。网络超时、回报延迟等结果
//! 未知状态保持 `Unknown`，不得当作成交；对账查不到记录时保留原状态，不臆造成交。
//!
//! 持久化复用幂等记录的原子 JSON 快照思路：`conditional_orders.json`，先写临时文件再
//! rename；损坏文件备份后重建空表；写盘失败由调用方降级处理，不阻断主流程。

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io;
use std::path::PathBuf;

use set_exchange::FuturesOrder;

/// 条件单本地状态机。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CondStatus {
    /// 已提交，等待触发（挂在交易所的止损 / 止盈触发单）。
    Pending,
    /// 触发事件已观察到；触发后的委托是否成交尚未确认。
    Triggered,
    /// 部分成交。
    PartiallyFilled,
    /// 完全成交。
    Filled,
    /// 撤单请求已提交，等待交易所确认。
    CancelPending,
    /// 撤单成功。
    Canceled,
    /// 撤单失败（交易所明确拒绝）。
    CancelFailed,
    /// 交易所明确拒绝 / 本地校验拒绝。
    Rejected,
    /// 网络超时 / 回报延迟，结果未知；需对账，不能当成交。
    Unknown,
}

impl CondStatus {
    /// 序列化短码。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Triggered => "triggered",
            Self::PartiallyFilled => "partially_filled",
            Self::Filled => "filled",
            Self::CancelPending => "cancel_pending",
            Self::Canceled => "canceled",
            Self::CancelFailed => "cancel_failed",
            Self::Rejected => "rejected",
            Self::Unknown => "unknown",
        }
    }

    /// 从请求 / 快照字符串解析；无法识别返回 `None`。
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().replace('-', "_").as_str() {
            "pending" => Some(Self::Pending),
            "triggered" => Some(Self::Triggered),
            "partially_filled" | "partial_fill" => Some(Self::PartiallyFilled),
            "filled" => Some(Self::Filled),
            "cancel_pending" => Some(Self::CancelPending),
            "canceled" | "cancelled" => Some(Self::Canceled),
            "cancel_failed" => Some(Self::CancelFailed),
            "rejected" => Some(Self::Rejected),
            "unknown" => Some(Self::Unknown),
            _ => None,
        }
    }

    /// 中文标签（前端展示）。
    pub fn label(self) -> &'static str {
        match self {
            Self::Pending => "待触发",
            Self::Triggered => "已触发",
            Self::PartiallyFilled => "部分成交",
            Self::Filled => "已成交",
            Self::CancelPending => "撤单中",
            Self::Canceled => "已撤单",
            Self::CancelFailed => "撤单失败",
            Self::Rejected => "已拒绝",
            Self::Unknown => "状态未知",
        }
    }

    /// 是否为需要参与对账的活跃 / 未知状态。
    pub fn active(self) -> bool {
        matches!(
            self,
            Self::Pending
                | Self::Triggered
                | Self::PartiallyFilled
                | Self::CancelPending
                | Self::Unknown
        )
    }
}

/// 状态机生命周期事件。
///
/// 部分事件（触发 / 成交 / 撤单结果）当前仅由离线状态机单测驱动；实时成交回报接入后
/// 由事件馈送迁移，故保留枚举变体不参与本轮编译期构造。
#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CondEvent {
    /// 提交成功回执（记录本身即处于待触发，不推进到触发）。
    SubmitOk,
    /// 观察到触发事件。
    Triggered,
    /// 观察到一笔 / 累计部分成交。
    PartialFill,
    /// 完全成交。
    Filled,
    /// 发起撤单请求。
    CancelRequested,
    /// 撤单确认成功。
    CancelOk,
    /// 撤单确认失败。
    CancelFailed,
    /// 交易所 / 本地明确拒绝。
    Reject,
    /// 结果超时 / 回报丢失，转入未知等待对账。
    Timeout,
}

/// 纯函数：生命周期事件驱动的状态迁移；非法迁移返回中文错误。
///
/// 约束：`Pending` 不直接进 `PartiallyFilled` / `Filled`（必须先经过触发）；`Unknown`
/// 只能由对账证据改变，不接受生命周期事件直接推进。
pub fn transition(cur: CondStatus, ev: CondEvent) -> Result<CondStatus, String> {
    match (cur, ev) {
        (CondStatus::Pending, CondEvent::SubmitOk) => Ok(CondStatus::Pending),
        (CondStatus::Pending | CondStatus::Triggered, CondEvent::Triggered) => {
            Ok(CondStatus::Triggered)
        }
        (CondStatus::Triggered | CondStatus::PartiallyFilled, CondEvent::PartialFill) => {
            Ok(CondStatus::PartiallyFilled)
        }
        (CondStatus::PartiallyFilled, CondEvent::Filled) => Ok(CondStatus::Filled),
        (
            CondStatus::Pending | CondStatus::Triggered | CondStatus::PartiallyFilled,
            CondEvent::CancelRequested,
        ) => Ok(CondStatus::CancelPending),
        (CondStatus::CancelPending, CondEvent::CancelOk) => Ok(CondStatus::Canceled),
        (CondStatus::CancelPending, CondEvent::CancelFailed) => Ok(CondStatus::CancelFailed),
        (
            CondStatus::Pending
            | CondStatus::Triggered
            | CondStatus::PartiallyFilled
            | CondStatus::CancelPending,
            CondEvent::Reject,
        ) => Ok(CondStatus::Rejected),
        (
            CondStatus::Pending
            | CondStatus::Triggered
            | CondStatus::PartiallyFilled
            | CondStatus::CancelPending,
            CondEvent::Timeout,
        ) => Ok(CondStatus::Unknown),
        _ => Err(format!("非法条件单状态迁移：{} + {:?}", cur.as_str(), ev)),
    }
}

/// 一条本地条件单记录。缺失字段可为 `None`；快照缺省值保证旧版本 JSON 可加载。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConditionalOrder {
    /// 本地记录 ID（优先客户端单号；无单号时由后端生成）。
    pub id: String,
    pub exchange: String,
    pub symbol: String,
    pub side: String,
    /// `stop_market` / `take_profit_market` / `stop_limit` / `take_profit_limit`。
    pub kind: String,
    pub trigger_price: f64,
    #[serde(default)]
    pub limit_price: Option<f64>,
    pub qty: f64,
    #[serde(default)]
    pub filled_qty: f64,
    #[serde(default)]
    pub avg_fill_price: Option<f64>,
    #[serde(default)]
    pub fee: Option<f64>,
    #[serde(default)]
    pub realized_pnl: Option<f64>,
    pub status: CondStatus,
    #[serde(default)]
    pub exchange_order_id: Option<String>,
    #[serde(default)]
    pub client_order_id: Option<String>,
    /// 触发时间（秒，未知时为 `None`）。
    #[serde(default)]
    pub trigger_time: Option<i64>,
    pub created_at: i64,
    pub updated_at: i64,
    #[serde(default)]
    pub failure_reason: Option<String>,
    /// 幂等键（与客户端单号一致）。
    #[serde(default)]
    pub idempotency_key: Option<String>,
    #[serde(default)]
    pub reduce_only: bool,
    #[serde(default)]
    pub position_side: String,
    /// 最近一次对账错误（网络 / 鉴权失败等）；成功对账后清空。
    #[serde(default)]
    pub last_error: Option<String>,
}

impl ConditionalOrder {
    #[allow(clippy::too_many_arguments)]
    /// 构造一条 `Pending` 初始记录；时间戳由调用方传入（便于离线单测固定时钟）。
    pub fn new(
        id: String,
        exchange: String,
        symbol: String,
        side: String,
        kind: String,
        trigger_price: f64,
        limit_price: Option<f64>,
        qty: f64,
        status: CondStatus,
        client_order_id: Option<String>,
        reduce_only: bool,
        position_side: String,
        now: i64,
    ) -> Self {
        Self {
            id,
            exchange,
            symbol,
            side,
            kind,
            trigger_price,
            limit_price,
            qty,
            filled_qty: 0.0,
            avg_fill_price: None,
            fee: None,
            realized_pnl: None,
            status,
            exchange_order_id: None,
            client_order_id: client_order_id.clone(),
            trigger_time: None,
            created_at: now,
            updated_at: now,
            failure_reason: None,
            idempotency_key: client_order_id,
            reduce_only,
            position_side,
            last_error: None,
        }
    }

    /// 累计一笔成交回报：成交数量、成交价、手续费、已实现盈亏；均价按数量加权。
    pub fn apply_fill(&mut self, qty: f64, price: f64, fee: f64, realized_pnl: f64, now: i64) {
        if qty <= 0.0 {
            return;
        }
        let prev_qty = self.filled_qty;
        self.filled_qty += qty;
        self.avg_fill_price = Some(match self.avg_fill_price {
            Some(prev) => (prev * prev_qty + price * qty) / self.filled_qty,
            None => price,
        });
        self.fee = Some(self.fee.unwrap_or(0.0) + fee);
        self.realized_pnl = Some(self.realized_pnl.unwrap_or(0.0) + realized_pnl);
        self.updated_at = now;
    }

    /// 对账：依据交易所委托状态与成交数量更新记录；无成交证据时保留原状态。
    ///
    /// 返回本次是否发生了状态 / 成交字段更新。
    pub fn reconcile_from_order(&mut self, order: &FuturesOrder, now: i64) -> bool {
        let mapped = map_exchange_status(&order.status);
        let mut changed = false;

        if let Some(next) = mapped {
            // 状态只能从活跃状态向终态 / 部分成交推进；终态不回退。
            if !matches!(
                self.status,
                CondStatus::Filled | CondStatus::Canceled | CondStatus::Rejected
            ) && self.status != next
            {
                self.status = next;
                changed = true;
            }
        }

        // 累计成交数量与均价（成交回报明细在历史成交接口中按订单号汇总；此处用委托的
        // executed_qty / avgPrice 做 best-effort 对账，缺失则不覆盖已有汇总）。
        if order.executed_qty > 1e-12 {
            if order.avg_price > 0.0 {
                self.apply_fill(order.executed_qty, order.avg_price, 0.0, 0.0, now);
                changed = true;
            } else if self.filled_qty <= 1e-12 {
                self.filled_qty = order.executed_qty;
                changed = true;
            }
        }
        if !order.order_id.is_empty() {
            self.exchange_order_id = Some(order.order_id.clone());
            changed = true;
        }
        self.updated_at = now;
        changed
    }
}

/// 交易所委托状态字符串 → 本地条件单状态；无成交 / 终态证据时返回 `None`（保留当前状态）。
pub fn map_exchange_status(status: &str) -> Option<CondStatus> {
    let s = status.trim().to_ascii_lowercase();
    match s.as_str() {
        "filled" => Some(CondStatus::Filled),
        "partially_filled" | "partial_fill" => Some(CondStatus::PartiallyFilled),
        "canceled" | "cancelled" | "expired" | "closed" => Some(CondStatus::Canceled),
        "rejected" => Some(CondStatus::Rejected),
        // NEW / LIVE / UNTRIGGERED 等：尚无成交或终态证据，保留当前本地状态。
        _ => None,
    }
}

/// 列表过滤条件。
#[derive(Debug, Clone, Default)]
pub struct TriggerFilter {
    pub exchange: Option<String>,
    pub symbol: Option<String>,
    pub status: Option<CondStatus>,
    pub limit: usize,
    pub cursor: Option<String>,
}

const DEFAULT_LIMIT: usize = 50;
const MAX_LIMIT: usize = 100;

impl TriggerFilter {
    /// 解析分页游标（offset）；非法游标按 0 处理。
    pub fn offset(&self) -> usize {
        self.cursor
            .as_deref()
            .and_then(|c| c.parse::<usize>().ok())
            .unwrap_or(0)
    }

    pub fn clamped_limit(&self) -> usize {
        if self.limit == 0 {
            DEFAULT_LIMIT
        } else {
            self.limit.clamp(1, MAX_LIMIT)
        }
    }
}

/// 内存热缓存 + 磁盘权威快照的条件单存储。
pub struct TriggerStore {
    records: HashMap<String, ConditionalOrder>,
    path: PathBuf,
}

fn record_key(exchange: &str, client_order_id: Option<&str>, order_id: Option<&str>) -> String {
    match (client_order_id, order_id) {
        (Some(cid), _) if !cid.is_empty() => format!("{exchange}:cid:{cid}"),
        (None, Some(oid)) if !oid.is_empty() => format!("{exchange}:oid:{oid}"),
        _ => format!("{exchange}:local:"),
    }
}

impl TriggerStore {
    pub fn new(path: PathBuf) -> Self {
        Self {
            records: HashMap::new(),
            path,
        }
    }

    /// 从磁盘加载；文件缺失视为空；JSON 损坏时备份为 `.corrupt-<ts>` 并重建空表。
    pub fn load(path: PathBuf) -> Self {
        let mut store = Self::new(path);
        let text = match std::fs::read_to_string(&store.path) {
            Ok(t) => t,
            Err(_) => return store,
        };
        match serde_json::from_str::<Vec<ConditionalOrder>>(&text) {
            Ok(list) => {
                for rec in list {
                    let key = record_key(
                        &rec.exchange,
                        rec.client_order_id.as_deref(),
                        rec.exchange_order_id.as_deref(),
                    );
                    store.records.insert(key, rec);
                }
            }
            Err(_) => {
                let ts = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                let backup = store.path.with_extension(format!("json.corrupt-{ts}"));
                let _ = std::fs::rename(&store.path, &backup);
            }
        }
        store
    }

    pub fn len(&self) -> usize {
        self.records.len()
    }

    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    pub fn upsert(&mut self, rec: ConditionalOrder) {
        let key = record_key(
            &rec.exchange,
            rec.client_order_id.as_deref(),
            rec.exchange_order_id.as_deref(),
        );
        self.records.insert(key, rec);
    }

    pub fn get(&self, exchange: &str, client_order_id: &str) -> Option<&ConditionalOrder> {
        self.records
            .get(&record_key(exchange, Some(client_order_id), None))
    }

    /// 按交易所订单号查找（撤单成功后回写状态使用）。
    pub fn get_by_order_id(&self, exchange: &str, order_id: &str) -> Option<&ConditionalOrder> {
        self.records
            .values()
            .find(|r| r.exchange == exchange && r.exchange_order_id.as_deref() == Some(order_id))
    }

    /// 所有处于活跃 / 未知状态、需要参与对账的记录（克隆返回，避免跨 await 持有锁）。
    pub fn active_records(&self) -> Vec<ConditionalOrder> {
        self.records
            .values()
            .filter(|r| r.status.active())
            .cloned()
            .collect()
    }

    /// 过滤 + 分页；返回（当前页记录，总数，下一页游标）。
    pub fn list(&self, filter: &TriggerFilter) -> (Vec<ConditionalOrder>, usize, Option<String>) {
        let mut all: Vec<&ConditionalOrder> = self.records.values().collect();
        all.sort_by_key(|r| std::cmp::Reverse(r.created_at));
        let filtered: Vec<&ConditionalOrder> = all
            .into_iter()
            .filter(|r| match &filter.exchange {
                Some(ex) => r.exchange == *ex,
                None => true,
            })
            .filter(|r| match &filter.symbol {
                Some(sym) => r.symbol == *sym,
                None => true,
            })
            .filter(|r| match filter.status {
                Some(st) => r.status == st,
                None => true,
            })
            .collect();
        let total = filtered.len();
        let offset = filter.offset();
        let limit = filter.clamped_limit();
        let page: Vec<ConditionalOrder> = filtered
            .into_iter()
            .skip(offset)
            .take(limit)
            .cloned()
            .collect();
        let next = if offset + limit < total {
            Some((offset + limit).to_string())
        } else {
            None
        };
        (page, total, next)
    }

    /// 原子写：序列化到临时文件，删除目标后 rename；写入失败由调用方降级处理。
    pub fn save(&self) -> io::Result<()> {
        let mut list: Vec<&ConditionalOrder> = self.records.values().collect();
        list.sort_by_key(|r| r.created_at);
        let text = serde_json::to_string_pretty(&list)?;
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let tmp = self.path.with_extension("json.tmp");
        std::fs::write(&tmp, text)?;
        let _ = std::fs::remove_file(&self.path);
        std::fs::rename(&tmp, &self.path)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(tag: &str) -> PathBuf {
        let mut p = std::env::temp_dir();
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        p.push(format!("set-trigger-{tag}-{nonce}"));
        let _ = std::fs::create_dir_all(&p);
        p
    }

    fn sample(status: CondStatus, now: i64) -> ConditionalOrder {
        ConditionalOrder::new(
            "id-1".into(),
            "binance".into(),
            "BTCUSDT".into(),
            "SELL".into(),
            "stop_market".into(),
            90.0,
            None,
            1.0,
            status,
            Some("cid-1".into()),
            true,
            "BOTH".into(),
            now,
        )
    }

    #[test]
    fn legal_lifecycle_and_trigger_is_not_fill() {
        let mut s = CondStatus::Pending;
        s = transition(s, CondEvent::SubmitOk).unwrap();
        assert_eq!(s, CondStatus::Pending);
        s = transition(s, CondEvent::Triggered).unwrap();
        assert_eq!(s, CondStatus::Triggered);
        // Triggered 不能直接 Filled：必须先 PartialFill。
        assert!(transition(s, CondEvent::Filled).is_err());
        s = transition(s, CondEvent::PartialFill).unwrap();
        assert_eq!(s, CondStatus::PartiallyFilled);
        s = transition(s, CondEvent::PartialFill).unwrap();
        assert_eq!(s, CondStatus::PartiallyFilled);
        s = transition(s, CondEvent::Filled).unwrap();
        assert_eq!(s, CondStatus::Filled);
    }

    #[test]
    fn cancel_success_failure_and_reject_paths() {
        let mut s = CondStatus::Triggered;
        s = transition(s, CondEvent::CancelRequested).unwrap();
        assert_eq!(s, CondStatus::CancelPending);
        s = transition(s, CondEvent::CancelFailed).unwrap();
        assert_eq!(s, CondStatus::CancelFailed);

        let mut t = CondStatus::Pending;
        t = transition(t, CondEvent::CancelRequested).unwrap();
        t = transition(t, CondEvent::CancelOk).unwrap();
        assert_eq!(t, CondStatus::Canceled);

        let mut r = CondStatus::Pending;
        r = transition(r, CondEvent::Reject).unwrap();
        assert_eq!(r, CondStatus::Rejected);
    }

    #[test]
    fn timeout_marks_unknown_and_unknown_refuses_lifecycle_events() {
        let mut s = CondStatus::Pending;
        s = transition(s, CondEvent::Timeout).unwrap();
        assert_eq!(s, CondStatus::Unknown);
        assert!(transition(s, CondEvent::Triggered).is_err());
        assert!(transition(s, CondEvent::PartialFill).is_err());
        assert!(transition(s, CondEvent::CancelOk).is_err());
    }

    #[test]
    fn fill_aggregates_qty_weighted_avg_price_fee_pnl() {
        let mut r = sample(CondStatus::Triggered, 1);
        r.apply_fill(0.4, 100.0, 0.01, -1.5, 2);
        r.apply_fill(0.6, 110.0, 0.015, 2.0, 3);
        assert!((r.filled_qty - 1.0).abs() < 1e-9);
        assert!((r.avg_fill_price.unwrap() - 106.0).abs() < 1e-9);
        assert!((r.fee.unwrap() - 0.025).abs() < 1e-12);
        assert!((r.realized_pnl.unwrap() - 0.5).abs() < 1e-12);
    }

    #[test]
    fn persistence_roundtrip_and_no_duplicate_on_replay() {
        let dir = temp_dir("roundtrip");
        let path = dir.join("conditional_orders.json");
        let now = 1_700_000_000i64;
        {
            let mut store = TriggerStore::new(path.clone());
            store.upsert(sample(CondStatus::Pending, now));
            store.save().unwrap();
        }
        let loaded = TriggerStore::load(path.clone());
        assert_eq!(loaded.len(), 1);
        // 同一幂等键重放：覆盖而非新增。
        {
            let mut store = TriggerStore::load(path.clone());
            let mut again = sample(CondStatus::Pending, now);
            again.filled_qty = 0.3;
            store.upsert(again);
            store.save().unwrap();
        }
        let reloaded = TriggerStore::load(path);
        assert_eq!(reloaded.len(), 1);
        assert!((reloaded.get("binance", "cid-1").unwrap().filled_qty - 0.3).abs() < 1e-9);
    }

    #[test]
    fn corrupt_file_is_backed_up_and_rebuilt_empty() {
        let dir = temp_dir("corrupt");
        let path = dir.join("conditional_orders.json");
        std::fs::write(&path, "{broken").unwrap();
        let store = TriggerStore::load(path);
        assert!(store.is_empty());
        let backups: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().to_string())
            .collect();
        assert!(backups.iter().any(|n| n.contains("corrupt-")));
    }

    #[test]
    fn filter_by_exchange_symbol_status_and_paginate() {
        let dir = temp_dir("filter");
        let path = dir.join("triggers.json");
        let now = 1_700_000_000i64;
        let mut store = TriggerStore::new(path);
        for i in 0..6 {
            let mut r = sample(
                if i % 2 == 0 {
                    CondStatus::Pending
                } else {
                    CondStatus::Filled
                },
                now + i,
            );
            r.id = format!("id-{i}");
            r.client_order_id = Some(format!("cid-{i}"));
            r.symbol = if i < 3 {
                "BTCUSDT".into()
            } else {
                "ETHUSDT".into()
            };
            r.exchange = if i < 3 {
                "binance".into()
            } else {
                "okx".into()
            };
            store.upsert(r);
        }
        let (page, total, _) = store.list(&TriggerFilter {
            exchange: Some("binance".into()),
            symbol: Some("BTCUSDT".into()),
            status: Some(CondStatus::Pending),
            limit: 50,
            cursor: None,
        });
        assert_eq!(total, 2);
        assert!(page.iter().all(|r| r.symbol == "BTCUSDT"));

        let mk = |cursor: Option<String>| TriggerFilter {
            exchange: None,
            symbol: None,
            status: None,
            limit: 2,
            cursor,
        };
        let (p1, total, next) = store.list(&mk(None));
        assert_eq!(total, 6);
        assert_eq!(p1.len(), 2);
        let (p2, _, next2) = store.list(&mk(next));
        assert_eq!(p2.len(), 2);
        assert!(next2.is_some());
        let (p3, _, next3) = store.list(&mk(next2));
        assert_eq!(p3.len(), 2);
        assert!(next3.is_none());
    }

    #[test]
    fn exchange_status_mapping_keeps_no_evidence_status() {
        assert_eq!(map_exchange_status("FILLED"), Some(CondStatus::Filled));
        assert_eq!(
            map_exchange_status("PARTIALLY_FILLED"),
            Some(CondStatus::PartiallyFilled)
        );
        assert_eq!(map_exchange_status("CANCELED"), Some(CondStatus::Canceled));
        assert_eq!(map_exchange_status("REJECTED"), Some(CondStatus::Rejected));
        assert_eq!(map_exchange_status("NEW"), None);
        assert_eq!(map_exchange_status("UNTRIGGERED"), None);
    }

    fn order(status: &str, executed: f64, avg: f64, order_id: &str) -> FuturesOrder {
        FuturesOrder {
            order_id: order_id.into(),
            symbol: "BTCUSDT".into(),
            side: "SELL".into(),
            position_side: "BOTH".into(),
            price: 90.0,
            orig_qty: 1.0,
            executed_qty: executed,
            status: status.into(),
            order_type: "STOP_MARKET".into(),
            reduce_only: true,
            time: 1,
            client_order_id: "cid-1".into(),
            avg_price: avg,
            stop_price: 90.0,
            close_position: false,
            update_time: 1,
        }
    }

    #[test]
    fn reconcile_updates_fill_and_does_not_revert_final_state() {
        let mut r = sample(CondStatus::Triggered, 1);
        let o = order("PARTIALLY_FILLED", 0.5, 100.0, "oid-9");
        assert!(r.reconcile_from_order(&o, 2));
        assert_eq!(r.status, CondStatus::PartiallyFilled);
        assert!((r.filled_qty - 0.5).abs() < 1e-9);
        assert_eq!(r.exchange_order_id.as_deref(), Some("oid-9"));

        // 已成交终态不被后续部分成交证据回退。
        let mut filled = sample(CondStatus::Filled, 1);
        let p = order("PARTIALLY_FILLED", 0.2, 99.0, "oid-8");
        filled.reconcile_from_order(&p, 3);
        assert_eq!(filled.status, CondStatus::Filled);
    }

    #[test]
    fn lifecycle_fill_progression_updates_qty_avg_and_remaining() {
        let now = 1_700_000_000i64;
        let mut r = sample(CondStatus::Pending, now);
        r.status = transition(r.status, CondEvent::SubmitOk).unwrap();
        r.status = transition(r.status, CondEvent::Triggered).unwrap();
        assert_eq!(r.status, CondStatus::Triggered);
        // 触发事件本身不产生成交数量。
        assert_eq!(r.filled_qty, 0.0);

        r.apply_fill(0.4, 100.0, 0.01, -0.5, now + 1);
        r.status = transition(r.status, CondEvent::PartialFill).unwrap();
        assert_eq!(r.status, CondStatus::PartiallyFilled);
        assert!((r.filled_qty - 0.4).abs() < 1e-9);
        assert!((r.qty - r.filled_qty - 0.6).abs() < 1e-9);
        assert!((r.avg_fill_price.unwrap() - 100.0).abs() < 1e-9);

        r.apply_fill(0.6, 110.0, 0.015, 1.0, now + 2);
        r.status = transition(r.status, CondEvent::Filled).unwrap();
        assert_eq!(r.status, CondStatus::Filled);
        assert!((r.filled_qty - 1.0).abs() < 1e-9);
        assert!((r.qty - r.filled_qty).abs() < 1e-9);
        assert!((r.avg_fill_price.unwrap() - 106.0).abs() < 1e-9);
        assert!((r.fee.unwrap() - 0.025).abs() < 1e-12);
        assert!((r.realized_pnl.unwrap() - 0.5).abs() < 1e-12);
    }

    #[test]
    fn terminal_states_reject_lifecycle_events() {
        for st in [
            CondStatus::Filled,
            CondStatus::Canceled,
            CondStatus::Rejected,
        ] {
            for ev in [
                CondEvent::Triggered,
                CondEvent::PartialFill,
                CondEvent::Filled,
                CondEvent::CancelOk,
            ] {
                assert!(transition(st, ev).is_err(), "{:?} + {:?}", st, ev);
            }
        }
        // Unknown 不接受任何生命周期事件直接推进。
        for ev in [
            CondEvent::Triggered,
            CondEvent::PartialFill,
            CondEvent::Filled,
            CondEvent::CancelRequested,
            CondEvent::CancelOk,
        ] {
            assert!(transition(CondStatus::Unknown, ev).is_err());
        }
    }

    #[test]
    fn persistence_preserves_status_fill_fee_pnl() {
        let dir = temp_dir("fill-persist");
        let path = dir.join("conditional_orders.json");
        let now = 1_700_000_000i64;
        {
            let mut store = TriggerStore::new(path.clone());
            let mut r = sample(CondStatus::PartiallyFilled, now);
            r.apply_fill(0.5, 100.0, 0.02, -1.0, now + 1);
            store.upsert(r);
            store.save().unwrap();
        }
        let loaded = TriggerStore::load(path);
        let r = loaded.get("binance", "cid-1").unwrap();
        assert_eq!(r.status, CondStatus::PartiallyFilled);
        assert!((r.filled_qty - 0.5).abs() < 1e-9);
        assert!((r.avg_fill_price.unwrap() - 100.0).abs() < 1e-9);
        assert!((r.fee.unwrap() - 0.02).abs() < 1e-12);
        assert!((r.realized_pnl.unwrap() - (-1.0)).abs() < 1e-12);
    }

    #[test]
    fn reconcile_keeps_unknown_without_fill_evidence() {
        let mut r = sample(CondStatus::Unknown, 1);
        let o = order("NEW", 0.0, 0.0, "oid-x");
        let changed = r.reconcile_from_order(&o, 2);
        assert!(changed);
        assert_eq!(r.status, CondStatus::Unknown);
        assert_eq!(r.filled_qty, 0.0);
        assert_eq!(r.exchange_order_id.as_deref(), Some("oid-x"));

        // 已有成交数量、回报缺均价时，不用空均价覆盖本地汇总。
        let mut p = sample(CondStatus::PartiallyFilled, 1);
        p.apply_fill(0.4, 100.0, 0.01, -0.5, 2);
        let weak = order("PARTIALLY_FILLED", 0.1, 0.0, "oid-y");
        p.reconcile_from_order(&weak, 3);
        assert!((p.filled_qty - 0.4).abs() < 1e-9);
    }
}
