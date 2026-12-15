//! 断线重连后的委托 / 持仓 / 条件单对账纯逻辑。
//!
//! 本模块只做「本地状态 + 交易所拉取结果」的比对，产出修正计划（`ReconcilePlan`），
//! **不发起任何网络请求，不自动下单 / 撤单 / 改单，不直接改写本地存储**。
//! 计划是否应用、何时应用，由显式确认后的上层入口决定；当前版本仅提供纯计算与离线测试。
//!
//! 口径硬约束：
//! - 触发 ≠ 成交：只有成交回报（成交数量 / 均价）才能推进成交类状态。
//! - 未知（查询不可达 / 超时未查到）保留原状态，不臆造成交或撤单结论。
//! - 终态（已成交 / 已撤 / 已拒绝）不回退；缺均价 / 缺字段时保守跳过，不用空值覆盖已有汇总。
//! - 幂等冲突以交易所记录为准并标记，不重复下单、不重复记账。

use std::collections::HashMap;
use std::io;
use std::path::Path;

use serde::{Deserialize, Serialize};
use set_exchange::{FuturesOrder, PositionRisk};

use crate::idem_store::{IdemRecord, IdemStatus};
use crate::trigger_store::{CondStatus, ConditionalOrder};

/// 数量比对容差。
const QTY_EPS: f64 = 1e-9;
/// 价格比对容差。
const PRICE_EPS: f64 = 1e-9;

/// 本地委托快照（由幂等记录构造；对账输入，不直接改动存储）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LocalOrder {
    pub exchange: String,
    pub symbol: String,
    pub client_order_id: String,
    pub side: String,
    pub qty: f64,
    pub price: f64,
    pub position_side: String,
    pub reduce_only: bool,
    /// `in_flight` / `success` / `failed`，对应 [`IdemStatus`]。
    pub local_status: String,
    pub old_order_id: Option<String>,
    pub new_order_id: Option<String>,
    pub degraded: bool,
}

impl LocalOrder {
    /// 从幂等记录构造对账快照；不复制回执之外的敏感字段。
    pub fn from_idem(rec: &IdemRecord) -> Self {
        let local_status = match rec.status {
            IdemStatus::InFlight => "in_flight",
            IdemStatus::Success => "success",
            IdemStatus::Failed => "failed",
        };
        Self {
            exchange: rec.exchange.clone(),
            symbol: rec.symbol.clone(),
            client_order_id: rec.client_order_id.clone(),
            side: rec.side.clone(),
            qty: rec.qty,
            price: rec.price,
            position_side: rec.position_side.clone(),
            reduce_only: rec.reduce_only,
            local_status: local_status.to_string(),
            old_order_id: rec.old_order_id.clone(),
            new_order_id: rec.new_order_id.clone(),
            degraded: rec.degraded,
        }
    }
}

/// 本地持仓快照。当前 Web 层尚无独立本地持仓表；该结构供后续接入对账入口时填充。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LocalPosition {
    pub symbol: String,
    pub position_side: String,
    pub qty: f64,
    pub entry_price: f64,
}

/// 委托对账动作类型（仅描述计划；是否应用由显式确认后的入口决定）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrderActionKind {
    /// 交易所确认全部成交。
    MarkFilled,
    /// 交易所确认部分成交。
    MarkPartiallyFilled,
    /// 交易所确认已撤销。
    MarkCanceled,
    /// 交易所明确拒绝。
    MarkRejected,
    /// 交易所委托仍在挂单，本地状态保持不变。
    KeepPending,
    /// 查询未完成 / 连接不可达：结果未知，需再次查询确认。
    QueryAgain,
    /// 查询可达但未查到该委托：需人工核对，不得据此标记成交或已撤。
    ConfirmedAbsentManualCheck,
    /// 同一客户端单号的请求口径与交易所记录不一致（幂等冲突）。
    Conflict,
}

/// 一条委托对账结果。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OrderReconcile {
    pub client_order_id: String,
    pub symbol: String,
    pub action: OrderActionKind,
    pub exchange_order_id: Option<String>,
    pub executed_qty: f64,
    pub avg_price: f64,
    pub remaining_qty: f64,
    pub detail: String,
}

/// 持仓差异类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PositionDiffKind {
    /// 数量与均价一致。
    Match,
    /// 数量存在差异。
    QuantityDiff,
    /// 数量一致但均价存在差异。
    PriceDiff,
    /// 交易所存在持仓，本地无记录。
    MissingLocal,
    /// 本地存在持仓，交易所无记录。
    MissingExchange,
    /// 字段缺失或不可信，保守跳过。
    Skip,
}

/// 一条持仓对账结果（仅计算差异与建议，不输出杠杆 / 保证金调整）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PositionReconcile {
    pub symbol: String,
    pub position_side: String,
    pub kind: PositionDiffKind,
    pub local_qty: f64,
    pub exchange_qty: f64,
    pub qty_diff: f64,
    pub local_entry: f64,
    pub exchange_entry: f64,
    pub price_diff: f64,
    pub detail: String,
}

/// 幂等冲突明细：同一 `clientOrderId` 重放后口径与交易所记录不一致。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConflictRecord {
    pub client_order_id: String,
    pub field: String,
    pub local: String,
    pub exchange: String,
    pub detail: String,
}

/// 条件单对账结果：给出建议状态与剩余量；触发 ≠ 成交的边界由本结构字段区分。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TriggerReconcile {
    pub id: String,
    pub client_order_id: Option<String>,
    pub exchange_order_id: Option<String>,
    /// 本地当前状态短码（对账前）。
    pub local_status: String,
    /// 建议状态短码（[`CondStatus::as_str`]）；无成交证据时保持本地原状态。
    pub suggested_status: String,
    pub filled_qty: f64,
    pub remaining_qty: f64,
    pub detail: String,
}

/// 对账计划汇总：全部为只读计算结果，不含可执行请求。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct ReconcilePlan {
    pub orders: Vec<OrderReconcile>,
    pub positions: Vec<PositionReconcile>,
    pub triggers: Vec<TriggerReconcile>,
    pub conflicts: Vec<ConflictRecord>,
    pub notes: Vec<String>,
}

/// 将交易所委托状态归类为对账动作。未识别状态一律视为仍在挂单（保留本地状态）。
fn classify_order_status(status: &str) -> OrderActionKind {
    match status.trim().to_ascii_lowercase().as_str() {
        "filled" => OrderActionKind::MarkFilled,
        "partially_filled" | "partial_fill" => OrderActionKind::MarkPartiallyFilled,
        "canceled" | "cancelled" | "expired" | "closed" => OrderActionKind::MarkCanceled,
        "rejected" => OrderActionKind::MarkRejected,
        _ => OrderActionKind::KeepPending,
    }
}

fn same_side(local: &str, exchange: &str) -> bool {
    local.trim().eq_ignore_ascii_case(exchange.trim())
}

