//! 合约下单幂等记录：磁盘权威持久层 + 内存热缓存。
//!
//! 每条记录只保存交易所、交易对、客户端单号与请求摘要、状态、回执 JSON 与时间戳；
//! **不保存 API Key / Secret / Passphrase**。文件为 JSON 快照，先写临时文件再 rename，
//! 损坏文件备份为 `.corrupt-<ts>` 后重建，不得导致进程启动失败。

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io;
use std::path::PathBuf;

/// 成功 / 失败记录保留时长（秒）；`in_flight` 保留更久，等待下次对账。
pub const SUCCESS_TTL_SECS: i64 = 24 * 3600;
pub const FAILED_TTL_SECS: i64 = 24 * 3600;
pub const IN_FLIGHT_TTL_SECS: i64 = 7 * 24 * 3600;

/// 幂等记录状态机。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IdemStatus {
    /// 已发起请求，但尚未拿到确定结果（响应丢失 / 超时 / 连接错误）。
    InFlight,
    /// 已收到成功回执。
    Success,
    /// 交易所明确拒绝 / 本地校验明确失败。
    Failed,
}

/// 一条合约下单幂等记录。`receipt` 仅存成功回执 JSON；摘要字段便于人工核对请求口径。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IdemRecord {
    pub exchange: String,
    pub symbol: String,
    pub client_order_id: String,
    pub side: String,
    pub qty: f64,
    pub price: f64,
    pub position_side: String,
    pub reduce_only: bool,
    pub status: IdemStatus,
    pub receipt: Option<serde_json::Value>,
    pub created_at: i64,
    pub updated_at: i64,
    /// 改单 saga：被撤销的原始订单号。
    #[serde(default)]
    pub old_order_id: Option<String>,
    /// 改单 saga：撤旧 + 下新后生成的新订单号（原生 amend 时为空）。
    #[serde(default)]
    pub new_order_id: Option<String>,
    /// 是否走了「撤旧单 + 下新单」降级路径。
    #[serde(default)]
    pub degraded: bool,
}

impl IdemRecord {
    /// 构造一条 `in_flight` 记录（尚无回执）。
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        exchange: &str,
        symbol: &str,
        client_order_id: &str,
        side: &str,
        qty: f64,
        price: f64,
        position_side: &str,
        reduce_only: bool,
        now: i64,
    ) -> Self {
        Self {
            exchange: exchange.to_string(),
            symbol: symbol.to_string(),
            client_order_id: client_order_id.to_string(),
            side: side.to_string(),
            qty,
            price,
            position_side: position_side.to_string(),
            reduce_only,
            status: IdemStatus::InFlight,
            receipt: None,
            created_at: now,
            updated_at: now,
            old_order_id: None,
            new_order_id: None,
            degraded: false,
        }
    }
}

/// 重复提交的纯决策结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdemDecision {
    /// 已有成功回执：直接返回缓存，不再下单。
    Cached,
    /// 记录处于 `in_flight` 且仍在安全窗口：先按单号向交易所反查。
    Reconcile,
    /// 允许继续走下单流程（无记录、失败记录、或已过期的陈旧 in_flight）。
    Allow,
}

fn record_key(exchange: &str, client_order_id: &str) -> String {
    format!("{exchange}:{client_order_id}")
}

/// 记录是否已过保留时长（按状态分别取 TTL）。
pub fn is_expired(rec: &IdemRecord, now: i64) -> bool {
    let ttl = match rec.status {
        IdemStatus::Success => SUCCESS_TTL_SECS,
        IdemStatus::Failed => FAILED_TTL_SECS,
        IdemStatus::InFlight => IN_FLIGHT_TTL_SECS,
    };
    now - rec.updated_at >= ttl
}

/// 纯函数：依据现有记录与当前时间决定本次提交如何处理。
pub fn decide(rec: Option<&IdemRecord>, now: i64) -> IdemDecision {
    match rec {
        Some(r) if r.status == IdemStatus::Success => IdemDecision::Cached,
        Some(r) if r.status == IdemStatus::InFlight => {
            if is_expired(r, now) {
                IdemDecision::Allow
            } else {
                IdemDecision::Reconcile
            }
        }
        // 失败记录不阻塞同单号重试；过期与否都允许继续（旧记录被新记录覆盖）。
        Some(_) => IdemDecision::Allow,
        None => IdemDecision::Allow,
    }
}

/// 持久化幂等存储。内存 `HashMap` 为热缓存，`path` 指向 JSON 快照文件。
pub struct IdemStore {
    records: HashMap<String, IdemRecord>,
    path: PathBuf,
}