fn same_position_side(local: &str, exchange: &str) -> bool {
    local.trim().is_empty()
        || exchange.trim().is_empty()
        || local.trim().eq_ignore_ascii_case(exchange.trim())
}

/// 比对本地委托与交易所委托的请求口径，返回冲突明细（空表示一致）。
fn detect_conflicts(local: &LocalOrder, order: &FuturesOrder) -> Vec<ConflictRecord> {
    let mut conflicts = Vec::new();
    if !same_side(&local.side, &order.side) {
        conflicts.push(ConflictRecord {
            client_order_id: local.client_order_id.clone(),
            field: "side".to_string(),
            local: local.side.clone(),
            exchange: order.side.clone(),
            detail: "委托方向与交易所记录不一致，以交易所记录为准，不重复下单".to_string(),
        });
    }
    if (order.orig_qty - local.qty).abs() > QTY_EPS {
        conflicts.push(ConflictRecord {
            client_order_id: local.client_order_id.clone(),
            field: "qty".to_string(),
            local: format!("{:.8}", local.qty),
            exchange: format!("{:.8}", order.orig_qty),
            detail: "委托数量与交易所记录不一致，以交易所记录为准，不重复记账".to_string(),
        });
    }
    if local.price > 0.0 && order.price > 0.0 && (order.price - local.price).abs() > PRICE_EPS {
        conflicts.push(ConflictRecord {
            client_order_id: local.client_order_id.clone(),
            field: "price".to_string(),
            local: format!("{:.8}", local.price),
            exchange: format!("{:.8}", order.price),
            detail: "委托价格与交易所记录不一致，以交易所记录为准".to_string(),
        });
    }
    if !same_position_side(&local.position_side, &order.position_side) {
        conflicts.push(ConflictRecord {
            client_order_id: local.client_order_id.clone(),
            field: "position_side".to_string(),
            local: local.position_side.clone(),
            exchange: order.position_side.clone(),
            detail: "持仓方向与交易所记录不一致，以交易所记录为准".to_string(),
        });
    }
    conflicts
}

/// 委托对账：本地活跃 / 终态委托与交易所挂单列表比对。
///
/// `reachable` 表示交易所查询是否成功完成：`false` 时未匹配委托按未知处理（`QueryAgain`），
/// 不臆造成交或撤单结论；`true` 时未匹配委托标记为「需人工核对的确认缺失」。
pub fn reconcile_orders(
    local: &[LocalOrder],
    exchange: &[FuturesOrder],
    reachable: bool,
) -> (Vec<OrderReconcile>, Vec<ConflictRecord>) {
    let by_cid: HashMap<&str, &FuturesOrder> = exchange
        .iter()
        .filter(|o| !o.client_order_id.is_empty())
        .map(|o| (o.client_order_id.as_str(), o))
        .collect();

    let mut results = Vec::new();
    let mut conflicts = Vec::new();

    for local_order in local {
        let matched = by_cid.get(local_order.client_order_id.as_str()).copied();

        // 本地已成功（终态）：仅核对幂等冲突；不产生新的状态推进动作。
        if local_order.local_status == "success" {
            if let Some(order) = matched {
                let mut found = detect_conflicts(local_order, order);
                conflicts.append(&mut found);
            }
            continue;
        }

        let Some(order) = matched else {
            let action = if reachable {
                OrderActionKind::ConfirmedAbsentManualCheck
            } else {
                OrderActionKind::QueryAgain
            };
            let detail = match action {
                OrderActionKind::ConfirmedAbsentManualCheck => {
                    "交易所挂单与本次查询均未返回该委托；需人工核对是否被拒或已撤，不得据此标记成交"
                        .to_string()
                }
                OrderActionKind::QueryAgain => {
                    "查询未完成或连接不可达，委托结果未知；保留本地状态，等待再次查询确认"
                        .to_string()
                }
                _ => String::new(),
            };
            results.push(OrderReconcile {
                client_order_id: local_order.client_order_id.clone(),
                symbol: local_order.symbol.clone(),
                action,
                exchange_order_id: None,
                executed_qty: 0.0,
                avg_price: 0.0,
                remaining_qty: local_order.qty,
                detail,
            });
            continue;
        };

        let mut found = detect_conflicts(local_order, order);
        if !found.is_empty() {
            conflicts.append(&mut found);
            results.push(OrderReconcile {
                client_order_id: local_order.client_order_id.clone(),
                symbol: local_order.symbol.clone(),
                action: OrderActionKind::Conflict,
                exchange_order_id: Some(order.order_id.clone()),
                executed_qty: order.executed_qty,
                avg_price: order.avg_price,
                remaining_qty: (order.orig_qty - order.executed_qty).max(0.0),
                detail: "同一客户端单号存在口径冲突；以交易所记录为准，不重复下单、不重复记账，需人工复核".to_string(),
            });
            continue;
        }

        let action = classify_order_status(&order.status);
        let detail = match action {
            OrderActionKind::MarkFilled => {
                "交易所确认全部成交；以交易所成交数量与均价为准".to_string()
            }
            OrderActionKind::MarkPartiallyFilled => {
                "交易所确认部分成交；剩余数量待后续成交回报".to_string()
            }
            OrderActionKind::MarkCanceled => "交易所确认委托已撤销".to_string(),
            OrderActionKind::MarkRejected => "交易所明确拒绝该委托".to_string(),
            OrderActionKind::KeepPending => "交易所委托仍在挂单；本地状态保持不变".to_string(),
            _ => String::new(),
        };
        results.push(OrderReconcile {
            client_order_id: local_order.client_order_id.clone(),
            symbol: local_order.symbol.clone(),
            action,
            exchange_order_id: Some(order.order_id.clone()),
            executed_qty: order.executed_qty,
            avg_price: order.avg_price,
            remaining_qty: (order.orig_qty - order.executed_qty).max(0.0),
            detail,
        });
    }

    (results, conflicts)
}