impl IdemStore {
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
        match serde_json::from_str::<Vec<IdemRecord>>(&text) {
            Ok(list) => {
                for rec in list {
                    let key = record_key(&rec.exchange, &rec.client_order_id);
                    store.records.insert(key, rec);
                }
            }
            Err(_) => {
                // 损坏不阻断启动：备份旧文件，下次成功写入时覆盖目标。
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

    pub fn get(&self, exchange: &str, client_order_id: &str) -> Option<&IdemRecord> {
        self.records.get(&record_key(exchange, client_order_id))
    }

    /// 全部记录克隆（对账 / 报告生成使用；不复制回执之外的敏感字段）。
    pub fn all_records(&self) -> Vec<IdemRecord> {
        self.records.values().cloned().collect()
    }

    pub fn upsert(&mut self, rec: IdemRecord) {
        let key = record_key(&rec.exchange, &rec.client_order_id);
        self.records.insert(key, rec);
    }

    /// 迁移为成功状态并保存回执 JSON。
    pub fn set_success(
        &mut self,
        exchange: &str,
        client_order_id: &str,
        receipt: serde_json::Value,
        now: i64,
    ) {
        let key = record_key(exchange, client_order_id);
        if let Some(rec) = self.records.get_mut(&key) {
            rec.status = IdemStatus::Success;
            rec.receipt = Some(receipt);
            rec.updated_at = now;
        }
    }

    /// 记录改单 saga 的旧 / 新订单号与是否降级（撤旧 + 下新）。
    pub fn set_saga(
        &mut self,
        exchange: &str,
        client_order_id: &str,
        old_order_id: Option<String>,
        new_order_id: Option<String>,
        degraded: bool,
        now: i64,
    ) {
        let key = record_key(exchange, client_order_id);
        if let Some(rec) = self.records.get_mut(&key) {
            rec.old_order_id = old_order_id;
            rec.new_order_id = new_order_id;
            rec.degraded = degraded;
            rec.updated_at = now;
        }
    }

    /// 迁移状态（成功 / 失败 / 保持 in_flight 时仅刷新更新时间）。
    pub fn set_status(
        &mut self,
        exchange: &str,
        client_order_id: &str,
        status: IdemStatus,
        now: i64,
    ) {
        let key = record_key(exchange, client_order_id);
        if let Some(rec) = self.records.get_mut(&key) {
            rec.status = status;
            rec.updated_at = now;
        }
    }

    /// 清理过期记录；返回被清理条数。
    pub fn prune(&mut self, now: i64) -> usize {
        let before = self.records.len();
        self.records.retain(|_, rec| !is_expired(rec, now));
        before - self.records.len()
    }

    pub fn len(&self) -> usize {
        self.records.len()
    }

    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    /// 原子写：序列化到临时文件，删除目标后 rename；写入失败由调用方降级处理。
    pub fn save(&self) -> io::Result<()> {
        let mut list: Vec<&IdemRecord> = self.records.values().collect();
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
        p.push(format!("set-idem-{tag}-{nonce}"));
        let _ = std::fs::create_dir_all(&p);
        p
    }

    fn sample(ex: &str, cid: &str, status: IdemStatus, now: i64) -> IdemRecord {
        let mut rec = IdemRecord::new(ex, "BTCUSDT", cid, "BUY", 0.1, 100.0, "BOTH", false, now);
        rec.status = status;
        rec
    }

    #[test]
    fn save_load_roundtrip_and_lookup() {
        let dir = temp_dir("roundtrip");
        let path = dir.join("futures_idem.json");
        let now = 1_700_000_000i64;
        {
            let mut store = IdemStore::new(path.clone());
            store.upsert(sample("binance", "cid-1", IdemStatus::Success, now));
            store.upsert(sample("okx", "cid-2", IdemStatus::InFlight, now));
            store.save().unwrap();
        }
        let loaded = IdemStore::load(path);
        assert_eq!(loaded.len(), 2);
        assert!(loaded.get("binance", "cid-1").is_some());
        assert!(loaded.get("gate", "cid-1").is_none());
    }

    #[test]
    fn prune_respects_per_status_ttl() {
        let now = 1_700_000_000i64;
        let mut store = IdemStore::new(temp_dir("prune").join("x.json"));
        // 窗口内：成功、失败、in_flight 都保留。
        store.upsert(sample("binance", "ok-fresh", IdemStatus::Success, now));
        store.upsert(sample("binance", "fail-fresh", IdemStatus::Failed, now));
        store.upsert(sample("binance", "flight-fresh", IdemStatus::InFlight, now));
        // 超 TTL：成功 / 失败被裁剪；陈旧 in_flight 超过 7 天也裁剪。
        store.upsert(sample(
            "binance",
            "ok-old",
            IdemStatus::Success,
            now - SUCCESS_TTL_SECS - 1,
        ));
        store.upsert(sample(
            "binance",
            "fail-old",
            IdemStatus::Failed,
            now - FAILED_TTL_SECS - 1,
        ));
        store.upsert(sample(
            "binance",
            "flight-old",
            IdemStatus::InFlight,
            now - IN_FLIGHT_TTL_SECS - 1,
        ));
        let removed = store.prune(now);
        assert_eq!(removed, 3);
        assert!(store.get("binance", "ok-fresh").is_some());
        assert!(store.get("binance", "fail-fresh").is_some());
        assert!(store.get("binance", "flight-fresh").is_some());
        assert!(store.get("binance", "ok-old").is_none());
    }

    #[test]
    fn corrupt_file_is_backed_up_and_rebuilt_empty() {
        let dir = temp_dir("corrupt");
        let path = dir.join("futures_idem.json");
        std::fs::write(&path, "{not valid json").unwrap();
        let store = IdemStore::load(path.clone());
        assert!(store.is_empty());
        let backups: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().to_string())
            .collect();
        assert!(backups.iter().any(|n| n.contains("corrupt-")));
    }

    #[test]
    fn atomic_write_leaves_no_tmp_file() {
        let dir = temp_dir("atomic");
        let path = dir.join("futures_idem.json");
        {
            let mut store = IdemStore::new(path.clone());
            store.upsert(sample("binance", "cid", IdemStatus::InFlight, 1));
            store.save().unwrap();
        }
        let entries: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().to_string())
            .collect();
        assert!(entries.iter().any(|n| n == "futures_idem.json"));
        assert!(!entries.iter().any(|n| n.ends_with(".tmp")));
    }