/// 撤单超时专项对账：撤单请求超时后，交易所可能已撤、仍在挂或已成交。
///
/// 结果只产出计划：超时且未查到委托时保留未知状态（`QueryAgain`），不谎报已撤。
pub fn reconcile_cancel(
    local: &LocalOrder,
    exchange: Option<&FuturesOrder>,
    cancel_timed_out: bool,
) -> OrderReconcile {
    let Some(order) = exchange else {
        return OrderReconcile {
            client_order_id: local.client_order_id.clone(),
            symbol: local.symbol.clone(),
            action: if cancel_timed_out {
                OrderActionKind::QueryAgain
            } else {
                OrderActionKind::ConfirmedAbsentManualCheck
            },
            exchange_order_id: None,
            executed_qty: 0.0,
            avg_price: 0.0,
            remaining_qty: local.qty,
            detail: if cancel_timed_out {
                "撤单请求超时且当前未查询到委托；结果未知，保留待确认状态，需再次查询核实"
                    .to_string()
            } else {
                "本次查询未返回该委托；需人工核对撤单结果".to_string()
            },
        };
    };

    if !cancel_timed_out {
        let action = classify_order_status(&order.status);
        return OrderReconcile {
            client_order_id: local.client_order_id.clone(),
            symbol: local.symbol.clone(),
            action,
            exchange_order_id: Some(order.order_id.clone()),
            executed_qty: order.executed_qty,
            avg_price: order.avg_price,
            remaining_qty: (order.orig_qty - order.executed_qty).max(0.0),
            detail: "按交易所委托状态核对撤单结果".to_string(),
        };
    }

    match classify_order_status(&order.status) {
        OrderActionKind::MarkCanceled => OrderReconcile {
            client_order_id: local.client_order_id.clone(),
            symbol: local.symbol.clone(),
            action: OrderActionKind::MarkCanceled,
            exchange_order_id: Some(order.order_id.clone()),
            executed_qty: order.executed_qty,
            avg_price: order.avg_price,
            remaining_qty: 0.0,
            detail: "撤单超时后查询到委托已撤销；以交易所撤单记录为准".to_string(),
        },
        OrderActionKind::MarkFilled => OrderReconcile {
            client_order_id: local.client_order_id.clone(),
            symbol: local.symbol.clone(),
            action: OrderActionKind::MarkFilled,
            exchange_order_id: Some(order.order_id.clone()),
            executed_qty: order.executed_qty,
            avg_price: order.avg_price,
            remaining_qty: (order.orig_qty - order.executed_qty).max(0.0),
            detail: "撤单超时期间委托已成交；撤单未生效，以交易所成交记录为准".to_string(),
        },
        OrderActionKind::MarkPartiallyFilled => OrderReconcile {
            client_order_id: local.client_order_id.clone(),
            symbol: local.symbol.clone(),
            action: OrderActionKind::MarkPartiallyFilled,
            exchange_order_id: Some(order.order_id.clone()),
            executed_qty: order.executed_qty,
            avg_price: order.avg_price,
            remaining_qty: (order.orig_qty - order.executed_qty).max(0.0),
            detail: "撤单超时后委托仅部分成交；剩余数量需再次查询撤单结果".to_string(),
        },
        _ => OrderReconcile {
            client_order_id: local.client_order_id.clone(),
            symbol: local.symbol.clone(),
            action: OrderActionKind::KeepPending,
            exchange_order_id: Some(order.order_id.clone()),
            executed_qty: order.executed_qty,
            avg_price: order.avg_price,
            remaining_qty: (order.orig_qty - order.executed_qty).max(0.0),
            detail: "撤单请求超时，交易所委托仍在挂单；需再次查询确认撤单结果，不得标记已撤"
                .to_string(),
        },
    }
}

fn position_key(symbol: &str, side: &str) -> String {
    format!("{}|{}", symbol.trim(), side.trim().to_ascii_lowercase())
}

/// 持仓对账：数量 / 方向 / 均价差异仅输出修正建议，不计算杠杆或保证金调整。
///
/// 交易所均价缺失（`entry_price <= 0`）而本地有均价时，保守跳过均价核对并标注；
/// 任一侧缺失记录时输出缺失类型，不用零值覆盖。
pub fn reconcile_positions(
    local: &[LocalPosition],
    exchange: &[PositionRisk],
) -> Vec<PositionReconcile> {
    let local_by: HashMap<String, &LocalPosition> = local
        .iter()
        .map(|p| (position_key(&p.symbol, &p.position_side), p))
        .collect();
    let exchange_by: HashMap<String, &PositionRisk> = exchange
        .iter()
        .map(|p| (position_key(&p.symbol, &p.position_side), p))
        .collect();

    let mut results: Vec<PositionReconcile> = Vec::new();

    for (key, lp) in &local_by {
        match exchange_by.get(key) {
            None => results.push(PositionReconcile {
                symbol: lp.symbol.clone(),
                position_side: lp.position_side.clone(),
                kind: PositionDiffKind::MissingExchange,
                local_qty: lp.qty,
                exchange_qty: 0.0,
                qty_diff: -lp.qty,
                local_entry: lp.entry_price,
                exchange_entry: 0.0,
                price_diff: 0.0,
                detail: "本地存在持仓但交易所查询未返回；需人工核对，不自动平掉本地记录"
                    .to_string(),
            }),
            Some(ep) => {
                if ep.entry_price <= 0.0 && lp.entry_price > 0.0 {
                    results.push(PositionReconcile {
                        symbol: lp.symbol.clone(),
                        position_side: lp.position_side.clone(),
                        kind: PositionDiffKind::Skip,
                        local_qty: lp.qty,
                        exchange_qty: ep.position_amt,
                        qty_diff: ep.position_amt - lp.qty,
                        local_entry: lp.entry_price,
                        exchange_entry: ep.entry_price,
                        price_diff: 0.0,
                        detail: "交易所均价缺失，保守跳过均价核对；数量差异仅供参考".to_string(),
                    });
                    continue;
                }
                let qty_diff = ep.position_amt - lp.qty;
                let price_diff = ep.entry_price - lp.entry_price;
                let kind = if qty_diff.abs() > QTY_EPS {
                    PositionDiffKind::QuantityDiff
                } else if price_diff.abs() > PRICE_EPS {
                    PositionDiffKind::PriceDiff
                } else {
                    PositionDiffKind::Match
                };
                let detail = match kind {
                    PositionDiffKind::Match => "本地持仓与交易所持仓数量、均价一致".to_string(),
                    PositionDiffKind::QuantityDiff => {
                        "持仓数量存在差异；仅输出差异，不自动调整杠杆或保证金".to_string()
                    }
                    PositionDiffKind::PriceDiff => {
                        "持仓数量一致但均价存在差异；仅记录价差供人工核对".to_string()
                    }
                    _ => String::new(),
                };
                results.push(PositionReconcile {
                    symbol: lp.symbol.clone(),
                    position_side: lp.position_side.clone(),
                    kind,
                    local_qty: lp.qty,
                    exchange_qty: ep.position_amt,
                    qty_diff,
                    local_entry: lp.entry_price,
                    exchange_entry: ep.entry_price,
                    price_diff,
                    detail,
                });
            }
        }
    }

    for (key, ep) in &exchange_by {
        if local_by.contains_key(key) {
            continue;
        }
        results.push(PositionReconcile {
            symbol: ep.symbol.clone(),
            position_side: ep.position_side.clone(),
            kind: PositionDiffKind::MissingLocal,
            local_qty: 0.0,
            exchange_qty: ep.position_amt,
            qty_diff: ep.position_amt,
            local_entry: 0.0,
            exchange_entry: ep.entry_price,
            price_diff: 0.0,
            detail: "交易所存在持仓但本地无记录；需人工核对后再补充本地记录".to_string(),
        });
    }

    results
}

/// 条件单联动对账：交易所侧已触发 / 成交而本地仍待触发时，给出状态修正与剩余量。
///
/// 边界：交易所委托处于挂单（NEW / LIVE / UNTRIGGERED）时保持本地状态；
/// 只有成交回报才推进成交类状态，触发事件本身不等同于成交。
pub fn reconcile_triggers(
    local: &[ConditionalOrder],
    exchange: &[FuturesOrder],
) -> Vec<TriggerReconcile> {
    let by_cid: HashMap<&str, &FuturesOrder> = exchange
        .iter()
        .filter(|o| !o.client_order_id.is_empty())
        .map(|o| (o.client_order_id.as_str(), o))
        .collect();
    let by_order_id: HashMap<&str, &FuturesOrder> = exchange
        .iter()
        .filter(|o| !o.order_id.is_empty())
        .map(|o| (o.order_id.as_str(), o))
        .collect();

    let mut results = Vec::new();
    for trigger in local {
        let matched = trigger
            .client_order_id
            .as_deref()
            .and_then(|cid| by_cid.get(cid).copied())
            .or_else(|| {
                trigger
                    .exchange_order_id
                    .as_deref()
                    .and_then(|oid| by_order_id.get(oid).copied())
            });

        let Some(order) = matched else {
            results.push(TriggerReconcile {
                id: trigger.id.clone(),
                client_order_id: trigger.client_order_id.clone(),
                exchange_order_id: trigger.exchange_order_id.clone(),
                local_status: trigger.status.as_str().to_string(),
                suggested_status: trigger.status.as_str().to_string(),
                filled_qty: trigger.filled_qty,
                remaining_qty: (trigger.qty - trigger.filled_qty).max(0.0),
                detail: "交易所未返回对应委托；触发 ≠ 成交，保持本地状态等待后续对账".to_string(),
            });
            continue;
        };

        match classify_order_status(&order.status) {
            OrderActionKind::MarkFilled => results.push(TriggerReconcile {
                id: trigger.id.clone(),
                client_order_id: trigger.client_order_id.clone(),
                exchange_order_id: Some(order.order_id.clone()),
                local_status: trigger.status.as_str().to_string(),
                suggested_status: CondStatus::Filled.as_str().to_string(),
                filled_qty: order.executed_qty,
                remaining_qty: (order.orig_qty - order.executed_qty).max(0.0),
                detail: "交易所确认委托全部成交；条件单可推进至已成交状态".to_string(),
            }),
            OrderActionKind::MarkPartiallyFilled => results.push(TriggerReconcile {
                id: trigger.id.clone(),
                client_order_id: trigger.client_order_id.clone(),
                exchange_order_id: Some(order.order_id.clone()),
                local_status: trigger.status.as_str().to_string(),
                suggested_status: CondStatus::PartiallyFilled.as_str().to_string(),
                filled_qty: order.executed_qty,
                remaining_qty: (order.orig_qty - order.executed_qty).max(0.0),
                detail: "交易所确认部分成交；条件单记录成交数量与剩余数量".to_string(),
            }),
            OrderActionKind::MarkCanceled => results.push(TriggerReconcile {
                id: trigger.id.clone(),
                client_order_id: trigger.client_order_id.clone(),
                exchange_order_id: Some(order.order_id.clone()),
                local_status: trigger.status.as_str().to_string(),
                suggested_status: CondStatus::Canceled.as_str().to_string(),
                filled_qty: order.executed_qty,
                remaining_qty: (order.orig_qty - order.executed_qty).max(0.0),
                detail: "交易所确认委托已撤销；条件单可推进至已撤销状态".to_string(),
            }),
            OrderActionKind::MarkRejected => results.push(TriggerReconcile {
                id: trigger.id.clone(),
                client_order_id: trigger.client_order_id.clone(),
                exchange_order_id: Some(order.order_id.clone()),
                local_status: trigger.status.as_str().to_string(),
                suggested_status: CondStatus::Rejected.as_str().to_string(),
                filled_qty: order.executed_qty,
                remaining_qty: (order.orig_qty - order.executed_qty).max(0.0),
                detail: "交易所明确拒绝委托；条件单可推进至拒绝状态".to_string(),
            }),
            _ => results.push(TriggerReconcile {
                id: trigger.id.clone(),
                client_order_id: trigger.client_order_id.clone(),
                exchange_order_id: Some(order.order_id.clone()),
                local_status: trigger.status.as_str().to_string(),
                suggested_status: trigger.status.as_str().to_string(),
                filled_qty: trigger.filled_qty,
                remaining_qty: (trigger.qty - trigger.filled_qty).max(0.0),
                detail: "交易所委托仍在挂单；条件单状态保持不变，不以挂单记录视为成交".to_string(),
            }),
        }
    }

    results
}

/// 汇总对账：委托 + 持仓 + 条件单一次性产出计划。
///
/// `reachable` 透传给委托对账；`exchange_positions` 为交易所持仓拉取结果。
pub fn reconcile(
    local_orders: &[LocalOrder],
    local_positions: &[LocalPosition],
    triggers: &[ConditionalOrder],
    exchange_orders: &[FuturesOrder],
    exchange_positions: &[PositionRisk],
    reachable: bool,
) -> ReconcilePlan {
    let (orders, conflicts) = reconcile_orders(local_orders, exchange_orders, reachable);
    let positions = reconcile_positions(local_positions, exchange_positions);
    let triggers = reconcile_triggers(triggers, exchange_orders);

    let mut notes = Vec::new();
    if !reachable {
        notes.push("交易所查询不可达：未匹配委托按未知处理，未臆造成交或撤单结论".to_string());
    }
    if conflicts.is_empty() {
        notes.push("未检测到同一客户端单号的口径冲突".to_string());
    }

    ReconcilePlan {
        orders,
        positions,
        triggers,
        conflicts,
        notes,
    }
}

/// 对账结果分类桶（与前端 `reconcile_ui` 口径一致）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Bucket {
    Consistent,
    Diff,
    Pending,
    Error,
}

impl Bucket {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Consistent => "consistent",
            Self::Diff => "diff",
            Self::Pending => "pending",
            Self::Error => "error",
        }
    }
}

/// 明细类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryKind {
    Order,
    Fill,
    Position,
    Conditional,
    Idempotent,
}

/// 严重级别。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Info,
    Warn,
    Error,
}

impl Severity {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Info => "info",
            Self::Warn => "warn",
            Self::Error => "error",
        }
    }
}