    #[test]
    fn decision_maps_status_and_age() {
        let now = 1_700_000_000i64;
        let cached = sample("binance", "c", IdemStatus::Success, now);
        assert_eq!(decide(Some(&cached), now), IdemDecision::Cached);

        let flight = sample("binance", "f", IdemStatus::InFlight, now);
        assert_eq!(decide(Some(&flight), now), IdemDecision::Reconcile);

        let stale = sample(
            "binance",
            "s",
            IdemStatus::InFlight,
            now - IN_FLIGHT_TTL_SECS - 1,
        );
        assert_eq!(decide(Some(&stale), now), IdemDecision::Allow);

        let failed = sample("binance", "p", IdemStatus::Failed, now);
        assert_eq!(decide(Some(&failed), now), IdemDecision::Allow);
        assert_eq!(decide(None, now), IdemDecision::Allow);
    }

    #[test]
    fn saga_incomplete_keeps_inflight_and_persists_ids() {
        let dir = temp_dir("saga");
        let path = dir.join("futures_idem.json");
        let now = 1_700_000_000i64;
        {
            let mut store = IdemStore::new(path.clone());
            let rec = IdemRecord::new(
                "binance", "BTCUSDT", "cid-s", "BUY", 0.1, 100.0, "BOTH", false, now,
            );
            store.upsert(rec);
            store.set_saga(
                "binance",
                "cid-s",
                Some("old-1".into()),
                Some("new-cid-1".into()),
                true,
                now,
            );
            store.set_status("binance", "cid-s", IdemStatus::InFlight, now);
            store.save().unwrap();
        }
        let loaded = IdemStore::load(path);
        let r = loaded.get("binance", "cid-s").unwrap();
        assert_eq!(r.status, IdemStatus::InFlight);
        assert_eq!(r.old_order_id, Some("old-1".into()));
        assert_eq!(r.new_order_id, Some("new-cid-1".into()));
        assert!(r.degraded);
        assert_eq!(loaded.len(), 1);
        // Saga 未完成：窗口内重放走对账，保守阻止重复撤旧 / 下新。
        assert_eq!(decide(Some(r), now), IdemDecision::Reconcile);
    }

    #[test]
    fn successful_replay_keeps_receipt_without_second_record() {
        let dir = temp_dir("replay");
        let path = dir.join("futures_idem.json");
        let now = 1_700_000_000i64;
        let mut store = IdemStore::new(path);
        store.upsert(IdemRecord::new(
            "binance", "BTCUSDT", "cid-r", "BUY", 0.1, 100.0, "BOTH", false, now,
        ));
        let receipt = serde_json::json!({"order_id": "o-1", "status": "FILLED"});
        store.set_success("binance", "cid-r", receipt, now);

        // 同单号重放命中缓存：不产生第二条记录，回执保留，决策为 Cached。
        assert_eq!(store.len(), 1);
        let r = store.get("binance", "cid-r").unwrap();
        assert_eq!(r.status, IdemStatus::Success);
        assert_eq!(
            r.receipt.as_ref().unwrap()["order_id"],
            serde_json::json!("o-1")
        );
        assert_eq!(decide(Some(r), now), IdemDecision::Cached);
    }
}