/// 对账明细：本地 / 交易所两侧口径、差异原因、建议动作与自动 / 人工边界。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReconcileEntry {
    pub kind: EntryKind,
    pub bucket: String,
    pub client_order_id: Option<String>,
    pub exchange_order_id: Option<String>,
    pub symbol: String,
    pub local_status: Option<String>,
    pub exchange_status: Option<String>,
    pub local_qty: Option<f64>,
    pub exchange_qty: Option<f64>,
    pub local_price: Option<f64>,
    pub exchange_price: Option<f64>,
    pub reason: String,
    pub action: String,
    /// 仅本地状态 / 快照 / 幂等记录可在有交易所明确证据时自动修正。
    pub auto_applicable: bool,
    /// 需要人工确认（撤单、改单、补单 / 重新下单、冲突复核等写操作）。
    pub requires_manual: bool,
    pub severity: String,
}

/// 汇总计数：一致 / 差异 / 待确认 / 错误。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ReconcileSummary {
    pub consistent: usize,
    pub diff: usize,
    pub pending: usize,
    pub error: usize,
}

/// 一次对账的完整报告（只读计算结果；不携带任何待发送请求）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReconcileReport {
    pub generated_at: i64,
    pub exchange: String,
    pub reachable: bool,
    pub summary: ReconcileSummary,
    pub entries: Vec<ReconcileEntry>,
    pub notes: Vec<String>,
}

/// 委托动作稳定短码（前端展示与筛选复用）。
pub fn order_action_key(action: OrderActionKind) -> &'static str {
    match action {
        OrderActionKind::MarkFilled => "mark_filled",
        OrderActionKind::MarkPartiallyFilled => "mark_partially_filled",
        OrderActionKind::MarkCanceled => "mark_canceled",
        OrderActionKind::MarkRejected => "mark_rejected",
        OrderActionKind::KeepPending => "keep_pending",
        OrderActionKind::QueryAgain => "query_again",
        OrderActionKind::ConfirmedAbsentManualCheck => "absent_manual_check",
        OrderActionKind::Conflict => "conflict",
    }
}

fn classify_order(action: OrderActionKind) -> (Bucket, bool, bool, Severity) {
    match action {
        OrderActionKind::MarkFilled => (Bucket::Diff, true, false, Severity::Info),
        OrderActionKind::MarkPartiallyFilled => (Bucket::Diff, true, false, Severity::Warn),
        OrderActionKind::MarkCanceled => (Bucket::Diff, true, false, Severity::Info),
        OrderActionKind::MarkRejected => (Bucket::Diff, true, false, Severity::Warn),
        OrderActionKind::KeepPending => (Bucket::Pending, false, false, Severity::Info),
        OrderActionKind::QueryAgain => (Bucket::Pending, false, true, Severity::Warn),
        OrderActionKind::ConfirmedAbsentManualCheck => {
            (Bucket::Pending, false, true, Severity::Warn)
        }
        OrderActionKind::Conflict => (Bucket::Diff, false, true, Severity::Warn),
    }
}

fn classify_position(kind: PositionDiffKind) -> (Bucket, bool, bool, Severity) {
    match kind {
        PositionDiffKind::Match => (Bucket::Consistent, false, false, Severity::Info),
        PositionDiffKind::QuantityDiff
        | PositionDiffKind::PriceDiff
        | PositionDiffKind::MissingLocal
        | PositionDiffKind::MissingExchange => (Bucket::Diff, false, true, Severity::Warn),
        PositionDiffKind::Skip => (Bucket::Pending, false, false, Severity::Info),
    }
}

/// 由对账计划生成报告；`pull_error` 为拉取阶段的网络 / 鉴权 / 超时错误（`None` 表示查询可达）。
///
/// 错误时本地状态不被覆盖：报告仅追加错误明细与备注，委托保持未知 / 待确认。
#[allow(clippy::too_many_arguments)]
pub fn build_report(
    plan: ReconcilePlan,
    local_orders: &[LocalOrder],
    local_triggers: &[ConditionalOrder],
    exchange_orders: &[FuturesOrder],
    exchange: &str,
    generated_at: i64,
    pull_error: Option<&str>,
) -> ReconcileReport {
    let local_by_cid: HashMap<&str, &LocalOrder> = local_orders
        .iter()
        .map(|o| (o.client_order_id.as_str(), o))
        .collect();
    let exch_by_id: HashMap<&str, &FuturesOrder> = exchange_orders
        .iter()
        .filter(|o| !o.order_id.is_empty())
        .map(|o| (o.order_id.as_str(), o))
        .collect();

    let mut entries = Vec::new();

    for o in &plan.orders {
        let local = local_by_cid.get(o.client_order_id.as_str()).copied();
        let exch = o
            .exchange_order_id
            .as_deref()
            .and_then(|id| exch_by_id.get(id).copied());
        let (bucket, auto, manual, severity) = classify_order(o.action);
        entries.push(ReconcileEntry {
            kind: EntryKind::Order,
            bucket: bucket.as_str().to_string(),
            client_order_id: Some(o.client_order_id.clone()),
            exchange_order_id: o.exchange_order_id.clone(),
            symbol: o.symbol.clone(),
            local_status: local.map(|l| l.local_status.clone()),
            exchange_status: exch.map(|e| e.status.clone()),
            local_qty: local.map(|l| l.qty),
            exchange_qty: exch.map(|e| e.orig_qty),
            local_price: local.map(|l| l.price),
            exchange_price: exch.map(|e| e.price),
            reason: o.detail.clone(),
            action: order_action_key(o.action).to_string(),
            auto_applicable: auto,
            requires_manual: manual,
            severity: severity.as_str().to_string(),
        });
    }

    for p in &plan.positions {
        let (bucket, auto, manual, severity) = classify_position(p.kind);
        entries.push(ReconcileEntry {
            kind: EntryKind::Position,
            bucket: bucket.as_str().to_string(),
            client_order_id: None,
            exchange_order_id: None,
            symbol: p.symbol.clone(),
            local_status: None,
            exchange_status: None,
            local_qty: Some(p.local_qty),
            exchange_qty: Some(p.exchange_qty),
            local_price: Some(p.local_entry),
            exchange_price: Some(p.exchange_entry),
            reason: p.detail.clone(),
            action: format!("{:?}", p.kind),
            auto_applicable: auto,
            requires_manual: manual,
            severity: severity.as_str().to_string(),
        });
    }

    for t in &plan.triggers {
        let local = local_triggers.iter().find(|x| x.id == t.id);
        let exch = t
            .exchange_order_id
            .as_deref()
            .and_then(|id| exch_by_id.get(id).copied());
        let changed = t.suggested_status != t.local_status;
        let (bucket, auto, manual, severity) = if changed {
            match t.suggested_status.as_str() {
                "filled" | "partially_filled" | "canceled" | "rejected" => {
                    (Bucket::Diff, true, false, Severity::Info)
                }
                _ => (Bucket::Pending, false, false, Severity::Info),
            }
        } else {
            (Bucket::Pending, false, false, Severity::Info)
        };
        entries.push(ReconcileEntry {
            kind: EntryKind::Conditional,
            bucket: bucket.as_str().to_string(),
            client_order_id: t.client_order_id.clone(),
            exchange_order_id: t.exchange_order_id.clone(),
            symbol: local.map(|l| l.symbol.clone()).unwrap_or_default(),
            local_status: Some(t.local_status.clone()),
            exchange_status: exch.map(|e| e.status.clone()),
            local_qty: local.map(|l| l.qty),
            exchange_qty: exch.map(|e| e.orig_qty),
            local_price: local.and_then(|l| l.limit_price),
            exchange_price: exch.map(|e| e.price),
            reason: t.detail.clone(),
            action: t.suggested_status.clone(),
            auto_applicable: auto,
            requires_manual: manual,
            severity: severity.as_str().to_string(),
        });
    }

    for c in &plan.conflicts {
        entries.push(ReconcileEntry {
            kind: EntryKind::Idempotent,
            bucket: Bucket::Diff.as_str().to_string(),
            client_order_id: Some(c.client_order_id.clone()),
            exchange_order_id: None,
            symbol: String::new(),
            local_status: None,
            exchange_status: None,
            local_qty: None,
            exchange_qty: None,
            local_price: None,
            exchange_price: None,
            reason: format!(
                "{}：{}（本地 {} / 交易所 {}）",
                c.field, c.detail, c.local, c.exchange
            ),
            action: "conflict".to_string(),
            auto_applicable: false,
            requires_manual: true,
            severity: Severity::Warn.as_str().to_string(),
        });
    }

    if let Some(err) = pull_error {
        entries.push(ReconcileEntry {
            kind: EntryKind::Order,
            bucket: Bucket::Error.as_str().to_string(),
            client_order_id: None,
            exchange_order_id: None,
            symbol: String::new(),
            local_status: None,
            exchange_status: None,
            local_qty: None,
            exchange_qty: None,
            local_price: None,
            exchange_price: None,
            reason: format!("对账拉取失败：{err}；本地状态保持不变，未判定委托不存在"),
            action: "pull_error".to_string(),
            auto_applicable: false,
            requires_manual: true,
            severity: Severity::Error.as_str().to_string(),
        });
    }

    let mut summary = ReconcileSummary::default();
    for e in &entries {
        match e.bucket.as_str() {
            "consistent" => summary.consistent += 1,
            "diff" => summary.diff += 1,
            "pending" => summary.pending += 1,
            _ => summary.error += 1,
        }
    }

    let mut notes = plan.notes.clone();
    if pull_error.is_some() {
        notes
            .push("网络 / 鉴权 / 超时错误：仅生成错误报告，本地订单与持仓状态未被覆盖".to_string());
    }

    ReconcileReport {
        generated_at,
        exchange: exchange.to_string(),
        reachable: pull_error.is_none(),
        summary,
        entries,
        notes,
    }
}

/// 报告历史保留份数。
pub const REPORT_LIMIT: usize = 20;

/// 原子写入对账报告历史（`reconcile_reports.json`，保留最近 [`REPORT_LIMIT`] 份）；
/// 不保存密钥 / 回执之外的敏感字段。
pub fn save_report(dir: &Path, report: &ReconcileReport) -> io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let path = dir.join("reconcile_reports.json");
    let mut history: Vec<ReconcileReport> = match std::fs::read_to_string(&path) {
        Ok(text) => serde_json::from_str(&text).unwrap_or_default(),
        Err(_) => Vec::new(),
    };
    history.push(report.clone());
    if history.len() > REPORT_LIMIT {
        history.drain(0..history.len() - REPORT_LIMIT);
    }
    let tmp = dir.join("reconcile_reports.json.tmp");
    std::fs::write(&tmp, serde_json::to_string_pretty(&history)?)?;
    std::fs::rename(&tmp, &path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::trigger_store::CondStatus;

    fn make_order(
        cid: &str,
        status: &str,
        orig_qty: f64,
        executed_qty: f64,
        avg_price: f64,
    ) -> FuturesOrder {
        FuturesOrder {
            order_id: format!("ex-{cid}"),
            symbol: "BTCUSDT".to_string(),
            side: "BUY".to_string(),
            position_side: "LONG".to_string(),
            price: 30_000.0,
            orig_qty,
            executed_qty,
            status: status.to_string(),
            order_type: "LIMIT".to_string(),
            reduce_only: false,
            time: 1_000,
            client_order_id: cid.to_string(),
            avg_price,
            stop_price: 0.0,
            close_position: false,
            update_time: 1_000,
        }
    }

    fn local_order(cid: &str, status: &str) -> LocalOrder {
        LocalOrder {
            exchange: "binance".to_string(),
            symbol: "BTCUSDT".to_string(),
            client_order_id: cid.to_string(),
            side: "BUY".to_string(),
            qty: 1.0,
            price: 30_000.0,
            position_side: "LONG".to_string(),
            reduce_only: false,
            local_status: status.to_string(),
            old_order_id: None,
            new_order_id: None,
            degraded: false,
        }
    }

    #[test]
    fn filled_order_marks_filled_with_fill_evidence() {
        let local = vec![local_order("cid-1", "in_flight")];
        let exchange = vec![make_order("cid-1", "FILLED", 1.0, 1.0, 30_100.0)];
        let (results, conflicts) = reconcile_orders(&local, &exchange, true);
        assert!(conflicts.is_empty());
        assert_eq!(results.len(), 1);
        let r = &results[0];
        assert_eq!(r.action, OrderActionKind::MarkFilled);
        assert_eq!(r.executed_qty, 1.0);
        assert_eq!(r.avg_price, 30_100.0);
        assert_eq!(r.remaining_qty, 0.0);
    }

    #[test]
    fn partial_fill_keeps_remaining_qty() {
        let local = vec![local_order("cid-2", "in_flight")];
        let exchange = vec![make_order("cid-2", "PARTIALLY_FILLED", 1.0, 0.4, 30_050.0)];
        let (results, _) = reconcile_orders(&local, &exchange, true);
        let r = &results[0];
        assert_eq!(r.action, OrderActionKind::MarkPartiallyFilled);
        assert_eq!(r.executed_qty, 0.4);
        assert_eq!(r.remaining_qty, 0.6);
    }

    #[test]
    fn terminal_statuses_and_open_order_keep_pending() {
        let local = vec![
            local_order("cid-cancel", "in_flight"),
            local_order("cid-reject", "in_flight"),
            local_order("cid-new", "in_flight"),
        ];
        let exchange = vec![
            make_order("cid-cancel", "CANCELED", 1.0, 0.0, 0.0),
            make_order("cid-reject", "REJECTED", 1.0, 0.0, 0.0),
            make_order("cid-new", "NEW", 1.0, 0.0, 0.0),
        ];
        let (results, _) = reconcile_orders(&local, &exchange, true);
        assert_eq!(results[0].action, OrderActionKind::MarkCanceled);
        assert_eq!(results[1].action, OrderActionKind::MarkRejected);
        assert_eq!(results[2].action, OrderActionKind::KeepPending);
    }

    #[test]
    fn absent_order_unknown_when_unreachable_manual_check_when_reachable() {
        let local = vec![local_order("cid-ghost", "in_flight")];
        let (unknown, _) = reconcile_orders(&local, &[], false);
        assert_eq!(unknown[0].action, OrderActionKind::QueryAgain);
        assert_eq!(unknown[0].executed_qty, 0.0);
        assert_eq!(unknown[0].remaining_qty, 1.0);

        let (absent, _) = reconcile_orders(&local, &[], true);
        assert_eq!(
            absent[0].action,
            OrderActionKind::ConfirmedAbsentManualCheck
        );
    }

    #[test]
    fn idempotent_conflict_flags_and_does_not_rebook() {
        let mut local = local_order("cid-conflict", "in_flight");
        local.qty = 1.0;
        let mut exchange = make_order("cid-conflict", "NEW", 2.0, 0.0, 0.0);
        exchange.side = "SELL".to_string();
        let (results, conflicts) = reconcile_orders(&[local.clone()], &[exchange.clone()], true);
        assert_eq!(results[0].action, OrderActionKind::Conflict);
        assert_eq!(conflicts.len(), 2); // side + qty
        assert!(conflicts
            .iter()
            .all(|c| c.client_order_id == "cid-conflict"));
    }

    #[test]
    fn success_record_only_checks_conflict_without_action() {
        let local = vec![local_order("cid-ok", "success")];
        let exchange = vec![make_order("cid-ok", "FILLED", 1.0, 1.0, 30_100.0)];
        let (results, conflicts) = reconcile_orders(&local, &exchange, true);
        assert!(results.is_empty());
        assert!(conflicts.is_empty());
    }

    #[test]
    fn cancel_timeout_keeps_unknown_when_order_missing() {
        let local = local_order("cid-cancel-to", "in_flight");
        let plan = reconcile_cancel(&local, None, true);
        assert_eq!(plan.action, OrderActionKind::QueryAgain);
        assert_eq!(plan.executed_qty, 0.0);

        let open = make_order("cid-cancel-to", "NEW", 1.0, 0.0, 0.0);
        let still_open = reconcile_cancel(&local, Some(&open), true);
        assert_eq!(still_open.action, OrderActionKind::KeepPending);

        let filled = make_order("cid-cancel-to", "FILLED", 1.0, 1.0, 30_100.0);
        let filled_after = reconcile_cancel(&local, Some(&filled), true);
        assert_eq!(filled_after.action, OrderActionKind::MarkFilled);
    }

    #[test]
    fn position_reconcile_matches_diffs_and_missing_sides() {
        let local = vec![
            LocalPosition {
                symbol: "BTCUSDT".to_string(),
                position_side: "LONG".to_string(),
                qty: 1.0,
                entry_price: 30_000.0,
            },
            LocalPosition {
                symbol: "ETHUSDT".to_string(),
                position_side: "LONG".to_string(),
                qty: 0.5,
                entry_price: 2_000.0,
            },
        ];
        let exchange = vec![
            PositionRisk {
                symbol: "BTCUSDT".to_string(),
                position_amt: 1.0,
                entry_price: 30_000.0,
                mark_price: 30_200.0,
                un_realized_profit: 200.0,
                leverage: 10.0,
                margin_type: "ISOLATED".to_string(),
                position_side: "LONG".to_string(),
                liquidation_price: 25_000.0,
                notional: 30_200.0,
                isolated_margin: 300.0,
                isolated_wallet: Some(300.0),
                update_time: Some(1_000),
            },
            PositionRisk {
                symbol: "SOLUSDT".to_string(),
                position_amt: 2.0,
                entry_price: 150.0,
                mark_price: 152.0,
                un_realized_profit: 4.0,
                leverage: 5.0,
                margin_type: "CROSSED".to_string(),
                position_side: "SHORT".to_string(),
                liquidation_price: 160.0,
                notional: 304.0,
                isolated_margin: 0.0,
                isolated_wallet: None,
                update_time: Some(1_000),
            },
        ];
        let results = reconcile_positions(&local, &exchange);
        let btc = results.iter().find(|r| r.symbol == "BTCUSDT").unwrap();
        assert_eq!(btc.kind, PositionDiffKind::Match);
        let eth = results.iter().find(|r| r.symbol == "ETHUSDT").unwrap();
        assert_eq!(eth.kind, PositionDiffKind::MissingExchange);
        let sol = results.iter().find(|r| r.symbol == "SOLUSDT").unwrap();
        assert_eq!(sol.kind, PositionDiffKind::MissingLocal);
    }

    #[test]
    fn missing_exchange_entry_price_skips_price_check_conservatively() {
        let local = vec![LocalPosition {
            symbol: "BTCUSDT".to_string(),
            position_side: "LONG".to_string(),
            qty: 1.0,
            entry_price: 30_000.0,
        }];
        let exchange = vec![PositionRisk {
            symbol: "BTCUSDT".to_string(),
            position_amt: 1.2,
            entry_price: 0.0,
            mark_price: 30_200.0,
            un_realized_profit: 240.0,
            leverage: 10.0,
            margin_type: "ISOLATED".to_string(),
            position_side: "LONG".to_string(),
            liquidation_price: 25_000.0,
            notional: 36_240.0,
            isolated_margin: 300.0,
            isolated_wallet: Some(300.0),
            update_time: Some(1_000),
        }];
        let results = reconcile_positions(&local, &exchange);
        assert_eq!(results[0].kind, PositionDiffKind::Skip);
    }

    fn make_trigger(id: &str, cid: &str, status: CondStatus, filled: f64) -> ConditionalOrder {
        ConditionalOrder {
            id: id.to_string(),
            exchange: "binance".to_string(),
            symbol: "BTCUSDT".to_string(),
            side: "SELL".to_string(),
            kind: "stop_market".to_string(),
            trigger_price: 29_000.0,
            limit_price: None,
            qty: 1.0,
            filled_qty: filled,
            avg_fill_price: None,
            fee: None,
            realized_pnl: None,
            status,
            exchange_order_id: None,
            client_order_id: Some(cid.to_string()),
            trigger_time: None,
            created_at: 1_000,
            updated_at: 1_000,
            failure_reason: None,
            idempotency_key: Some(cid.to_string()),
            reduce_only: true,
            position_side: "LONG".to_string(),
            last_error: None,
        }
    }

    #[test]
    fn trigger_linkup_moves_on_fill_evidence_only() {
        let local = vec![
            make_trigger("t-1", "cid-t1", CondStatus::Pending, 0.0),
            make_trigger("t-2", "cid-t2", CondStatus::Pending, 0.0),
            make_trigger("t-3", "cid-t3", CondStatus::Pending, 0.0),
        ];
        let exchange = vec![
            make_order("cid-t1", "FILLED", 1.0, 1.0, 29_050.0),
            make_order("cid-t2", "NEW", 1.0, 0.0, 0.0),
        ];
        let results = reconcile_triggers(&local, &exchange);
        let t1 = results.iter().find(|r| r.id == "t-1").unwrap();
        assert_eq!(t1.suggested_status, CondStatus::Filled.as_str());
        assert_eq!(t1.filled_qty, 1.0);
        let t2 = results.iter().find(|r| r.id == "t-2").unwrap();
        assert_eq!(t2.suggested_status, CondStatus::Pending.as_str());
        assert_eq!(t2.filled_qty, 0.0);
        let t3 = results.iter().find(|r| r.id == "t-3").unwrap();
        assert_eq!(t3.suggested_status, CondStatus::Pending.as_str());
    }

    #[test]
    fn empty_exchange_lists_do_not_panic_or_overwrite_fill_summary() {
        let local_orders = vec![local_order("cid-e", "in_flight")];
        let local_positions = vec![LocalPosition {
            symbol: "BTCUSDT".to_string(),
            position_side: "LONG".to_string(),
            qty: 1.0,
            entry_price: 30_000.0,
        }];
        let local_triggers = vec![make_trigger(
            "t-e",
            "cid-e",
            CondStatus::PartiallyFilled,
            0.4,
        )];
        let plan = reconcile(
            &local_orders,
            &local_positions,
            &local_triggers,
            &[],
            &[],
            false,
        );
        assert_eq!(plan.orders[0].action, OrderActionKind::QueryAgain);
        assert_eq!(plan.positions[0].kind, PositionDiffKind::MissingExchange);
        assert_eq!(plan.triggers[0].filled_qty, 0.4);
        assert!(!plan.notes.is_empty());
    }

    fn match_position() -> PositionRisk {
        PositionRisk {
            symbol: "BTCUSDT".to_string(),
            position_amt: 1.0,
            entry_price: 30_000.0,
            mark_price: 30_200.0,
            un_realized_profit: 200.0,
            leverage: 10.0,
            margin_type: "ISOLATED".to_string(),
            position_side: "LONG".to_string(),
            liquidation_price: 25_000.0,
            notional: 30_200.0,
            isolated_margin: 300.0,
            isolated_wallet: Some(300.0),
            update_time: Some(1_000),
        }
    }

    #[test]
    fn report_classifies_diff_pending_consistent_and_flags() {
        let local_orders = vec![
            local_order("cid-filled", "in_flight"),
            local_order("cid-open", "in_flight"),
        ];
        let exchange_orders = vec![
            make_order("cid-filled", "FILLED", 1.0, 1.0, 30_100.0),
            make_order("cid-open", "NEW", 1.0, 0.0, 0.0),
        ];
        let local_positions = vec![LocalPosition {
            symbol: "BTCUSDT".to_string(),
            position_side: "LONG".to_string(),
            qty: 1.0,
            entry_price: 30_000.0,
        }];
        let plan = reconcile(
            &local_orders,
            &local_positions,
            &[],
            &exchange_orders,
            &[match_position()],
            true,
        );
        let report = build_report(
            plan,
            &local_orders,
            &[],
            &exchange_orders,
            "binance",
            1_000,
            None,
        );
        assert_eq!(report.summary.consistent, 1);
        assert_eq!(report.summary.diff, 1);
        assert_eq!(report.summary.pending, 1);
        assert_eq!(report.summary.error, 0);

        let filled = report
            .entries
            .iter()
            .find(|e| e.client_order_id == Some("cid-filled".to_string()))
            .unwrap();
        assert!(filled.auto_applicable);
        assert!(!filled.requires_manual);
        assert_eq!(filled.bucket, "diff");

        let open = report
            .entries
            .iter()
            .find(|e| e.client_order_id == Some("cid-open".to_string()))
            .unwrap();
        assert!(!open.auto_applicable);
        assert!(!open.requires_manual);
        assert_eq!(open.bucket, "pending");
    }

    #[test]
    fn report_marks_conflict_manual_without_auto() {
        let mut local = local_order("cid-conf", "in_flight");
        local.qty = 1.0;
        let mut exch = make_order("cid-conf", "NEW", 2.0, 0.0, 0.0);
        exch.side = "SELL".to_string();
        let plan = reconcile(&[local.clone()], &[], &[], &[exch.clone()], &[], true);
        let report = build_report(plan, &[local], &[], &[exch], "binance", 1_000, None);

        let conflict = report
            .entries
            .iter()
            .find(|e| e.kind == EntryKind::Idempotent)
            .unwrap();
        assert_eq!(conflict.bucket, "diff");
        assert!(!conflict.auto_applicable);
        assert!(conflict.requires_manual);

        let order = report
            .entries
            .iter()
            .find(|e| e.kind == EntryKind::Order)
            .unwrap();
        assert_eq!(order.action, "conflict");
        assert!(!order.auto_applicable);
        assert!(order.requires_manual);
    }

    #[test]
    fn pull_error_produces_error_entry_and_keeps_local_unknown() {
        let local_orders = vec![local_order("cid-ghost", "in_flight")];
        let plan = reconcile(&local_orders, &[], &[], &[], &[], false);
        let report = build_report(
            plan,
            &local_orders,
            &[],
            &[],
            "binance",
            1_000,
            Some("network timeout"),
        );
        assert!(!report.reachable);
        assert_eq!(report.summary.error, 1);

        let err = report.entries.iter().find(|e| e.bucket == "error").unwrap();
        assert!(err.requires_manual);
        assert!(!err.auto_applicable);

        let ghost = report
            .entries
            .iter()
            .find(|e| e.client_order_id == Some("cid-ghost".to_string()))
            .unwrap();
        assert_eq!(ghost.action, "query_again");
    }

    #[test]
    fn save_report_keeps_recent_history_atomically() {
        let dir = std::env::temp_dir().join(format!(
            "set-recon-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        for i in 0..(REPORT_LIMIT + 3) {
            let report = ReconcileReport {
                generated_at: i as i64,
                exchange: "binance".to_string(),
                reachable: true,
                summary: ReconcileSummary::default(),
                entries: Vec::new(),
                notes: Vec::new(),
            };
            save_report(&dir, &report).unwrap();
        }
        let text = std::fs::read_to_string(dir.join("reconcile_reports.json")).unwrap();
        let history: Vec<ReconcileReport> = serde_json::from_str(&text).unwrap();
        assert_eq!(history.len(), REPORT_LIMIT);
        assert_eq!(history[0].generated_at, 3);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
