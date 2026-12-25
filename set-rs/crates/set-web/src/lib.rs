//! SET 本地 Web 控制台。
//!
//! 单进程、仅绑定 127.0.0.1，静态页面内嵌进二进制（rust-embed），
//! 提供经验卡管理、交易日志、手动下单记录、交易模式与实盘确认级别设置。
//!
//! 注意：当前手动下单仅写入本地模拟交易日志，**不会**向交易所发送真实订单；
//! 私有交易接口（签名/下单/撤单/持仓）在后续版本接入。

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::{Request, StatusCode};
use axum::middleware::Next;
use axum::response::{Html, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use rust_embed::RustEmbed;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use set_exchange::{
    capabilities, make_draft, parse_history_time_ms, validate_client_order_id,
    validate_order_precision, validate_trigger_req, BinanceFutures, ExchangeError, ExchangeId,
    FuturesAccount, FuturesMarketSource, FuturesOrder, FuturesOrderReceipt, FuturesTrade,
    FuturesTrading, GateFutures, HistoryPage, HistoryQuery, MarketData, MarketSource, OkxFutures,
    OrderDraft, OrderFilters, PositionRisk, PrivateConfig, SignalMetaDraft, Symbol, TriggerKind,
    TriggerOrderReq,
};

use set_broker::{
    Account, AmendError, CloseError, ExecutionCosts, Fill, FundingConfig, LiveConfirm,
    MarginConfig, MarginMode, NewSignal, Order, OrderKind, PaperBroker, RecoveryReport,
    ReviewJournal, RiskLimits, RiskManager, RulePolicy, Side, SlippageModel, TradeJournal,
    TradeRecord, TradingMode,
};
use set_core::model::Bar;
use set_data::{BarSource, CsvBarSource};
use set_decision::{
    parse_ai_decision, system_prompt, user_prompt, CardStore, ChatMessage, ExperienceCard,
    LlmClient, LlmConfig,
};
use set_engine::{BacktestRunner, EngineConfig, Signal};

mod credentials;
mod idem_store;
mod live;
mod logging;
pub mod mt5;
pub mod notify;
pub mod reconcile;
mod sim;
mod trigger_store;
use credentials::{CredMask, CredentialStore, StoredCred};
use idem_store::{decide, IdemDecision, IdemRecord, IdemStatus, IdemStore};
use live::{LiveManager, LiveStartReq};
use logging::AppLogger;
use notify::{NotifyLevel, NotifySink};
use reconcile::{
    build_report, order_action_key, reconcile as run_reconcile, save_report, LocalOrder,
    OrderActionKind, ReconcilePlan, ReconcileReport,
};
use trigger_store::{
    transition, CondEvent, CondStatus, ConditionalOrder, TriggerFilter, TriggerStore,
};

#[derive(RustEmbed)]
#[folder = "static"]
struct Assets;

#[derive(Clone)]
pub struct AppState {
    pub cards: CardStore,
    pub journal: Arc<Mutex<TradeJournal>>,
    pub mode: Arc<Mutex<TradingMode>>,
    pub confirm: Arc<Mutex<LiveConfirm>>,
    pub rules: Arc<Mutex<RulePolicy>>,
    /// 下单前风控（限额/熔断）；配置持久化在 risk.json。
    pub risk: Arc<Mutex<RiskManager>>,
    pub data_dir: PathBuf,
    pub live: LiveManager,
    /// 独立于自动实时会话的本地 PaperBroker：承载手动下单的挂单、持仓、成交与平仓 R。
    pub paper: Arc<Mutex<PaperBroker>>,
    /// 本地保存的 AI 模型配置（密钥仅存本机数据目录，不入库/不提交）。
    pub ai_config: Arc<Mutex<AiConfig>>,
    /// AI 决策历史（内存缓存 + ai_decisions.jsonl 追加持久化）。
    pub ai_history: Arc<Mutex<Vec<AiDecisionRecord>>>,
    /// 交易所 API 凭据（AES-GCM 加密存 credentials.json，接口只返回掩码）。
    pub credentials: Arc<Mutex<CredentialStore>>,
    /// 合约下单幂等记录（磁盘权威持久层 + 内存热缓存；不保存密钥）。
    pub idem: Arc<Mutex<IdemStore>>,
    /// 合约条件单本地记录与状态机（`conditional_orders.json`；不保存密钥）。
    pub triggers: Arc<Mutex<TriggerStore>>,
    /// 本地滚动文件日志；只记录非敏感状态、拒绝原因和订单状态，不写入明文凭据。
    pub logger: Arc<AppLogger>,
    /// 通知出口（桌面壳注入 Tauri 事件转发；CLI / 测试默认 no-op）。
    pub notifier: Option<Arc<dyn NotifySink>>,
    /// 通知开关（持久化在 settings.json；默认开启）。
    pub notify_enabled: Arc<Mutex<bool>>,
    /// 对账后台运行状态（间隔配置持久化在 settings.json；运行时间 / 状态为内存态）。
    pub reconcile: Arc<Mutex<ReconcileRuntime>>,
    /// MT5 本地桥接配置（mt5_config.json；仅保存终端路径/账号/加密凭据引用，不连接）。
    pub mt5_config: Arc<Mutex<mt5::Mt5Config>>,
    /// 信号复盘账本（review.json；手动模拟单的信号→风控→成交→平仓生命周期）。
    pub review: Arc<Mutex<ReviewJournal>>,
    /// 启动恢复报告（recovery_report.json）：未确认真实委托数与 fail-closed 状态。
    pub recovery: Arc<Mutex<RecoveryReport>>,
}

/// 对账后台运行状态：`interval_secs=0` 表示关闭；其余字段记录最近一次只读对账结果。
#[derive(Debug, Clone, Default)]
pub struct ReconcileRuntime {
    pub interval_secs: u64,
    /// 按需对账时是否允许自动应用「仅本地、无资金风险」的修正；后台任务恒为只读。
    pub auto_apply_local: bool,
    pub last_at: Option<i64>,
    /// `disabled` / `idle` / `ok` / `error`。
    pub last_status: String,
    pub last_error: Option<String>,
    pub applied_count: usize,
}

/// 一条对账本地修正审计记录（追加写入 `reconcile_audit.jsonl`；只记录本地状态变更，
/// 不含密钥 / 回执之外的敏感字段）。
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ReconcileAuditEntry {
    pub ts: i64,
    /// 交易所短码。
    pub exchange: String,
    /// `on_demand`（按需触发）/ `scheduled`（后台只读）/ `manual`（人工确认后触发）。
    pub source: String,
    /// 关联对账报告 id（`ReconcileReport.generated_at` 的字符串形式）。
    pub report_id: Option<String>,
    pub client_order_id: Option<String>,
    pub symbol: String,
    /// `idem_order` / `trigger`。
    pub record_kind: String,
    /// 被修正的本地字段：`status` / `degraded` / `filled_qty`。
    pub field: String,
    pub before: String,
    pub after: String,
    pub reason: String,
    pub action: String,
}

/// 持久化的 AI 模型配置。
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct AiConfig {
    pub base_url: String,
    pub model: String,
    pub api_key: String,
    pub updated_at: i64,
}

/// 一条 AI 决策/分析记录。
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct AiDecisionRecord {
    pub ts: i64,
    /// manual（CSV/图表分析）或 live（实时会话）。
    pub source: String,
    pub symbol: String,
    pub interval: String,
    pub model: String,
    pub action: String,
    pub side: String,
    pub entry: Option<f64>,
    pub sl: Option<f64>,
    pub tp1: Option<f64>,
    pub tp2: Option<f64>,
    pub reason: String,
    /// AI 决策置信度（0~1，可选；旧记录缺失时为 None）。
    #[serde(default)]
    pub confidence: Option<f64>,
    pub raw_excerpt: String,
}

type ApiResult = Result<Json<Value>, (StatusCode, Json<Value>)>;

fn ok(v: Value) -> ApiResult {
    Ok(Json(v))
}
fn bad(msg: impl Into<String>) -> (StatusCode, Json<Value>) {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({ "error": msg.into() })),
    )
}
fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[derive(Deserialize, Default)]
struct ListQ {
    cycle: Option<String>,
    archived: Option<bool>,
}

#[derive(Deserialize)]
struct NoteReq {
    note: String,
}
#[derive(Deserialize)]
struct ArchiveReq {
    archived: bool,
}
#[derive(Deserialize, Default)]
struct ClearReq {
    cycle: Option<String>,
}
#[derive(Deserialize)]
struct ModeReq {
    mode: String,
    confirm: Option<String>,
}
#[derive(Deserialize)]
struct ManualOrderReq {
    symbol: String,
    side: String,
    kind: Option<String>,
    qty: f64,
    entry: f64,
    sl: Option<f64>,
    tp1: Option<f64>,
    tp2: Option<f64>,
    /// 客户端幂等键（同一笔确认/重试在窗口内只记录一次）。
    client_order_id: Option<String>,
}

/// 订单草稿预览请求：纯本地校验，不触网、不含凭据、不提交订单。
#[derive(Deserialize, Default)]
struct OrderPreviewReq {
    exchange: String,
    symbol: String,
    side: String,
    qty: f64,
    price: Option<f64>,
    reduce_only: Option<bool>,
    client_order_id: Option<String>,
    signal: Option<PreviewSignalReq>,
}

#[derive(Deserialize, Default)]
struct PreviewSignalReq {
    source: Option<String>,
    model: Option<String>,
    confidence: Option<f64>,
    reason: Option<String>,
    created_at: Option<i64>,
    expires_at: Option<i64>,
}

/// 下单幂等表：client_order_id -> (order_id, 写入时间戳)，仅保留近期窗口。
static ORDER_IDEM: std::sync::OnceLock<
    std::sync::Mutex<std::collections::HashMap<String, (u64, i64)>>,
> = std::sync::OnceLock::new();

fn order_idem() -> &'static std::sync::Mutex<std::collections::HashMap<String, (u64, i64)>> {
    ORDER_IDEM.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

impl AppState {
    /// 构造无通知出口的状态（CLI / 浏览器版 / 测试默认）。
    fn load(data_dir: PathBuf) -> Self {
        Self::load_with(data_dir, None)
    }

    /// 构造状态并注入通知出口；`None` 时使用 no-op sink。
    fn load_with(data_dir: PathBuf, notifier: Option<Arc<dyn NotifySink>>) -> Self {
        let cards = CardStore::new(data_dir.join("cards"));

        let mut journal = TradeJournal::new();
        let trades_path = data_dir.join("trades.jsonl");
        if let Ok(text) = std::fs::read_to_string(&trades_path) {
            let mut records = Vec::new();
            for line in text.lines() {
                if let Ok(r) = serde_json::from_str::<TradeRecord>(line.trim()) {
                    records.push(r);
                }
            }
            journal = TradeJournal::from_records(records);
        }

        let mut rules = RulePolicy::default();
        let rules_path = data_dir.join("rules.json");
        if let Ok(text) = std::fs::read_to_string(&rules_path) {
            if let Ok(r) = serde_json::from_str::<RulePolicy>(&text) {
                rules = r;
            }
        }

        // 风控配置（限额/开关/熔断），独立 risk.json；缺失时用保守默认值。
        let mut risk = RiskManager::new(RiskLimits::default());
        let risk_path = data_dir.join("risk.json");
        if let Ok(text) = std::fs::read_to_string(&risk_path) {
            if let Ok(cfg) = serde_json::from_str::<RiskConfig>(&text) {
                risk = RiskManager::new(cfg.limits);
                risk.set_enabled(cfg.enabled);
                if cfg.kill_switch {
                    risk.kill();
                }
            }
        }

        let mut mode = TradingMode::Paper;
        let mut confirm = LiveConfirm::default();
        let mut notify_enabled = true;
        let mut reconcile_interval: u64 = 0;
        let mut auto_apply_local = true;
        let settings_path = data_dir.join("settings.json");
        if let Ok(text) = std::fs::read_to_string(&settings_path) {
            if let Ok(s) = serde_json::from_str::<Settings>(&text) {
                if let Some(m) = s.mode.as_deref().and_then(TradingMode::from_str) {
                    mode = m;
                }
                if let Some(c) = s.confirm.as_deref().and_then(LiveConfirm::from_str) {
                    confirm = c;
                }
                if let Some(n) = s.notifications {
                    notify_enabled = n;
                }
                if let Some(iv) = s.reconcile_interval_secs {
                    reconcile_interval = iv;
                }
                if let Some(a) = s.auto_apply_local {
                    auto_apply_local = a;
                }
            }
        }

        let mut ai_config = AiConfig::default();
        let ai_cfg_path = data_dir.join("ai_config.json");
        if let Ok(text) = std::fs::read_to_string(&ai_cfg_path) {
            if let Ok(c) = serde_json::from_str::<AiConfig>(&text) {
                ai_config = c;
            }
        }

        let mut ai_history = Vec::new();
        let ai_hist_path = data_dir.join("ai_decisions.jsonl");
        if let Ok(text) = std::fs::read_to_string(&ai_hist_path) {
            for line in text.lines() {
                if let Ok(r) = serde_json::from_str::<AiDecisionRecord>(line.trim()) {
                    ai_history.push(r);
                }
            }
        }

        let credentials = Arc::new(Mutex::new(CredentialStore::new(&data_dir)));
        let logger = Arc::new(AppLogger::new(&data_dir));

        // 合约幂等记录：启动加载磁盘快照并裁剪过期条目；磁盘为权威层，内存为热缓存。
        let idem_path = data_dir.join("futures_idem.json");
        let mut idem = IdemStore::load(idem_path);
        idem.prune(now_secs());

        // 条件单本地记录：启动加载磁盘快照；损坏文件备份后重建空表。
        let triggers_path = data_dir.join("conditional_orders.json");
        let triggers = TriggerStore::load(triggers_path);

        // 本地模拟券商快照：重启后恢复挂单/持仓/成交/平仓；损坏文件备份后重建空表。
        let paper = load_paper_broker(&data_dir);

        // MT5 本地桥接配置：仅保存终端路径/账号/加密凭据引用；缺失时用保守默认值。
        let mut mt5_config = mt5::Mt5Config::default();
        let mt5_cfg_path = data_dir.join("mt5_config.json");
        if let Ok(text) = std::fs::read_to_string(&mt5_cfg_path) {
            if let Ok(c) = serde_json::from_str::<mt5::Mt5Config>(&text) {
                mt5_config = c;
            }
        }

        // 信号复盘账本：重启后恢复手动模拟单的信号/成交/平仓记录；损坏时重建空表。
        let mut review = ReviewJournal::new();
        let review_path = data_dir.join("review.json");
        if let Ok(text) = std::fs::read_to_string(&review_path) {
            match serde_json::from_str::<ReviewJournal>(&text) {
                Ok(j) => review = j,
                Err(e) => {
                    eprintln!("复盘账本损坏，备份后重建: {e}");
                    let backup = data_dir.join("review.json.bak");
                    let _ = std::fs::rename(&review_path, &backup);
                }
            }
        }

        // 启动恢复报告：统计本地未确认的真实委托（InFlight）。离线无法比对交易所
        // 持仓/成交，真实缺口由联网按需对账核对；存在 InFlight 时 fail-closed，
        // 不允许仅凭本地缓存继续开新仓。
        let in_flight = idem
            .all_records()
            .iter()
            .filter(|r| r.status == IdemStatus::InFlight)
            .count();
        let recovery = build_recovery_report(in_flight);

        let state = Self {
            cards,
            journal: Arc::new(Mutex::new(journal)),
            mode: Arc::new(Mutex::new(mode)),
            confirm: Arc::new(Mutex::new(confirm)),
            rules: Arc::new(Mutex::new(rules)),
            risk: Arc::new(Mutex::new(risk)),
            data_dir,
            live: LiveManager::new(),
            paper: Arc::new(Mutex::new(paper)),
            ai_config: Arc::new(Mutex::new(ai_config)),
            ai_history: Arc::new(Mutex::new(ai_history)),
            credentials,
            idem: Arc::new(Mutex::new(idem)),
            triggers: Arc::new(Mutex::new(triggers)),
            logger,
            notifier,
            notify_enabled: Arc::new(Mutex::new(notify_enabled)),
            reconcile: Arc::new(Mutex::new(ReconcileRuntime {
                interval_secs: reconcile_interval,
                auto_apply_local,
                last_at: None,
                last_status: if reconcile_interval == 0 {
                    "disabled".to_string()
                } else {
                    "idle".to_string()
                },
                last_error: None,
                applied_count: 0,
            })),
            mt5_config: Arc::new(Mutex::new(mt5_config)),
            review: Arc::new(Mutex::new(review)),
            recovery: Arc::new(Mutex::new(recovery)),
        };
        let credential_count = state.credentials.lock().unwrap().list_masked().len();
        state.logger.config_loaded(
            &format!("{mode:?}"),
            state.risk.lock().unwrap().is_enabled(),
            credential_count,
        );
        // 启动恢复报告落盘（best-effort，失败不阻断启动）。
        state.save_recovery();
        state
    }

    /// best-effort 通知：开关关闭或无 sink 时直接跳过；不影响交易 / 下单主流程。
    pub fn notify(&self, level: NotifyLevel, title: &str, body: &str) {
        if !*self.notify_enabled.lock().unwrap() {
            return;
        }
        if let Some(sink) = &self.notifier {
            sink.notify(level, title, body);
        }
    }

    /// 构造 AI 客户端：优先使用本地保存的配置，否则回退环境变量。
    pub fn ai_client(&self) -> LlmClient {
        let cfg = self.ai_config.lock().unwrap().clone();
        if !cfg.api_key.is_empty() && !cfg.base_url.is_empty() && !cfg.model.is_empty() {
            return LlmClient::new(LlmConfig::new(cfg.base_url, cfg.model, cfg.api_key));
        }
        LlmClient::from_env()
    }

    fn save_ai_config(&self, cfg: &AiConfig) {
        let _ = std::fs::create_dir_all(&self.data_dir);
        let target = self.data_dir.join("ai_config.json");
        let tmp = self.data_dir.join("ai_config.json.tmp");
        if let Ok(text) = serde_json::to_string_pretty(cfg) {
            let _ = std::fs::write(&tmp, text);
            let _ = std::fs::remove_file(&target);
            let _ = std::fs::rename(&tmp, &target);
        }
    }

    /// 保存 MT5 本地桥接配置（仅终端路径/账号/加密凭据引用，不含明文密码）。
    fn save_mt5_config(&self, cfg: &mt5::Mt5Config) {
        let _ = std::fs::create_dir_all(&self.data_dir);
        let target = self.data_dir.join("mt5_config.json");
        let tmp = self.data_dir.join("mt5_config.json.tmp");
        if let Ok(text) = serde_json::to_string_pretty(cfg) {
            let _ = std::fs::write(&tmp, text);
            let _ = std::fs::remove_file(&target);
            let _ = std::fs::rename(&tmp, &target);
        }
    }

    /// 持久化信号复盘账本（整表原子写；写盘失败只记录日志，不阻断主流程）。
    fn save_review(&self) {
        let review = self.review.lock().unwrap();
        let Ok(text) = serde_json::to_string_pretty(&*review) else {
            eprintln!("复盘账本序列化失败（不阻断下单）");
            return;
        };
        let _ = std::fs::create_dir_all(&self.data_dir);
        let target = self.data_dir.join("review.json");
        let tmp = self.data_dir.join("review.json.tmp");
        let _ = std::fs::write(&tmp, text);
        let _ = std::fs::remove_file(&target);
        let _ = std::fs::rename(&tmp, &target);
    }

    /// 持久化启动恢复报告（整表原子写；写盘失败只记录日志，不阻断主流程）。
    fn save_recovery(&self) {
        let report = self.recovery.lock().unwrap();
        let Ok(text) = serde_json::to_string_pretty(&*report) else {
            eprintln!("恢复报告序列化失败（不阻断启动）");
            return;
        };
        let _ = std::fs::create_dir_all(&self.data_dir);
        let target = self.data_dir.join("recovery_report.json");
        let tmp = self.data_dir.join("recovery_report.json.tmp");
        let _ = std::fs::write(&tmp, text);
        let _ = std::fs::remove_file(&target);
        let _ = std::fs::rename(&tmp, &target);
    }

    /// 追加一条 AI 决策记录（内存 + jsonl 持久化），返回当前总条数。
    pub fn append_ai_decision(&self, rec: AiDecisionRecord) -> usize {
        let mut hist = self.ai_history.lock().unwrap();
        hist.push(rec.clone());
        // 仅保留最近 500 条，避免文件无限增长。
        if hist.len() > 500 {
            let drain = hist.len() - 500;
            hist.drain(0..drain);
        }
        let _ = std::fs::create_dir_all(&self.data_dir);
        let path = self.data_dir.join("ai_decisions.jsonl");
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
        {
            use std::io::Write;
            if let Ok(line) = serde_json::to_string(&rec) {
                let _ = writeln!(f, "{line}");
            }
        }
        hist.len()
    }

    fn clear_ai_history(&self) {
        self.ai_history.lock().unwrap().clear();
        let _ = std::fs::remove_file(self.data_dir.join("ai_decisions.jsonl"));
    }

    /// 追加对账本地修正审计记录（行级 JSON，损坏行不影响既有记录；不保存密钥）。
    pub fn append_reconcile_audit(&self, entries: &[ReconcileAuditEntry]) {
        if entries.is_empty() {
            return;
        }
        let _ = std::fs::create_dir_all(&self.data_dir);
        let path = self.data_dir.join("reconcile_audit.jsonl");
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
        {
            use std::io::Write;
            for e in entries {
                if let Ok(line) = serde_json::to_string(e) {
                    let _ = writeln!(f, "{line}");
                }
            }
        }
    }

    /// 读取最近 `limit` 条对账审计记录（新的在前；损坏行跳过）。
    pub fn read_reconcile_audit(&self, limit: usize) -> Vec<ReconcileAuditEntry> {
        let mut out = Vec::new();
        let path = self.data_dir.join("reconcile_audit.jsonl");
        if let Ok(text) = std::fs::read_to_string(&path) {
            for line in text.lines().rev() {
                if line.trim().is_empty() {
                    continue;
                }
                if let Ok(e) = serde_json::from_str::<ReconcileAuditEntry>(line) {
                    out.push(e);
                    if out.len() >= limit {
                        break;
                    }
                }
            }
        }
        out
    }

    fn save_rules(&self) {
        let rules = self.rules.lock().unwrap();
        let _ = std::fs::create_dir_all(&self.data_dir);
        let _ = std::fs::write(
            self.data_dir.join("rules.json"),
            serde_json::to_string_pretty(&*rules).unwrap_or_default(),
        );
    }

    fn save_risk(&self) {
        let rm = self.risk.lock().unwrap();
        let cfg = RiskConfig {
            limits: rm.limits().clone(),
            enabled: rm.is_enabled(),
            kill_switch: rm.is_killed(),
        };
        let _ = std::fs::create_dir_all(&self.data_dir);
        let _ = std::fs::write(
            self.data_dir.join("risk.json"),
            serde_json::to_string_pretty(&cfg).unwrap_or_default(),
        );
    }

    fn save_settings(&self) {
        let (reconcile_interval_secs, auto_apply_local) = {
            let rt = self.reconcile.lock().unwrap();
            (rt.interval_secs, rt.auto_apply_local)
        };
        let settings = Settings {
            mode: Some(self.mode.lock().unwrap().as_str().to_string()),
            confirm: Some(self.confirm.lock().unwrap().as_str().to_string()),
            notifications: Some(*self.notify_enabled.lock().unwrap()),
            reconcile_interval_secs: Some(reconcile_interval_secs),
            auto_apply_local: Some(auto_apply_local),
        };
        let _ = std::fs::create_dir_all(&self.data_dir);
        let _ = std::fs::write(
            self.data_dir.join("settings.json"),
            serde_json::to_string_pretty(&settings).unwrap_or_default(),
        );
    }

    fn save_journal(&self) {
        let journal = self.journal.lock().unwrap();
        let mut text = String::new();
        for r in journal.records() {
            if let Ok(line) = serde_json::to_string(r) {
                text.push_str(&line);
                text.push('\n');
            }
        }
        let _ = std::fs::create_dir_all(&self.data_dir);
        let target = self.data_dir.join("trades.jsonl");
        let tmp = self.data_dir.join("trades.jsonl.tmp");
        let _ = std::fs::write(&tmp, text);
        // Windows 上 rename 不能覆盖已存在文件，先删除目标。
        let _ = std::fs::remove_file(&target);
        let _ = std::fs::rename(&tmp, &target);
    }

    /// 持久化合约幂等记录；写盘失败只记录日志，不阻断下单主流程。
    fn save_idem(&self) {
        let store = self.idem.lock().unwrap();
        if let Err(e) = store.save() {
            eprintln!("合约幂等记录写入失败（不阻断下单）: {e}");
        }
    }

    /// 持久化条件单本地记录；写盘失败只记录日志，不阻断主流程。
    fn save_triggers(&self) {
        let store = self.triggers.lock().unwrap();
        if let Err(e) = store.save() {
            eprintln!("条件单记录写入失败（不阻断下单）: {e}");
        }
    }

    /// 持久化本地模拟券商快照（挂单/持仓/成交/平仓）；写盘失败只记录日志，不阻断主流程。
    fn save_paper(&self) {
        let broker = self.paper.lock().unwrap();
        let Ok(text) = serde_json::to_string_pretty(&*broker) else {
            eprintln!("PaperBroker 快照序列化失败（不阻断下单）");
            return;
        };
        let _ = std::fs::create_dir_all(&self.data_dir);
        let target = self.data_dir.join("paper_state.json");
        let tmp = self.data_dir.join("paper_state.json.tmp");
        let _ = std::fs::write(&tmp, text);
        // Windows 上 rename 不能覆盖已存在文件，先删除目标。
        let _ = std::fs::remove_file(&target);
        let _ = std::fs::rename(&tmp, &target);
    }

    /// 把一根已收盘 K 线喂入手动 PaperBroker；新产生的成交/平仓事件同步到交易日志与复盘账本。
    fn advance_paper_broker(&self, bar: &Bar) {
        let (new_exits, new_fills) = {
            let mut broker = self.paper.lock().unwrap();
            let before = broker.exits.len();
            let fills = broker.on_bar(bar);
            let exits = broker.exits[before..].to_vec();
            (exits, fills)
        };
        if new_fills.is_empty() && new_exits.is_empty() {
            return;
        }
        if !new_fills.is_empty() {
            let pending: Vec<(u64, u64, i64)> = {
                let review = self.review.lock().unwrap();
                new_fills
                    .iter()
                    .filter_map(|fill| {
                        review
                            .find_by_order_id(fill.order_id)
                            .map(|record| (record.id, fill.order_id, fill.time))
                    })
                    .collect()
            };
            let mut review = self.review.lock().unwrap();
            for (id, order_id, time) in pending {
                review.fill(id, order_id, time);
            }
        }
        if !new_exits.is_empty() {
            {
                let mut journal = self.journal.lock().unwrap();
                for exit in &new_exits {
                    journal.close(
                        exit.order_id,
                        exit.price,
                        exit.time,
                        exit.reason.as_str().to_string(),
                        exit.net_r,
                    );
                }
            }
            let closed: Vec<(u64, f64, i64, String, f64)> = {
                let review = self.review.lock().unwrap();
                new_exits
                    .iter()
                    .filter_map(|exit| {
                        review.find_by_order_id(exit.order_id).map(|record| {
                            (
                                record.id,
                                exit.price,
                                exit.time,
                                exit.reason.as_str().to_string(),
                                exit.net_r,
                            )
                        })
                    })
                    .collect()
            };
            let mut review = self.review.lock().unwrap();
            for (id, price, time, reason, net_r) in closed {
                review.close(id, price, time, reason, net_r);
            }
            self.save_journal();
        }
        self.save_review();
        self.save_paper();
    }
}

/// 启动加载本地模拟券商快照；损坏文件备份后重建空表，缺失时返回默认空券商。
fn load_paper_broker(data_dir: &std::path::Path) -> PaperBroker {
    let path = data_dir.join("paper_state.json");
    let Ok(text) = std::fs::read_to_string(&path) else {
        return PaperBroker::new(ExecutionCosts::default());
    };
    match serde_json::from_str::<PaperBroker>(&text) {
        Ok(broker) => broker,
        Err(e) => {
            eprintln!("PaperBroker 快照损坏，备份后重建: {e}");
            let backup = data_dir.join("paper_state.json.bak");
            let _ = std::fs::rename(&path, &backup);
            PaperBroker::new(ExecutionCosts::default())
        }
    }
}

fn paper_position_notional(broker: &PaperBroker) -> f64 {
    broker
        .position
        .as_ref()
        .map(|p| p.qty * p.entry)
        .unwrap_or(0.0)
}

/// 由本地未确认委托数构造启动恢复报告。离线无法比对交易所持仓 / 成交，
/// 因此 missing_position / missing_fills 恒为 0；真实缺口由联网按需对账补齐。
fn build_recovery_report(in_flight: usize) -> RecoveryReport {
    RecoveryReport::new(in_flight, false, 0)
}

#[derive(Serialize, Deserialize, Default)]
struct Settings {
    mode: Option<String>,
    confirm: Option<String>,
    /// 桌面 / 页面通知开关；缺省视为开启。
    notifications: Option<bool>,
    /// 定时对账间隔（秒）；`0` 表示关闭。后台任务只读拉取 + 本地自动修正关闭。
    reconcile_interval_secs: Option<u64>,
    /// 按需对账时是否自动应用仅本地、无资金风险的修正；缺省视为开启。
    auto_apply_local: Option<bool>,
}

/// 风控持久化配置。
#[derive(Serialize, Deserialize)]
struct RiskConfig {
    limits: RiskLimits,
    enabled: bool,
    kill_switch: bool,
}

impl Default for RiskConfig {
    fn default() -> Self {
        Self {
            limits: RiskLimits::default(),
            enabled: true,
            kill_switch: false,
        }
    }
}

async fn index() -> Html<String> {
    let html = Assets::get("index.html")
        .map(|c| String::from_utf8_lossy(&c.data).into_owned())
        .unwrap_or_else(|| "<h1>SET</h1>".into());
    Html(html)
}

async fn health() -> ApiResult {
    ok(json!({ "status": "ok", "service": "set-web" }))
}

/// MT5 桥接状态：未接通前始终返回 disconnected，不暴露可下单能力。
/// 配置来自本地 mt5_config.json；即使保存了启用配置，行情与交易能力仍恒为 false。
async fn mt5_source_status(State(st): State<AppState>) -> ApiResult {
    let config = st.mt5_config.lock().unwrap().clone();
    let status = mt5::Mt5BridgeStatus::disconnected(
        config,
        "MT5 本地终端未接通；当前不展示行情，也不提供下单能力。".to_string(),
    );
    ok(json!({
        "connected": false,
        "status": status.state,
        "reason": status.reason,
        "bridge": "本机 Windows MT5 终端 + Python/MQL5 本地桥接；Rust 不能直连经纪商服务器。",
        "security": "账号、服务器与密码仅由本地桥接加密保存；不写入 Web 日志，未连接前不显示已连接或可下单。",
        "license_note": "MetaTrader5 Python 包与 MQL5 桥接依赖单独评估；当前 workspace 未新增第三方 SDK。",
        "trading_enabled": false,
        "market_available": status.market_available,
        "trading_available": status.trading_available,
        "config": status.config,
    }))
}

#[derive(Deserialize, Default)]
struct Mt5ConfigReq {
    enabled: Option<bool>,
    terminal_path: Option<String>,
    account: Option<String>,
    /// 仅保存加密存储引用；本接口不接受明文密码或密钥。
    encrypted_credential_ref: Option<String>,
}

/// 保存 MT5 本地桥接配置（仅本地记录，不连接终端、不发起网络请求）。
/// 未接通前行情与交易能力恒为 false，前端不得据此显示可交易。
async fn mt5_config_save(State(st): State<AppState>, Json(req): Json<Mt5ConfigReq>) -> ApiResult {
    let mut cfg = st.mt5_config.lock().unwrap().clone();
    if let Some(enabled) = req.enabled {
        cfg.enabled = enabled;
    }
    if let Some(path) = req.terminal_path {
        cfg.terminal_path = Some(path.trim().to_string()).filter(|s| !s.is_empty());
    }
    if let Some(account) = req.account {
        cfg.account = Some(account.trim().to_string()).filter(|s| !s.is_empty());
    }
    if let Some(cred_ref) = req.encrypted_credential_ref {
        cfg.encrypted_credential_ref = Some(cred_ref.trim().to_string()).filter(|s| !s.is_empty());
    }
    cfg.updated_at = now_secs();
    st.save_mt5_config(&cfg);
    let status = mt5::Mt5BridgeStatus::disconnected(
        cfg.clone(),
        "MT5 本地终端未接通；当前不展示行情，也不提供下单能力。".to_string(),
    );
    ok(json!({
        "connected": false,
        "status": status.state,
        "reason": status.reason,
        "trading_enabled": false,
        "market_available": status.market_available,
        "trading_available": status.trading_available,
        "config": status.config,
    }))
}

/// 本地 PaperBroker 状态：挂单、持仓、成交、平仓事件与汇总 R，供终端右侧面板刷新。
async fn paper_state(State(st): State<AppState>) -> ApiResult {
    let broker = st.paper.lock().unwrap();
    let journal = st.journal.lock().unwrap();
    let realized_net_r: f64 = broker.exits.iter().map(|exit| exit.net_r).sum();
    let last_price = broker.fills.last().map(|fill| fill.price);
    let unrealized_net_r = broker.net_r(last_price);
    ok(json!({
        "broker": &*broker,
        "summary": journal.summary(),
        "position_notional": paper_position_notional(&broker),
        "margin_used": broker.margin_used(),
        "realized_net_r": realized_net_r,
        "unrealized_net_r": unrealized_net_r,
        "last_price": last_price,
        "pending_count": broker.pending_count(),
        "open_qty": broker.open_qty(),
    }))
}

/// 信号复盘账本：返回全部记录与按状态/盈亏分类的摘要。
async fn review_state(State(st): State<AppState>) -> ApiResult {
    let review = st.review.lock().unwrap();
    ok(json!({
        "records": review.records(),
        "summary": review.summary(),
    }))
}

/// 清空复盘账本并删除本地文件（仅离线复盘，不影响模拟持仓与交易日志）。
async fn review_clear(State(st): State<AppState>) -> ApiResult {
    {
        let mut review = st.review.lock().unwrap();
        *review = ReviewJournal::new();
    }
    st.save_review();
    ok(json!({ "ok": true, "summary": ReviewJournal::new().summary() }))
}

/// 启动恢复报告：本地未确认委托数与 fail-closed 状态，供前端展示。
async fn recovery_status(State(st): State<AppState>) -> ApiResult {
    let report = st.recovery.lock().unwrap().clone();
    ok(json!({
        "report": report,
        "fail_closed": report.fail_closed,
        "missing_active_orders": report.missing_active_orders,
    }))
}

/// 按当前幂等记录重新计算恢复报告（对账 / 人工核对后调用），并持久化。
async fn recovery_refresh(State(st): State<AppState>) -> ApiResult {
    let in_flight = st
        .idem
        .lock()
        .unwrap()
        .all_records()
        .iter()
        .filter(|r| r.status == IdemStatus::InFlight)
        .count();
    let report = build_recovery_report(in_flight);
    {
        let mut rec = st.recovery.lock().unwrap();
        *rec = report.clone();
    }
    st.save_recovery();
    ok(json!({ "ok": true, "report": report, "fail_closed": report.fail_closed }))
}

#[derive(Deserialize, Default)]
struct KlinesQ {
    exchange: Option<String>,
    symbol: Option<String>,
    interval: Option<String>,
    limit: Option<u32>,
    /// `futures`（默认，合约）或 `spot`（现货兜底）。
    market: Option<String>,
}

/// 公共 K 线（无需密钥）。上游不可达时返回 502，前端可回退到明确标注的模拟数据。
async fn market_klines(State(st): State<AppState>, Query(q): Query<KlinesQ>) -> ApiResult {
    let ex_s = q.exchange.as_deref().unwrap_or("binance");
    let sym_s = q.symbol.as_deref().unwrap_or("BTC/USDT");
    let interval = q.interval.as_deref().unwrap_or("15m");
    let limit = q.limit.unwrap_or(300).clamp(10, 1000);
    // 本应用只做合约，默认拉合约公共 K 线；显式 market=spot 才走现货。
    let market_kind = match q
        .market
        .as_deref()
        .unwrap_or("futures")
        .to_ascii_lowercase()
        .as_str()
    {
        "spot" | "spot_market" => "spot",
        _ => "futures",
    };

    let symbol = Symbol::parse(sym_s).map_err(|e| bad(e.to_string()))?;
    let exchange_key = ex_s.to_ascii_lowercase();
    let bars = match exchange_key.as_str() {
        "local" | "sim" | "offline" | "demo" => sim::sim_bars(sym_s, interval, limit),
        _ => {
            let exchange = ExchangeId::from_str(&exchange_key)
                .ok_or_else(|| bad(format!("不支持的交易所: {ex_s}")))?;
            let result = if market_kind == "spot" {
                let source = MarketSource::from_id(exchange).map_err(|e| bad(e.to_string()))?;
                source.klines(&symbol, interval, limit).await
            } else {
                let source =
                    FuturesMarketSource::from_id(exchange).map_err(|e| bad(e.to_string()))?;
                source.klines(&symbol, interval, limit).await
            };
            match result {
                Ok(bars) => bars,
                Err(e) => {
                    st.logger.error("market_klines", &e.to_string());
                    return Err((
                        StatusCode::BAD_GATEWAY,
                        Json(
                            json!({ "error": e.to_string(), "source": "live", "market": market_kind }),
                        ),
                    ));
                }
            }
        }
    };
    let source_label = if matches!(exchange_key.as_str(), "local" | "sim" | "offline" | "demo") {
        "sim"
    } else {
        "live"
    };
    if source_label == "sim" {
        if let Some(bar) = bars.last() {
            st.advance_paper_broker(bar);
        }
    }

    ok(json!({
        "exchange": exchange_key,
        "symbol": symbol.ccxt(),
        "interval": interval,
        "source": source_label,
        "market": market_kind,
        "bars": bars,
    }))
}

async fn terminal_page() -> Html<String> {
    let html = Assets::get("terminal.html")
        .map(|c| String::from_utf8_lossy(&c.data).into_owned())
        .unwrap_or_else(|| "<h1>terminal.html 缺失</h1>".into());
    Html(html)
}

/// 内嵌静态资源（图表库等），按扩展名给正确 MIME。
async fn static_asset(Path(path): Path<String>) -> Result<Response, StatusCode> {
    let asset = Assets::get(&path).ok_or(StatusCode::NOT_FOUND)?;
    let ct = if path.ends_with(".js") {
        "application/javascript; charset=utf-8"
    } else if path.ends_with(".css") {
        "text/css; charset=utf-8"
    } else if path.ends_with(".json") {
        "application/json; charset=utf-8"
    } else if path.ends_with(".svg") {
        "image/svg+xml"
    } else {
        "application/octet-stream"
    };
    Response::builder()
        .header("content-type", ct)
        .body(Body::from(asset.data.to_vec()))
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)
}

// ---------- 经验卡 ----------

async fn list_cards(State(st): State<AppState>, Query(q): Query<ListQ>) -> ApiResult {
    let include_archived = q.archived.unwrap_or(false);
    let cards = st.cards.list(q.cycle.as_deref(), include_archived);
    ok(json!({ "cards": cards, "count": cards.len() }))
}

async fn add_card(State(st): State<AppState>, Json(mut card): Json<ExperienceCard>) -> ApiResult {
    if card.card_id.trim().is_empty() {
        card.card_id = format!("card_{}_{}", now_secs(), rand_suffix());
    }
    if card.cycle.trim().is_empty() {
        card.cycle = "未分类".to_string();
    }
    if card.created_time == 0 {
        card.created_time = now_secs();
    }
    st.cards.add(&card).map_err(|e| bad(e.to_string()))?;
    ok(json!({ "ok": true, "card": card }))
}

async fn delete_card(State(st): State<AppState>, Path(id): Path<String>) -> ApiResult {
    let removed = st.cards.delete(&id);
    ok(json!({ "ok": removed, "deleted": removed }))
}

async fn card_note(
    State(st): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<NoteReq>,
) -> ApiResult {
    let found = st.cards.annotate(&id, &req.note);
    if !found {
        return Err(bad("未找到该经验卡"));
    }
    ok(json!({ "ok": true }))
}

async fn card_archive(
    State(st): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<ArchiveReq>,
) -> ApiResult {
    let found = st.cards.set_archived(&id, req.archived);
    if !found {
        return Err(bad("未找到该经验卡"));
    }
    ok(json!({ "ok": true, "archived": req.archived }))
}

async fn cards_clear(State(st): State<AppState>, Json(req): Json<ClearReq>) -> ApiResult {
    let removed = st.cards.clear(req.cycle.as_deref());
    ok(json!({ "ok": true, "removed": removed }))
}

// ---------- 交易日志 ----------

async fn list_trades(State(st): State<AppState>) -> ApiResult {
    let journal = st.journal.lock().unwrap();
    ok(json!({ "trades": journal.records() }))
}

async fn trades_summary(State(st): State<AppState>) -> ApiResult {
    let journal = st.journal.lock().unwrap();
    ok(serde_json::to_value(journal.summary()).unwrap_or_else(|_| json!({})))
}

// ---------- 模式与确认 ----------

async fn get_mode(State(st): State<AppState>) -> ApiResult {
    ok(json!({
        "mode": st.mode.lock().unwrap().as_str(),
        "confirm": st.confirm.lock().unwrap().as_str(),
    }))
}

async fn set_mode(State(st): State<AppState>, Json(req): Json<ModeReq>) -> ApiResult {
    let mode = TradingMode::from_str(&req.mode).ok_or_else(|| bad("未知交易模式"))?;
    if let Some(c) = req.confirm.as_deref() {
        let confirm = LiveConfirm::from_str(c).ok_or_else(|| bad("未知确认级别"))?;
        *st.confirm.lock().unwrap() = confirm;
    }
    *st.mode.lock().unwrap() = mode;
    st.save_settings();
    ok(json!({
        "ok": true,
        "mode": mode.as_str(),
        "confirm": st.confirm.lock().unwrap().as_str(),
    }))
}

// ---------- 下单规则开关 ----------

async fn get_rules(State(st): State<AppState>) -> ApiResult {
    ok(serde_json::to_value(&*st.rules.lock().unwrap()).unwrap_or_else(|_| json!({})))
}

async fn set_rules(State(st): State<AppState>, Json(req): Json<RulePolicy>) -> ApiResult {
    // 基础数值合法性：盈亏比上下限为正且下限<=上限。
    if !(req.rr_min > 0.0) || !(req.rr_max > 0.0) || req.rr_min > req.rr_max {
        return Err(bad("盈亏比区间需满足 0 < 下限 <= 上限"));
    }
    if !(req.min_tp1_atr >= 0.0) {
        return Err(bad("最小 TP1 ATR 倍数不能为负"));
    }
    *st.rules.lock().unwrap() = req.clone();
    st.save_rules();
    ok(json!({ "ok": true, "rules": req }))
}

// ---------- 风控 ----------

#[derive(Deserialize, Default)]
struct RiskReq {
    max_order_notional: Option<f64>,
    max_position_notional: Option<f64>,
    max_daily_loss: Option<f64>,
    enabled: Option<bool>,
    kill_switch: Option<bool>,
}

async fn get_risk(State(st): State<AppState>) -> ApiResult {
    let rm = st.risk.lock().unwrap();
    ok(json!({
        "limits": rm.limits(),
        "enabled": rm.is_enabled(),
        "kill_switch": rm.is_killed(),
    }))
}

async fn set_risk(State(st): State<AppState>, Json(req): Json<RiskReq>) -> ApiResult {
    let mut killed = false;
    {
        let mut rm = st.risk.lock().unwrap();
        let mut limits = rm.limits().clone();
        if let Some(v) = req.max_order_notional {
            if !(v > 0.0) {
                return Err(bad("单笔名义上限必须为正数"));
            }
            limits.max_order_notional = v;
        }
        if let Some(v) = req.max_position_notional {
            if !(v > 0.0) {
                return Err(bad("持仓名义上限必须为正数"));
            }
            limits.max_position_notional = v;
        }
        if let Some(v) = req.max_daily_loss {
            if v < 0.0 {
                return Err(bad("当日最大亏损不能为负"));
            }
            limits.max_daily_loss = v;
        }
        rm.set_limits(limits);
        if let Some(e) = req.enabled {
            rm.set_enabled(e);
        }
        if let Some(k) = req.kill_switch {
            if k {
                rm.kill();
                killed = true;
            } else {
                rm.resume();
            }
        }
    }
    st.save_risk();
    if killed {
        st.notify(
            NotifyLevel::Warn,
            "风控熔断已开启",
            "一键熔断已开启，禁止新开仓；请在风控设置中解除。",
        );
    }
    let rm = st.risk.lock().unwrap();
    ok(json!({
        "ok": true,
        "limits": rm.limits(),
        "enabled": rm.is_enabled(),
        "kill_switch": rm.is_killed(),
    }))
}

// ---------- 通知开关 ----------

#[derive(Deserialize, Default)]
struct NotifyReq {
    enabled: Option<bool>,
}

async fn get_notifications(State(st): State<AppState>) -> ApiResult {
    ok(json!({ "enabled": *st.notify_enabled.lock().unwrap() }))
}

async fn set_notifications(State(st): State<AppState>, Json(req): Json<NotifyReq>) -> ApiResult {
    if let Some(enabled) = req.enabled {
        *st.notify_enabled.lock().unwrap() = enabled;
        st.save_settings();
    }
    ok(json!({ "ok": true, "enabled": *st.notify_enabled.lock().unwrap() }))
}

// ---------- 回测 ----------

#[derive(Deserialize)]
struct BacktestReq {
    path: String,
    qty: Option<f64>,
    fast: Option<usize>,
    slow: Option<usize>,
    /// 单边摩擦成本（基点 bps）：点差、滑点、佣金；默认全 0。
    spread_bps: Option<f64>,
    slippage_bps: Option<f64>,
    commission_bps: Option<f64>,
    /// 成交价滑点模型：`fixed`（固定 bps）/ `impact`（成交量冲击）；缺省 fixed、0 bps。
    slip_mode: Option<String>,
    /// 固定滑点 bps；冲击模型的基础 bps。
    base_bps: Option<f64>,
    /// 冲击模型：冲击系数（bps 每单位参与率）。
    impact_coef: Option<f64>,
    /// 冲击模型：滑点 bps 上限；缺省不限。
    max_bps: Option<f64>,
    /// 单笔最多吃当根成交量的比例（0 = 不限制）。
    participation_rate: Option<f64>,
    /// 单笔最大成交数量（缺省不限）。
    max_fill_qty: Option<f64>,
    /// 资金费率（每周期小数；正 = 多头支付、空头收取；缺省 0 关闭）。
    funding_rate: Option<f64>,
    /// 资金费周期毫秒数（缺省 8 小时；rate = 0 时不产生费用）。
    funding_interval_ms: Option<i64>,
    /// 杠杆倍数；`<= 0` 关闭保证金 / 强平模型（缺省关闭）。
    leverage: Option<f64>,
    /// 维持保证金率（小数）。
    maintenance_rate: Option<f64>,
    /// 保证金模式：`isolated`（逐仓，本轮唯一实现）/ `cross`（预留，不建模）。
    margin_mode: Option<String>,
}

async fn run_backtest(State(st): State<AppState>, Json(req): Json<BacktestReq>) -> ApiResult {
    let bars = CsvBarSource::new(&req.path)
        .load()
        .map_err(|e| bad(format!("读取 CSV 失败: {e}")))?;
    if bars.len() < 25 {
        return Err(bad(format!(
            "K 线不足（当前 {} 根，至少约 25 根）",
            bars.len()
        )));
    }

    let costs = ExecutionCosts::new(
        req.spread_bps.unwrap_or(0.0),
        req.slippage_bps.unwrap_or(0.0),
        req.commission_bps.unwrap_or(0.0),
    );
    let slippage = match req.slip_mode.as_deref() {
        Some("impact") => SlippageModel::VolumeImpact {
            base_bps: req.base_bps.unwrap_or(0.0),
            impact_coef: req.impact_coef.unwrap_or(0.0),
            max_bps: req.max_bps.filter(|v| *v > 0.0).unwrap_or(f64::INFINITY),
        },
        _ => SlippageModel::Fixed {
            bps: req.base_bps.unwrap_or(0.0),
        },
    };
    let funding = FundingConfig {
        rate_per_interval: req.funding_rate.unwrap_or(0.0),
        interval_ms: req.funding_interval_ms.unwrap_or(8 * 3600 * 1000),
    };
    let margin = MarginConfig {
        leverage: req.leverage.unwrap_or(0.0),
        maintenance_rate: req.maintenance_rate.unwrap_or(0.0),
        mode: match req.margin_mode.as_deref() {
            Some("cross") => MarginMode::Cross,
            _ => MarginMode::Isolated,
        },
    };
    let cfg = EngineConfig {
        qty: req.qty.unwrap_or(0.1),
        fast: req.fast.unwrap_or(9),
        slow: req.slow.unwrap_or(21),
        costs,
        slippage,
        participation_rate: req.participation_rate.unwrap_or(0.0),
        max_fill_qty: req.max_fill_qty,
        funding,
        margin,
        ..EngineConfig::default()
    };
    let result = BacktestRunner::new(cfg).run(&bars);

    // 并入持久化交易日志（重新分配订单号，避免与既有记录冲突）。
    let mut journal = st.journal.lock().unwrap();
    let base_id = journal
        .records()
        .iter()
        .map(|r| r.order_id)
        .max()
        .unwrap_or(0)
        + 1;
    for (idx, mut rec) in result.records.clone().into_iter().enumerate() {
        rec.order_id = base_id + idx as u64;
        journal.open(rec);
    }
    drop(journal);
    st.save_journal();

    // 自动沉淀经验卡（可在"经验卡"页查看/备注/删除）。
    let mut cards_added = 0usize;
    for card in &result.cards {
        if st.cards.add(card).is_ok() {
            cards_added += 1;
        }
    }

    ok(json!({
        "ok": true,
        "bars": result.bars,
        "signals": result.signals,
        "closed": result.closed,
        "win_rate": result.win_rate,
        "total_net_r": result.total_net_r,
        "performance": result.performance,
        "cards_added": cards_added,
        "records": result.records,
        "funding_cost": result.funding_cost,
        "liquidation_count": result.liquidation_count,
        "margin_warning": result.margin_warning,
    }))
}

// ---------- 实时模拟盘（公共行情轮询，仅纸面成交） ----------

async fn live_start(State(st): State<AppState>, Json(req): Json<LiveStartReq>) -> ApiResult {
    match st.live.start(st.clone(), req) {
        Ok(status) => ok(json!({ "ok": true, "status": status })),
        Err(e) => Err(bad(e)),
    }
}

async fn live_stop(State(st): State<AppState>) -> ApiResult {
    let status = st.live.stop().await;
    ok(json!({ "ok": true, "status": status }))
}

async fn live_status(State(st): State<AppState>) -> ApiResult {
    ok(json!({ "status": st.live.status() }))
}

/// 实时模拟会话可选行情源：本地离线模拟 + 已适配的合约公共行情（只读、无需 Key）。
///
/// 远程源是否可用以 `FuturesMarketSource::from_id` 为准，避免前端列出后端不支持的交易所；
/// 未适配（bybit/huobi 等）不出现，用户选不到必然失败的选项。
fn supported_live_sources() -> Vec<serde_json::Value> {
    let mut sources = vec![json!({
        "id": "local",
        "label": "离线模拟（确定性 K 线，不联网）",
        "kind": "sim",
        "requires_key": false,
    })];
    for id in [ExchangeId::Binance, ExchangeId::Gate, ExchangeId::Okx] {
        if FuturesMarketSource::from_id(id).is_ok() {
            sources.push(json!({
                "id": id.as_str(),
                "label": format!("{} 永续公共行情（只读，无需 Key）", id.as_str().to_uppercase()),
                "kind": "futures_public",
                "requires_key": false,
            }));
        }
    }
    sources
}

async fn live_sources(State(_st): State<AppState>) -> ApiResult {
    ok(json!({ "sources": supported_live_sources() }))
}

#[cfg(test)]
mod live_sources_tests {
    use super::supported_live_sources;

    #[test]
    fn lists_local_and_supported_futures_sources() {
        let sources = supported_live_sources();
        let ids: Vec<&str> = sources
            .iter()
            .map(|s| s["id"].as_str().unwrap_or(""))
            .collect();
        assert!(ids.contains(&"local"));
        assert!(ids.contains(&"binance"));
        assert!(ids.contains(&"gate"));
        assert!(ids.contains(&"okx"));
        // 未适配合约公共行情的交易所不得出现在可选列表。
        assert!(!ids.contains(&"bybit"));
        assert!(!ids.contains(&"huobi"));
        for s in &sources {
            assert_eq!(s["requires_key"].as_bool(), Some(false));
        }
    }
}

// ---------- AI 看盘决策（只读分析，不下单） ----------

#[derive(Deserialize)]
struct AiDecideReq {
    path: String,
    symbol: Option<String>,
    cycle: Option<String>,
    lookback: Option<usize>,
}

fn format_bars(bars: &[set_core::model::Bar]) -> String {
    let mut s = String::new();
    for b in bars {
        s.push_str(&format!(
            "{},{},{},{},{},{}\n",
            b.time, b.open, b.high, b.low, b.close, b.volume
        ));
    }
    s
}

async fn ai_decide(State(st): State<AppState>, Json(req): Json<AiDecideReq>) -> ApiResult {
    let bars = CsvBarSource::new(&req.path)
        .load()
        .map_err(|e| bad(format!("读取 CSV 失败: {e}")))?;
    if bars.len() < 25 {
        return Err(bad(format!(
            "K 线不足（当前 {} 根，至少约 25 根）",
            bars.len()
        )));
    }

    let lookback = req.lookback.unwrap_or(60).clamp(10, 500);
    let recent: Vec<_> = bars[bars.len().saturating_sub(lookback)..].to_vec();
    let symbol = req.symbol.unwrap_or_else(|| "BTCUSDT".to_string());
    let cycle = req.cycle.unwrap_or_else(|| "15m".to_string());

    run_ai_analysis(&st, &symbol, &cycle, &recent, "manual").await
}

#[derive(Deserialize)]
struct AnalyzeBar {
    time: i64,
    open: f64,
    high: f64,
    low: f64,
    close: f64,
    volume: Option<f64>,
}

#[derive(Deserialize)]
struct AnalyzeReq {
    symbol: Option<String>,
    interval: Option<String>,
    bars: Vec<AnalyzeBar>,
    lookback: Option<usize>,
}

/// 图表终端直接提交当前 K 线进行 AI 分析（不落 CSV）。
async fn ai_analyze(State(st): State<AppState>, Json(req): Json<AnalyzeReq>) -> ApiResult {
    let bars: Vec<set_core::model::Bar> = req
        .bars
        .into_iter()
        .map(|b| set_core::model::Bar {
            time: b.time,
            open: b.open,
            high: b.high,
            low: b.low,
            close: b.close,
            volume: b.volume.unwrap_or(0.0),
        })
        .collect();
    if bars.len() < 25 {
        return Err(bad(format!(
            "K 线不足（当前 {} 根，至少约 25 根）",
            bars.len()
        )));
    }
    let lookback = req.lookback.unwrap_or(100).clamp(10, 500);
    let recent: Vec<_> = bars[bars.len().saturating_sub(lookback)..].to_vec();
    let symbol = req.symbol.unwrap_or_else(|| "BTCUSDT".to_string());
    let cycle = req.interval.unwrap_or_else(|| "15m".to_string());
    run_ai_analysis(&st, &symbol, &cycle, &recent, "chart").await
}

/// 调用模型、解析决策、写入历史并返回结果（CSV / 图表 / 实时共用）。
async fn run_ai_analysis(
    st: &AppState,
    symbol: &str,
    cycle: &str,
    recent: &[set_core::model::Bar],
    source: &str,
) -> ApiResult {
    // 检索该周期未归档经验卡（最多 20 张，提示词内部再截断）。
    let cards = st.cards.list(Some(cycle), false);
    let prompt = user_prompt(symbol, cycle, &format_bars(recent), &cards);

    let client = st.ai_client();
    let model = client.config().model.clone();
    let completion = client
        .chat(
            vec![
                ChatMessage::system(system_prompt()),
                ChatMessage::user(prompt),
            ],
            true,
        )
        .await
        .map_err(|e| bad(format!("AI 调用失败: {e}")))?;

    let decision = parse_ai_decision(&completion.content).map_err(|e| {
        bad(format!(
            "AI 返回无法解析: {e}；原始内容: {}",
            completion.content.chars().take(300).collect::<String>()
        ))
    })?;

    st.append_ai_decision(AiDecisionRecord {
        ts: now_secs(),
        source: source.to_string(),
        symbol: symbol.to_string(),
        interval: cycle.to_string(),
        model: model.clone(),
        action: decision.action.clone(),
        side: decision.side.clone(),
        entry: decision.entry,
        sl: decision.sl,
        tp1: decision.tp1,
        tp2: decision.tp2,
        reason: decision.reason.clone(),
        confidence: decision.confidence,
        raw_excerpt: completion.content.chars().take(500).collect(),
    });

    ok(json!({
        "ok": true,
        "model": model,
        "bars_used": recent.len(),
        "cards_used": cards.len().min(20),
        "decision": decision,
        "raw": completion.content,
        "note": "仅为 AI 分析与价位建议，不会自动下单；可在手动下单页核对后提交模拟单。",
    }))
}

#[derive(Deserialize, Default)]
struct AiConfigReq {
    base_url: Option<String>,
    model: Option<String>,
    /// 留空表示不修改已有密钥；填写则覆盖。
    api_key: Option<String>,
}

/// 读取 AI 配置（密钥脱敏，不返回明文）。
async fn ai_config_get(State(st): State<AppState>) -> ApiResult {
    let cfg = st.ai_config.lock().unwrap().clone();
    let env_key = std::env::var("AI_API_KEY")
        .or_else(|_| std::env::var("CC_KEY"))
        .unwrap_or_default();
    let source = if !cfg.api_key.is_empty() {
        "saved"
    } else if !env_key.is_empty() {
        "env"
    } else {
        "none"
    };
    let key = if !cfg.api_key.is_empty() {
        cfg.api_key.clone()
    } else {
        env_key
    };
    ok(json!({
        "base_url": if !cfg.base_url.is_empty() { cfg.base_url } else { "https://api.openai.com/v1".to_string() },
        "model": if !cfg.model.is_empty() { cfg.model } else { "gpt-4o-mini".to_string() },
        "has_key": !key.is_empty(),
        "key_masked": set_decision::mask_secret(&key),
        "source": source,
        "updated_at": cfg.updated_at,
    }))
}

/// 保存 AI 配置到本机数据目录。
async fn ai_config_save(State(st): State<AppState>, Json(req): Json<AiConfigReq>) -> ApiResult {
    let mut cfg = st.ai_config.lock().unwrap().clone();
    if let Some(v) = req.base_url {
        let v = v.trim().to_string();
        if !v.is_empty() {
            cfg.base_url = v;
        }
    }
    if let Some(v) = req.model {
        let v = v.trim().to_string();
        if !v.is_empty() {
            cfg.model = v;
        }
    }
    if let Some(k) = req.api_key {
        let k = k.trim().to_string();
        if !k.is_empty() {
            cfg.api_key = k;
        }
    }
    cfg.updated_at = now_secs();
    st.save_ai_config(&cfg);
    *st.ai_config.lock().unwrap() = cfg.clone();
    ok(json!({
        "ok": true,
        "base_url": cfg.base_url,
        "model": cfg.model,
        "has_key": !cfg.api_key.is_empty(),
        "key_masked": set_decision::mask_secret(&cfg.api_key),
    }))
}

#[derive(Deserialize, Default)]
struct AiHistoryQ {
    limit: Option<usize>,
}

/// AI 决策历史（最新在前）。
async fn ai_history(State(st): State<AppState>, Query(q): Query<AiHistoryQ>) -> ApiResult {
    let limit = q.limit.unwrap_or(100).clamp(1, 500);
    let hist = st.ai_history.lock().unwrap();
    let mut items: Vec<_> = hist.iter().rev().take(limit).cloned().collect();
    // 不回传完整原始返回，仅保留摘要，减少前端体积。
    for r in &mut items {
        r.raw_excerpt = r.raw_excerpt.chars().take(200).collect();
    }
    ok(json!({ "items": items, "total": hist.len() }))
}

async fn ai_history_clear(State(st): State<AppState>) -> ApiResult {
    st.clear_ai_history();
    ok(json!({ "ok": true }))
}

// ---------- 手动下单（仅记录模拟交易） ----------

/// 订单草稿预览：纯本地校验，不触网、不含凭据、不提交订单。
/// 返回草稿、估算名义价值与交易所能力；真实下单仍需凭据、人工确认、风控与幂等。
async fn order_preview(Json(req): Json<OrderPreviewReq>) -> ApiResult {
    let side = match req.side.to_ascii_lowercase().as_str() {
        "buy" | "long" => "BUY",
        "sell" | "short" => "SELL",
        other => return Err(bad(format!("非法方向: {other}（仅支持 BUY/SELL）"))),
    };
    let signal_req = req.signal.unwrap_or_default();
    let meta = SignalMetaDraft {
        source: signal_req.source.unwrap_or_else(|| "manual".to_string()),
        model: signal_req.model,
        confidence: signal_req.confidence,
        reason: signal_req.reason.unwrap_or_default(),
        created_at: signal_req.created_at.unwrap_or_else(now_secs),
        expires_at: signal_req.expires_at,
    };
    let draft = make_draft(
        req.exchange.trim(),
        req.symbol.trim(),
        side,
        req.qty,
        req.price,
        req.reduce_only.unwrap_or(false),
        req.client_order_id
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()),
        meta,
    )
    .map_err(|e| bad(e.to_string()))?;
    let estimated_notional = draft.price.map(|p| p * draft.qty);
    let caps = capabilities(&draft.exchange);
    ok(json!({
        "draft": draft,
        "estimated_notional": estimated_notional,
        "place_order_supported": caps.place_order,
        "capabilities": caps,
        "note": "草稿仅用于本地预览，不发送网络请求；真实下单需凭据、人工确认、风控与幂等校验。",
    }))
}

async fn manual_order(State(st): State<AppState>, Json(req): Json<ManualOrderReq>) -> ApiResult {
    if req.symbol.trim().is_empty() {
        return Err(bad("交易对不能为空"));
    }
    let side = match req.side.to_ascii_lowercase().as_str() {
        "long" | "buy" | "多" => Side::Long,
        "short" | "sell" | "空" => Side::Short,
        _ => return Err(bad("方向必须是 long/short")),
    };
    let kind = match req
        .kind
        .as_deref()
        .unwrap_or("limit")
        .to_ascii_lowercase()
        .as_str()
    {
        "market" => OrderKind::Market,
        "stop" => OrderKind::Stop,
        _ => OrderKind::Limit,
    };
    if !(req.qty > 0.0) || !(req.entry > 0.0) {
        return Err(bad("数量与入场价必须为正数"));
    }
    if let Some(sl) = req.sl {
        if !(sl > 0.0) {
            return Err(bad("止损价必须为正数"));
        }
    }
    for (name, v) in [("tp1", req.tp1), ("tp2", req.tp2)] {
        if let Some(v) = v {
            if !(v > 0.0) {
                return Err(bad(format!("{name} 必须为正数")));
            }
        }
    }

    // 仅做方向性提示，不强制阻断（用户要求少限制）。
    let mut warnings: Vec<String> = Vec::new();
    if let (Some(sl), Some(tp1)) = (req.sl, req.tp1) {
        match side {
            Side::Long if sl >= req.entry => warnings.push("多头止损通常低于入场价".to_string()),
            Side::Long if tp1 <= req.entry => warnings.push("多头 TP1 通常高于入场价".to_string()),
            Side::Short if sl <= req.entry => warnings.push("空头止损通常高于入场价".to_string()),
            Side::Short if tp1 >= req.entry => warnings.push("空头 TP1 通常低于入场价".to_string()),
            _ => {}
        }
    }

    // 幂等去重：同一 client_order_id 在 120s 内的重复提交直接返回首笔结果，不再写日志。
    let cid = req
        .client_order_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    if let Some(cid) = &cid {
        let now = now_secs();
        let mut map = order_idem().lock().unwrap();
        map.retain(|_, (_, ts)| now - *ts < 120);
        if let Some((oid, _)) = map.get(cid) {
            let journal = st.journal.lock().unwrap();
            let existing = journal
                .records()
                .iter()
                .rev()
                .find(|r| r.order_id == *oid)
                .cloned();
            return ok(json!({
                "ok": true,
                "duplicate": true,
                "record": existing,
                "note": "检测到重复提交（相同 client_order_id），已幂等拦截，未重复记录。",
            }));
        }
    }

    // 风控前置校验：熔断始终生效；名义/持仓/当日亏损限额可在设置中开关。
    let now = now_secs();
    let symbol = req.symbol.trim().to_string();
    let order_notional = req.qty * req.entry;

    // 先登记复盘记录，风控拒绝时可在复盘账本看到拒绝原因。
    let review_id = {
        let mut review = st.review.lock().unwrap();
        review.record(NewSignal {
            source: "manual".to_string(),
            model: None,
            symbol: symbol.clone(),
            side,
            entry: Some(req.entry),
            stop_loss: req.sl,
            take_profit_1: req.tp1,
            take_profit_2: req.tp2,
            quantity: Some(req.qty),
            confidence: None,
            reason: "手动模拟下单".to_string(),
            created_at: now,
            expires_at: None,
        })
    };

    let account = {
        let journal = st.journal.lock().unwrap();
        let mut account = journal.account_snapshot(now);
        let broker = st.paper.lock().unwrap();
        account.position_notional += paper_position_notional(&broker);
        account
    };
    if let Err(e) = st.risk.lock().unwrap().approve(order_notional, &account) {
        let rejection = e.rejection();
        {
            let mut review = st.review.lock().unwrap();
            review.reject(review_id, "risk", rejection.message.clone());
        }
        st.save_review();
        st.logger.rejected(
            "risk",
            &[
                ("symbol", symbol.clone()),
                ("order_notional", order_notional.to_string()),
            ],
        );
        st.notify(NotifyLevel::Error, "风控拦截", rejection.message);
        return Err((
            StatusCode::from_u16(rejection.status).unwrap_or(StatusCode::FORBIDDEN),
            Json(json!({
                "ok": false,
                "risk_blocked": true,
                "error": rejection.message,
                "risk_error": format!("{e:?}"),
                "order_notional": order_notional,
                "position_notional": account.position_notional,
                "realized_pnl_today": account.realized_pnl_today,
            })),
        ));
    }
    {
        let mut review = st.review.lock().unwrap();
        review.accept(review_id);
    }
    st.save_review();
    let order = Order::new(
        0,
        symbol.clone(),
        side,
        kind,
        req.qty,
        Some(req.entry),
        req.sl,
        req.tp1,
        req.tp2,
        now,
    );
    let order_id = {
        let mut broker = st.paper.lock().unwrap();
        if broker.has_position() {
            {
                let mut review = st.review.lock().unwrap();
                review.reject(
                    review_id,
                    "position",
                    "本地模拟已有持仓，请先平仓后再开新仓",
                );
            }
            st.save_review();
            return Err(bad("本地模拟已有持仓，请先平仓后再开新仓"));
        }
        broker.submit(order)
    };
    {
        let mut review = st.review.lock().unwrap();
        review.bind_order(review_id, order_id);
    }
    st.save_review();

    let bar = Bar::new(
        now,
        req.entry,
        req.entry,
        req.entry,
        req.entry,
        (req.qty * 10.0).max(1.0),
    );
    let fill: Option<Fill> = {
        let mut broker = st.paper.lock().unwrap();
        broker.on_bar(&bar);
        broker
            .fills
            .iter()
            .rev()
            .find(|fill| fill.order_id == order_id)
            .cloned()
    };
    if let Some(fill) = &fill {
        {
            let mut review = st.review.lock().unwrap();
            review.fill(review_id, order_id, fill.time);
        }
        st.save_review();
    }
    // 提交/成交后立即落盘，重启后恢复挂单与持仓。
    st.save_paper();

    let record = match fill.clone() {
        Some(fill) => {
            let rec = TradeRecord::open(
                order_id,
                symbol.clone(),
                side,
                fill.price,
                req.sl.unwrap_or(0.0),
                req.tp1.unwrap_or(0.0),
                req.tp2.unwrap_or(0.0),
                req.qty,
                fill.time,
            );
            {
                let mut journal = st.journal.lock().unwrap();
                journal.open(rec.clone());
            }
            st.save_journal();
            Some(rec)
        }
        None => None,
    };
    let status = if record.is_some() {
        "filled"
    } else {
        "pending"
    };
    st.logger
        .order_status(&order_id.to_string(), status, &symbol);

    if let Some(cid) = cid {
        order_idem().lock().unwrap().insert(cid, (order_id, now));
    }

    ok(json!({
        "ok": true,
        "record": record,
        "order": { "id": order_id, "kind": kind.as_str(), "status": status },
        "fill": fill,
        "duplicate": false,
        "warnings": warnings,
        "status": status,
        "note": "本地 PaperBroker 模拟撮合；不向交易所发送真实订单。",
        "kind": kind.as_str(),
    }))
}

#[derive(Deserialize, Default)]
struct AmendTradeReq {
    /// 止损价；None 表示不修改，Some(0.0) 表示清除。
    sl: Option<f64>,
    tp1: Option<f64>,
    tp2: Option<f64>,
}

#[derive(Deserialize, Default)]
struct CloseTradeReq {
    /// 出场价；缺省时尝试取实时模拟最新价，仍无则报错。
    exit_price: Option<f64>,
    outcome: Option<String>,
}

/// 修改未平仓模拟订单的止损/止盈（拖拽改单的后端落点）。
async fn amend_trade(
    State(st): State<AppState>,
    Path(id): Path<u64>,
    Json(req): Json<AmendTradeReq>,
) -> ApiResult {
    let mut journal = st.journal.lock().unwrap();
    match journal.amend_levels(id, req.sl, req.tp1, req.tp2) {
        Ok(rec) => {
            let rec = rec.clone();
            drop(journal);
            st.save_journal();
            ok(json!({ "ok": true, "record": rec }))
        }
        Err(e) => Err(match e {
            AmendError::NotFound => (
                StatusCode::NOT_FOUND,
                Json(json!({ "error": "未找到该订单" })),
            ),
            AmendError::AlreadyClosed => (
                StatusCode::CONFLICT,
                Json(json!({ "error": "该订单已平仓，不能修改止损/止盈" })),
            ),
            AmendError::InvalidPrice => bad("止损/止盈价不能为负"),
        }),
    }
}

/// 手动平仓（本地模拟）：优先让 PaperBroker 按出场价成交，再把平仓 R 同步到交易日志。
async fn close_trade(
    State(st): State<AppState>,
    Path(id): Path<u64>,
    Json(req): Json<CloseTradeReq>,
) -> ApiResult {
    let exit = match req.exit_price {
        Some(p) if p > 0.0 => p,
        _ => st.live.status().last_price.unwrap_or(0.0),
    };
    if !(exit > 0.0) {
        return Err(bad("请提供 exit_price，或先启动实时模拟以取最新价"));
    }
    let outcome = req.outcome.unwrap_or_else(|| "手动平仓".to_string());
    let now = now_secs();

    let (broker_fill, broker_exit) = {
        let mut broker = st.paper.lock().unwrap();
        match broker.position.as_ref() {
            Some(pos) if pos.order_id == id => {
                let fill = broker.force_close(exit, now);
                let exit_record = broker
                    .exits
                    .last()
                    .filter(|record| record.order_id == id)
                    .cloned();
                (fill, exit_record)
            }
            _ => (None, None),
        }
    };
    // 手动平仓后落盘，重启后持仓/成交/平仓记录不丢。
    st.save_paper();

    if broker_fill.is_some() {
        let net_r = broker_exit
            .as_ref()
            .map(|record| record.net_r)
            .unwrap_or(0.0);
        {
            let mut journal = st.journal.lock().unwrap();
            journal.close(id, exit, now, outcome.clone(), net_r);
        }
        st.save_journal();
        {
            let rid = st
                .review
                .lock()
                .unwrap()
                .find_by_order_id(id)
                .map(|record| record.id);
            if let Some(rid) = rid {
                let mut review = st.review.lock().unwrap();
                review.close(rid, exit, now, outcome.clone(), net_r);
            }
        }
        st.save_review();
        let record = st
            .journal
            .lock()
            .unwrap()
            .records()
            .iter()
            .find(|record| record.order_id == id)
            .cloned();
        return ok(json!({
            "ok": true,
            "record": record,
            "fill": broker_fill,
            "exit": broker_exit,
            "note": "PaperBroker 已按出场价平仓；净 R 已扣本地模拟成本。",
        }));
    }

    let mut journal = st.journal.lock().unwrap();
    match journal.close_manual(id, exit, now, outcome.clone()) {
        Ok(rec) => {
            let net_r = rec.net_r.unwrap_or(0.0);
            let rec = rec.clone();
            drop(journal);
            st.save_journal();
            {
                let rid = st
                    .review
                    .lock()
                    .unwrap()
                    .find_by_order_id(id)
                    .map(|record| record.id);
                if let Some(rid) = rid {
                    let mut review = st.review.lock().unwrap();
                    review.close(rid, exit, now, outcome, net_r);
                }
            }
            st.save_review();
            ok(json!({
                "ok": true,
                "record": rec,
                "note": "已按出场价手动平仓；无对应 PaperBroker 持仓，净 R 按初始止损风险还原。",
            }))
        }
        Err(e) => Err(match e {
            CloseError::NotFound => (
                StatusCode::NOT_FOUND,
                Json(json!({ "error": "未找到该订单" })),
            ),
            CloseError::AlreadyClosed => (
                StatusCode::CONFLICT,
                Json(json!({ "error": "该订单已平仓" })),
            ),
            CloseError::InvalidPrice => bad("出场价必须为正数"),
        }),
    }
}

/* ---------- 账户凭据与只读余额 ---------- */

#[derive(Deserialize, Default)]
struct CredSaveReq {
    exchange: String,
    /// 留空表示不修改原 Key。
    api_key: Option<String>,
    /// 留空表示不修改原 Secret。
    api_secret: Option<String>,
    /// OKX API Passphrase；留空表示不修改原值。
    passphrase: Option<String>,
    /// 是否允许真实下单/撤单；默认 false（只读）。
    allow_trading: Option<bool>,
}

fn supported_exchange(ex: &str) -> bool {
    matches!(ex, "binance" | "gate" | "okx")
}

/// 列出已配置交易所（仅掩码）。
async fn account_credentials_list(State(st): State<AppState>) -> ApiResult {
    let store = st.credentials.lock().unwrap();
    let creds: Vec<CredMask> = store.list_masked();
    ok(json!({ "credentials": creds }))
}

/// 新增/更新凭据（加密落盘）。
async fn account_credentials_save(
    State(st): State<AppState>,
    Json(req): Json<CredSaveReq>,
) -> ApiResult {
    let ex = req.exchange.trim().to_ascii_lowercase();
    if !supported_exchange(&ex) {
        return Err(bad("仅支持 binance / gate / okx"));
    }
    let api_key = req.api_key.unwrap_or_default().trim().to_string();
    let api_secret = req.api_secret.unwrap_or_default();
    let passphrase = req.passphrase.unwrap_or_default();
    let mut store = st.credentials.lock().unwrap();
    let existing = store.get(&ex);
    let allow_trading = req
        .allow_trading
        .unwrap_or_else(|| existing.as_ref().map(|c| c.allow_trading).unwrap_or(false));
    // Key 与 Secret 留空时保留原值；首次配置必须提供 Key。
    let final_key = if api_key.is_empty() {
        existing
            .as_ref()
            .map(|c| c.api_key.clone())
            .unwrap_or_default()
    } else {
        api_key
    };
    if final_key.is_empty() {
        return Err(bad("API Key 不能为空（首次配置需填写）"));
    }
    store.upsert(&ex, &final_key, &api_secret, &passphrase, allow_trading);
    if let Err(e) = store.save() {
        st.logger.error("credentials_save", &e.to_string());
        return Err(bad(format!("凭据加密保存失败：{e}")));
    }
    st.logger.log(
        logging::LogLevel::Info,
        "credentials_saved",
        &[
            ("exchange", ex.clone()),
            ("allow_trading", allow_trading.to_string()),
        ],
    );
    let creds = store.list_masked();
    ok(json!({ "ok": true, "credentials": creds }))
}

/// 删除某交易所凭据。
async fn account_credentials_delete(
    State(st): State<AppState>,
    Path(exchange): Path<String>,
) -> ApiResult {
    let ex = exchange.trim().to_ascii_lowercase();
    let mut store = st.credentials.lock().unwrap();
    store.remove(&ex);
    store
        .save()
        .map_err(|e| bad(format!("凭据删除后保存失败：{e}")))?;
    ok(json!({ "ok": true, "credentials": store.list_masked() }))
}

fn rand_suffix() -> u64 {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut h = DefaultHasher::new();
    std::time::SystemTime::now().hash(&mut h);
    h.finish() % 1_000_000
}

/// 生成交易所安全的客户端订单号：Binance `set-<secs>-<rand>`；Gate 需 `t-` 前缀；
/// OKX 仅字母数字、长度 ≤ 32，不能以 `-` 开头，因此不带连字符。
fn gen_client_order_id(ex: &str) -> String {
    let secs = now_secs();
    let rand = rand_suffix();
    match ex {
        "gate" => format!("t-set-{secs}-{rand}"),
        "okx" => format!("set{secs}{rand}"),
        _ => format!("set-{secs}-{rand}"),
    }
}

#[derive(Deserialize, Default)]
struct FuturesQ {
    exchange: Option<String>,
}

#[derive(Deserialize, Default)]
struct FuturesHistoryQ {
    exchange: Option<String>,
    /// `orders`（历史委托，缺省）或 `trades`（历史成交）。
    kind: Option<String>,
    symbol: String,
    limit: Option<u32>,
    /// 区间开始（UTC 毫秒或 `YYYY-MM-DDTHH:MM[:SS]` datetime-local）。
    start: Option<String>,
    /// 区间结束（口径同 `start`，闭区间）。
    end: Option<String>,
    /// 不透明分页游标；续页时原样回传。
    cursor: Option<String>,
}

#[derive(Deserialize)]
struct FuturesCancelReq {
    exchange: String,
    symbol: String,
    order_id: String,
}

/// 把合约私有接口错误映射为 HTTP 状态，口径与旧公共账户接口一致：
/// Auth → 401，限流 → 429，其余 → 502。常见 Binance 错误码翻译成中文。
fn translate_api(code: i64, msg: &str) -> String {
    match code {
        // -4046：保证金模式切换被拒；-4048：持仓模式切换被拒（有持仓/挂单）。
        -4046 | -4048 => "当前有持仓或挂单，无法切换保证金/持仓模式，请先平仓或撤单".to_string(),
        _ => msg.to_string(),
    }
}

fn map_futures_err(e: ExchangeError, ex: &str) -> (StatusCode, Json<Value>) {
    let code = match e {
        ExchangeError::Auth(_) => StatusCode::UNAUTHORIZED,
        ExchangeError::RateLimited => StatusCode::TOO_MANY_REQUESTS,
        _ => StatusCode::BAD_GATEWAY,
    };
    let body = match e {
        ExchangeError::Api { code, ref msg } => json!({
            "error": translate_api(code, msg),
            "exchange": ex,
            "code": code,
        }),
        ref other => json!({ "error": other.to_string(), "exchange": ex }),
    };
    (code, Json(body))
}

/// 合约客户端工厂：按交易所分发到 Binance / Gate；其它交易所返回中文不支持。
enum FutClient {
    Binance(BinanceFutures),
    Gate(GateFutures),
    Okx(OkxFutures),
}

/// 只读挂单拉取闭包（接缝类型，避免字段类型过于复杂）。
type PullOrdersFn = Arc<
    dyn Fn() -> Pin<Box<dyn Future<Output = Result<Vec<FuturesOrder>, ExchangeError>> + Send>>
        + Send
        + Sync,
>;
/// 只读持仓拉取闭包（接缝类型，避免字段类型过于复杂）。
type PullPositionsFn = Arc<
    dyn Fn() -> Pin<Box<dyn Future<Output = Result<Vec<PositionRisk>, ExchangeError>> + Send>>
        + Send
        + Sync,
>;

/// 只读拉取接缝：生产由 [`FutClient`] 提供；测试可注入预设置结果。
///
/// 不改动 `FuturesTrading` trait 签名，也不引入第三方 mock 框架；闭包返回的 future
/// 仅承载挂单 / 持仓两类只读查询。
pub struct ReconcileSource {
    pub pull_orders: PullOrdersFn,
    pub pull_positions: PullPositionsFn,
}

impl FutClient {
    /// 由真实客户端构造只读对账接缝。
    fn reconcile_source(client: Arc<Self>) -> ReconcileSource {
        let c1 = client.clone();
        let c2 = client;
        ReconcileSource {
            pull_orders: Arc::new(move || {
                let c = c1.clone();
                Box::pin(async move { c.open_orders().await })
            }),
            pull_positions: Arc::new(move || {
                let c = c2.clone();
                Box::pin(async move { c.positions().await })
            }),
        }
    }

    fn build(
        ex: &str,
        cred: &StoredCred,
        allow_trading: bool,
    ) -> Result<Self, (StatusCode, Json<Value>)> {
        match ex {
            "binance" => Ok(Self::Binance(BinanceFutures::new(PrivateConfig {
                api_key: cred.api_key.clone(),
                secret: cred.api_secret.clone(),
                passphrase: String::new(),
                base_url: set_exchange::futures::DEFAULT_BASE.to_string(),
                recv_window_ms: 5000,
                allow_trading,
            }))),
            "gate" => Ok(Self::Gate(GateFutures::new(PrivateConfig {
                api_key: cred.api_key.clone(),
                secret: cred.api_secret.clone(),
                passphrase: String::new(),
                base_url: set_exchange::gate_futures::DEFAULT_BASE.to_string(),
                recv_window_ms: 5000,
                allow_trading,
            }))),
            "okx" => {
                if cred.passphrase.trim().is_empty() {
                    return Err((
                        StatusCode::CONFLICT,
                        Json(json!({
                            "error": "OKX 需要配置 API Passphrase（与 Key/Secret 一并保存）",
                            "exchange": "okx",
                        })),
                    ));
                }
                let cfg = PrivateConfig {
                    api_key: cred.api_key.clone(),
                    secret: cred.api_secret.clone(),
                    passphrase: cred.passphrase.clone(),
                    base_url: set_exchange::okx_futures::DEFAULT_BASE.to_string(),
                    recv_window_ms: 5000,
                    allow_trading,
                };
                Ok(Self::Okx(
                    OkxFutures::new(cfg).map_err(|e| map_futures_err(e, "okx"))?,
                ))
            }
            other => Err(bad(format!("{other} 合约暂不支持"))),
        }
    }

    async fn futures_account(&self) -> Result<FuturesAccount, ExchangeError> {
        match self {
            Self::Binance(c) => c.futures_account().await,
            Self::Gate(c) => c.futures_account().await,
            Self::Okx(c) => c.futures_account().await,
        }
    }

    async fn positions(&self) -> Result<Vec<PositionRisk>, ExchangeError> {
        match self {
            Self::Binance(c) => c.positions().await,
            Self::Gate(c) => c.positions().await,
            Self::Okx(c) => c.positions().await,
        }
    }

    async fn open_orders(&self) -> Result<Vec<FuturesOrder>, ExchangeError> {
        match self {
            Self::Binance(c) => c.open_orders().await,
            Self::Gate(c) => c.open_orders().await,
            Self::Okx(c) => c.open_orders().await,
        }
    }

    async fn order_history_page(
        &self,
        query: &HistoryQuery,
    ) -> Result<HistoryPage<FuturesOrder>, ExchangeError> {
        match self {
            Self::Binance(c) => c.order_history_page(query).await,
            Self::Gate(c) => c.order_history_page(query).await,
            Self::Okx(c) => c.order_history_page(query).await,
        }
    }

    async fn trade_history_page(
        &self,
        query: &HistoryQuery,
    ) -> Result<HistoryPage<FuturesTrade>, ExchangeError> {
        match self {
            Self::Binance(c) => c.trade_history_page(query).await,
            Self::Gate(c) => c.trade_history_page(query).await,
            Self::Okx(c) => c.trade_history_page(query).await,
        }
    }

    async fn find_order_by_client_id(
        &self,
        symbol: &str,
        cid: &str,
    ) -> Result<Option<FuturesOrder>, ExchangeError> {
        match self {
            Self::Binance(c) => c.find_order_by_client_id(symbol, cid).await,
            Self::Gate(c) => c.find_order_by_client_id(symbol, cid).await,
            Self::Okx(c) => c.find_order_by_client_id(symbol, cid).await,
        }
    }

    async fn cancel(&self, symbol: &str, order_id: &str) -> Result<(), ExchangeError> {
        match self {
            Self::Binance(c) => c.cancel_futures_order(symbol, order_id).await,
            Self::Gate(c) => c.cancel_futures_order(symbol, order_id).await,
            Self::Okx(c) => c.cancel_futures_order(symbol, order_id).await,
        }
    }

    /// 合约精度 / 数量 / 名义价值规则；Binance 走 exchangeInfo，Gate / OKX 由各自合约规格校验。
    async fn exchange_filters(&self, symbol: &str) -> Result<OrderFilters, ExchangeError> {
        match self {
            Self::Binance(c) => c.exchange_filters(symbol).await,
            Self::Gate(_) => Err(ExchangeError::Invalid(
                "Gate 合约精度规则由合约规格校验，无需 exchangeInfo".into(),
            )),
            Self::Okx(c) => c.order_filters(symbol).await,
        }
    }

    async fn place_limit_order(
        &self,
        symbol: &str,
        side: &str,
        qty: f64,
        price: f64,
        reduce_only: bool,
        position_side: Option<&str>,
        client_order_id: Option<&str>,
    ) -> Result<FuturesOrderReceipt, ExchangeError> {
        match self {
            Self::Binance(c) => {
                c.place_limit_order(
                    symbol,
                    side,
                    qty,
                    price,
                    reduce_only,
                    position_side,
                    client_order_id,
                )
                .await
            }
            Self::Gate(c) => {
                c.place_limit_order(
                    symbol,
                    side,
                    qty,
                    price,
                    reduce_only,
                    position_side,
                    client_order_id,
                )
                .await
            }
            Self::Okx(c) => {
                c.place_limit_order(
                    symbol,
                    side,
                    qty,
                    price,
                    reduce_only,
                    position_side,
                    client_order_id,
                )
                .await
            }
        }
    }

    async fn realized_pnl_today(&self, now_ms: u64) -> Result<f64, ExchangeError> {
        match self {
            Self::Binance(c) => c.realized_pnl_today(now_ms).await,
            Self::Gate(c) => c.realized_pnl_today(now_ms).await,
            Self::Okx(c) => c.realized_pnl_today(now_ms).await,
        }
    }

    async fn amend_limit_order(
        &self,
        symbol: &str,
        order_id: &str,
        new_price: Option<f64>,
        new_qty: Option<f64>,
        client_order_id: Option<&str>,
    ) -> Result<FuturesOrderReceipt, ExchangeError> {
        match self {
            Self::Binance(c) => {
                FuturesTrading::amend_limit_order(
                    c,
                    symbol,
                    order_id,
                    new_price,
                    new_qty,
                    client_order_id,
                )
                .await
            }
            Self::Gate(c) => {
                FuturesTrading::amend_limit_order(
                    c,
                    symbol,
                    order_id,
                    new_price,
                    new_qty,
                    client_order_id,
                )
                .await
            }
            Self::Okx(c) => {
                FuturesTrading::amend_limit_order(
                    c,
                    symbol,
                    order_id,
                    new_price,
                    new_qty,
                    client_order_id,
                )
                .await
            }
        }
    }

    /// 条件单（止损 / 止盈 / 市价触发）；Gate / OKX 由 trait 默认返回 Unsupported。
    async fn place_trigger_order(
        &self,
        req: &TriggerOrderReq,
    ) -> Result<FuturesOrderReceipt, ExchangeError> {
        match self {
            Self::Binance(c) => FuturesTrading::place_trigger_order(c, req).await,
            Self::Gate(c) => FuturesTrading::place_trigger_order(c, req).await,
            Self::Okx(c) => FuturesTrading::place_trigger_order(c, req).await,
        }
    }
}

/// 凭据闸门：未配置 → 409。
fn require_cred(st: &AppState, ex: &str) -> Result<StoredCred, (StatusCode, Json<Value>)> {
    let cred = { st.credentials.lock().unwrap().get(ex) };
    match cred {
        Some(cred) => Ok(cred),
        None => Err((
            StatusCode::CONFLICT,
            Json(json!({
                "error": "尚未配置该交易所的 API Key/Secret",
                "configured": false,
                "exchange": ex,
            })),
        )),
    }
}

/// 交易开关闸门：未开启 → 409。
fn require_trading(cred: &StoredCred) -> Result<(), (StatusCode, Json<Value>)> {
    if !cred.allow_trading {
        return Err((
            StatusCode::CONFLICT,
            Json(json!({
                "error": "未开启真实交易开关：请在凭据中勾选允许真实下单/撤单后再操作。",
                "configured": true,
            })),
        ));
    }
    Ok(())
}

/// 二次确认闸门：confirm 必须为 true。
fn require_confirm(confirm: Option<bool>) -> Result<(), (StatusCode, Json<Value>)> {
    if confirm != Some(true) {
        return Err(bad("需要前端二次确认（confirm=true）"));
    }
    Ok(())
}

/// 实盘新开仓前的保守闸门：存在未确认 InFlight 委托时 fail-closed，
/// 要求先对账或人工核对，不允许仅凭本地缓存继续开新仓。
/// 每次提交都按当前幂等记录重新计算，对账清除 InFlight 后自动放行。
fn require_recovery_open(st: &AppState) -> Result<(), (StatusCode, Json<Value>)> {
    let in_flight = st
        .idem
        .lock()
        .unwrap()
        .all_records()
        .iter()
        .filter(|r| r.status == IdemStatus::InFlight)
        .count();
    let report = build_recovery_report(in_flight);
    {
        let mut rec = st.recovery.lock().unwrap();
        *rec = report.clone();
    }
    st.save_recovery();
    if report.fail_closed {
        return Err((
            StatusCode::CONFLICT,
            Json(json!({
                "error": "存在未确认的真实委托（InFlight），需先对账或人工核对后再开新仓。",
                "fail_closed": true,
                "missing_active_orders": report.missing_active_orders,
                "message": report.message,
            })),
        ));
    }
    Ok(())
}

/// 只读查询合约账户权益、持仓与当前挂单（Binance / Gate）。
///
/// 即使凭据开启了交易开关，本接口也强制 `allow_trading = false`；
/// 不提供下单能力，不接入实时引擎与风控。
async fn account_futures(State(st): State<AppState>, Query(q): Query<FuturesQ>) -> ApiResult {
    let ex = q
        .exchange
        .unwrap_or_else(|| "binance".to_string())
        .trim()
        .to_ascii_lowercase();
    let cred = require_cred(&st, &ex)?;
    let trading_enabled = cred.allow_trading;
    let client = FutClient::build(&ex, &cred, false)?;
    let account = client
        .futures_account()
        .await
        .map_err(|e| map_futures_err(e, &ex))?;
    let positions = client
        .positions()
        .await
        .map_err(|e| map_futures_err(e, &ex))?;
    let open_orders = client
        .open_orders()
        .await
        .map_err(|e| map_futures_err(e, &ex))?;
    st.logger.account_status(&ex, "ready");
    // 私有合约能力枚举：未适配交易所全部为 false，后端不得宣称可交易。
    let caps = capabilities(&ex);
    // 当日已实现盈亏：best-effort 只读查询；失败返回 null 并打降级标记，不阻断账户概览。
    let now_ms = now_secs() as u64 * 1000;
    let (realized_pnl_today, pnl_degraded) = match client.realized_pnl_today(now_ms).await {
        Ok(p) => (Some(p), false),
        Err(_) => (None, true),
    };
    ok(json!({
        "exchange": ex,
        "read_only": true,
        "trading_enabled": trading_enabled,
        // 向后兼容字段：条件单（止损 / 止盈）是否支持；仅 Binance 本轮完成请求构造。
        "supports_trigger": caps.trigger,
        "capabilities": {
            "place_order": caps.place_order,
            "cancel": caps.cancel,
            "amend": caps.amend,
            "trigger": caps.trigger,
            "client_id_lookup": caps.client_id_lookup,
        },
        "account": account,
        "positions": positions,
        "open_orders": open_orders,
        "realized_pnl_today": realized_pnl_today,
        "realized_pnl_degraded": pnl_degraded,
    }))
}

/// 把引擎统一信号映射为合约订单草稿。
///
/// 草稿只承载方向 / 数量 / 价格 / 减仓标记 / 客户端单号与信号元数据，**不发送网络请求、
/// 不持有签名凭据**。真实合约下单必须经过凭据交易开关、人工二次确认、风控闸门与幂等
/// 校验后，由既有手动 handler 提交；信号层不得绕过这些路径。
#[allow(dead_code)] // 草稿映射辅助：供后续手动下单预览 / 复盘接口复用，离线单测已覆盖。
fn draft_from_signal(
    exchange: &str,
    sig: &Signal,
    qty: f64,
    price: Option<f64>,
    reduce_only: bool,
    client_order_id: Option<String>,
) -> Result<OrderDraft, ExchangeError> {
    let side = match sig.side {
        Side::Long => "BUY",
        Side::Short => "SELL",
    };
    let meta = SignalMetaDraft {
        source: sig.source.clone(),
        model: sig.model.clone(),
        confidence: sig.confidence,
        reason: sig.reason.clone(),
        created_at: sig.created_at,
        expires_at: sig.expires_at,
    };
    make_draft(
        exchange,
        &sig.symbol,
        side,
        qty,
        price,
        reduce_only,
        client_order_id,
        meta,
    )
}

/// 只读查询历史委托（`allOrders`）或历史成交（`userTrades`）：时间区间 + 游标分页。
/// 强制 `allow_trading = false`；不提供下单、撤单以外的写能力。
async fn account_futures_history(
    State(st): State<AppState>,
    Query(q): Query<FuturesHistoryQ>,
) -> ApiResult {
    let ex = q
        .exchange
        .clone()
        .unwrap_or_else(|| "binance".to_string())
        .trim()
        .to_ascii_lowercase();
    let cred = require_cred(&st, &ex)?;
    let kind = q
        .kind
        .clone()
        .unwrap_or_else(|| "orders".to_string())
        .trim()
        .to_ascii_lowercase();
    if kind != "orders" && kind != "trades" {
        return Err(bad("kind 仅支持 orders（历史委托）或 trades（历史成交）"));
    }
    let symbol = q.symbol.trim().to_string();
    if symbol.is_empty() {
        return Err(bad("交易对不能为空"));
    }
    let start_ms = match q.start.as_deref() {
        Some(s) => parse_history_time_ms(s).map_err(bad)?,
        None => None,
    };
    let end_ms = match q.end.as_deref() {
        Some(s) => parse_history_time_ms(s).map_err(bad)?,
        None => None,
    };
    let query = HistoryQuery {
        symbol: Some(symbol.clone()),
        start_ms,
        end_ms,
        limit: HistoryQuery::clamp_history_limit(q.limit),
        cursor: q.cursor.clone(),
    };
    // Gate 历史接口无可靠服务端时间参数，区间过滤在客户端完成；标记可能不全。
    let client_filtered = ex == "gate";
    let client = FutClient::build(&ex, &cred, false)?;
    match kind.as_str() {
        "trades" => {
            let page = client
                .trade_history_page(&query)
                .await
                .map_err(|e| map_futures_err(e, &ex))?;
            ok(json!({
                "exchange": ex,
                "kind": "trades",
                "symbol": symbol,
                "trades": page.items,
                "next_cursor": page.next_cursor,
                "has_more": page.has_more,
                "client_filtered": client_filtered,
            }))
        }
        _ => {
            let page = client
                .order_history_page(&query)
                .await
                .map_err(|e| map_futures_err(e, &ex))?;
            ok(json!({
                "exchange": ex,
                "kind": "orders",
                "symbol": symbol,
                "orders": page.items,
                "next_cursor": page.next_cursor,
                "has_more": page.has_more,
                "client_filtered": client_filtered,
            }))
        }
    }
}

/// 撤合约挂单（写操作）：必须凭据开启交易开关；前端二次确认后再调用。
async fn account_futures_cancel(
    State(st): State<AppState>,
    Json(req): Json<FuturesCancelReq>,
) -> ApiResult {
    let ex = req.exchange.trim().to_ascii_lowercase();
    let symbol = req.symbol.trim().to_string();
    if symbol.is_empty() {
        return Err(bad("交易对不能为空"));
    }
    let cred = require_cred(&st, &ex)?;
    require_trading(&cred)?;
    let client = FutClient::build(&ex, &cred, true)?;
    let oid = req.order_id.trim().to_string();
    match client.cancel(&symbol, &oid).await {
        Ok(_) => {
            st.notify(
                NotifyLevel::Info,
                "撤单成功",
                &format!("{symbol} 订单 {oid} 已提交撤单。"),
            );
            // 回写条件单记录（按交易所订单号匹配）；普通限价挂单无本地记录则跳过。
            {
                let mut tstore = st.triggers.lock().unwrap();
                if let Some(mut rec) = tstore.get_by_order_id(&ex, &oid).cloned() {
                    if let Ok(pending) = transition(rec.status, CondEvent::CancelRequested) {
                        rec.status = pending;
                    }
                    rec.status = transition(rec.status, CondEvent::CancelOk).unwrap_or(rec.status);
                    rec.updated_at = now_secs();
                    let status = rec.status.as_str();
                    let id = rec.id.clone();
                    let symbol = rec.symbol.clone();
                    tstore.upsert(rec);
                    st.logger.trigger_status(&id, status, &symbol, &ex);
                }
            }
            st.save_triggers();
            ok(json!({ "ok": true }))
        }
        Err(e) => {
            st.notify(
                NotifyLevel::Error,
                "撤单失败",
                &format!("{symbol} 订单 {oid} 撤单失败：{e}"),
            );
            Err(map_futures_err(e, &ex))
        }
    }
}

/// 只读查询合约账户设置（当前仅 Binance：全局持仓模式）。
async fn account_futures_settings(
    State(st): State<AppState>,
    Query(q): Query<FuturesQ>,
) -> ApiResult {
    let ex = q
        .exchange
        .clone()
        .unwrap_or_else(|| "binance".to_string())
        .trim()
        .to_ascii_lowercase();
    if ex != "binance" {
        return Err(bad("Gate / OKX 合约设置暂未支持（下一轮接入）"));
    }
    let cred = require_cred(&st, &ex)?;
    let client = FutClient::build(&ex, &cred, false)?;
    let position_mode = match &client {
        FutClient::Binance(c) => Some(
            c.position_mode()
                .await
                .map_err(|e| map_futures_err(e, &ex))?,
        ),
        FutClient::Gate(_) | FutClient::Okx(_) => None,
    };
    ok(json!({
        "exchange": ex,
        "position_mode": position_mode,
    }))
}

#[derive(Deserialize)]
struct FuturesLeverageReq {
    exchange: String,
    symbol: String,
    leverage: u32,
    confirm: Option<bool>,
}

#[derive(Deserialize)]
struct FuturesMarginReq {
    exchange: String,
    symbol: String,
    margin_type: String,
    confirm: Option<bool>,
}

#[derive(Deserialize)]
struct FuturesPositionModeReq {
    exchange: String,
    dual_side: bool,
    confirm: Option<bool>,
}

fn futures_only_binance(ex: &str) -> Result<(), (StatusCode, Json<Value>)> {
    if ex != "binance" {
        return Err(bad(
            "Gate / OKX 合约杠杆、保证金与持仓模式暂未支持（下一轮接入）",
        ));
    }
    Ok(())
}

/// 修改指定交易对杠杆（写操作）：凭据 → 交易开关 → 二次确认 → 参数校验。
async fn account_futures_leverage(
    State(st): State<AppState>,
    Json(req): Json<FuturesLeverageReq>,
) -> ApiResult {
    let ex = req.exchange.trim().to_ascii_lowercase();
    futures_only_binance(&ex)?;
    let symbol = req.symbol.trim().to_string();
    if symbol.is_empty() {
        return Err(bad("交易对不能为空"));
    }
    let cred = require_cred(&st, &ex)?;
    require_trading(&cred)?;
    require_confirm(req.confirm)?;
    BinanceFutures::validate_leverage(req.leverage).map_err(|e| bad(e.to_string()))?;
    let client = match FutClient::build(&ex, &cred, true)? {
        FutClient::Binance(c) => c,
        FutClient::Gate(_) | FutClient::Okx(_) => unreachable!(),
    };
    let receipt = client
        .change_leverage(&symbol, req.leverage)
        .await
        .map_err(|e| map_futures_err(e, &ex))?;
    ok(json!({ "ok": true, "receipt": receipt }))
}

/// 修改指定交易对保证金模式（逐仓/全仓，写操作）。
async fn account_futures_margin(
    State(st): State<AppState>,
    Json(req): Json<FuturesMarginReq>,
) -> ApiResult {
    let ex = req.exchange.trim().to_ascii_lowercase();
    futures_only_binance(&ex)?;
    let symbol = req.symbol.trim().to_string();
    if symbol.is_empty() {
        return Err(bad("交易对不能为空"));
    }
    let cred = require_cred(&st, &ex)?;
    require_trading(&cred)?;
    require_confirm(req.confirm)?;
    let margin_type = BinanceFutures::validate_margin_type(req.margin_type.trim())
        .map_err(|e| bad(e.to_string()))?;
    let client = match FutClient::build(&ex, &cred, true)? {
        FutClient::Binance(c) => c,
        FutClient::Gate(_) | FutClient::Okx(_) => unreachable!(),
    };
    client
        .change_margin_type(&symbol, margin_type)
        .await
        .map_err(|e| map_futures_err(e, &ex))?;
    ok(json!({ "ok": true, "symbol": symbol, "margin_type": margin_type }))
}

/// 切换全局持仓模式（单向/双向，写操作）。
async fn account_futures_position_mode(
    State(st): State<AppState>,
    Json(req): Json<FuturesPositionModeReq>,
) -> ApiResult {
    let ex = req.exchange.trim().to_ascii_lowercase();
    futures_only_binance(&ex)?;
    let cred = require_cred(&st, &ex)?;
    require_trading(&cred)?;
    require_confirm(req.confirm)?;
    let client = match FutClient::build(&ex, &cred, true)? {
        FutClient::Binance(c) => c,
        FutClient::Gate(_) | FutClient::Okx(_) => unreachable!(),
    };
    client
        .change_position_mode(req.dual_side)
        .await
        .map_err(|e| map_futures_err(e, &ex))?;
    ok(json!({ "ok": true, "dual_side": req.dual_side }))
}

#[derive(Deserialize, Default)]
struct FuturesOrderReq {
    exchange: Option<String>,
    symbol: String,
    side: String,
    qty: f64,
    price: f64,
    position_side: Option<String>,
    reduce_only: Option<bool>,
    /// 前端二次确认勾选；必须为 true 才允许真实下单。
    confirm: Option<bool>,
    /// 客户端幂等键：同一表单重试在窗口内复用；为空时由后端生成并随响应回传。
    client_order_id: Option<String>,
}

/// 校验通过后的归一化限价合约单参数。
struct FuturesOrderInput {
    symbol: String,
    side: String,
    position_side: String,
    qty: f64,
    price: f64,
    reduce_only: bool,
}

/// 合约限价下单请求的纯函数校验（便于离线单测覆盖各分支）。
///
/// 返回中文错误信息；HTTP 层统一映射为 400。杠杆、保证金模式不在此校验，
/// 沿用交易所账户现有设置。
fn validate_futures_order_req(req: &FuturesOrderReq) -> Result<FuturesOrderInput, String> {
    if !req.confirm.unwrap_or(false) {
        return Err("需要二次确认：请勾选确认框后再提交真实订单。".into());
    }
    let symbol = req.symbol.trim().to_string();
    if symbol.is_empty() {
        return Err("交易对不能为空".into());
    }
    if !(req.qty > 0.0) {
        return Err("数量必须为正数".into());
    }
    if !(req.price > 0.0) {
        return Err("限价价格必须为正数".into());
    }
    let side = req.side.trim().to_uppercase();
    if side != "BUY" && side != "SELL" {
        return Err("side 仅支持 BUY/SELL".into());
    }
    let position_side = req
        .position_side
        .clone()
        .unwrap_or_default()
        .trim()
        .to_uppercase();
    let position_side = if position_side.is_empty() {
        "BOTH".to_string()
    } else {
        position_side
    };
    if position_side != "BOTH" && position_side != "LONG" && position_side != "SHORT" {
        return Err("position_side 仅支持 BOTH/LONG/SHORT".into());
    }
    let reduce_only = req.reduce_only.unwrap_or(false);
    // 保守口径：双向持仓（LONG/SHORT）下 reduce-only 与 positionSide 同时传入
    // 容易被交易所拒绝；仅单向持仓（BOTH）允许 reduce-only。
    if reduce_only && position_side != "BOTH" {
        return Err(
            "双向持仓（LONG/SHORT）下不允许同时设置 reduce-only；请使用对应方向的普通平仓单，或将持仓方向设为 BOTH（单向持仓）。".into(),
        );
    }
    Ok(FuturesOrderInput {
        symbol,
        side,
        position_side,
        qty: req.qty,
        price: req.price,
        reduce_only,
    })
}

/// 合约限价下单（写操作）：凭据交易开关 + 二次确认 + 风控通过后才提交。
/// 仅限价 GTC；不调用杠杆/保证金模式接口；真实订单不写入本地模拟交易日志。
async fn account_futures_order(
    State(st): State<AppState>,
    Json(req): Json<FuturesOrderReq>,
) -> ApiResult {
    let ex = req
        .exchange
        .clone()
        .unwrap_or_else(|| "binance".to_string())
        .trim()
        .to_ascii_lowercase();
    let cred = require_cred(&st, &ex)?;
    require_trading(&cred)?;
    require_recovery_open(&st)?;
    let input = validate_futures_order_req(&req).map_err(bad)?;

    // 客户端幂等键：前端复用同一表单重试；为空时后端生成。字符与长度按交易所规则预校验。
    let cid = match req
        .client_order_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(id) => id.to_string(),
        None => gen_client_order_id(&ex),
    };
    if ex == "okx" {
        set_exchange::okx_futures::validate_okx_client_order_id(&cid)
            .map_err(|e| bad(e.to_string()))?;
    } else {
        let cid_max_len = if ex == "gate" { 32 } else { 36 };
        validate_client_order_id(&cid, cid_max_len).map_err(bad)?;
    }

    // Gate 交易对归一化为下划线（BTCUSDT → BTC_USDT）；Binance 保持原样。
    let pair = if ex == "gate" {
        set_exchange::gate::gate_pair(&input.symbol)
    } else {
        input.symbol.clone()
    };

    let now = now_secs();
    let order_notional = input.qty * input.price;

    // 先读取风控配置，释放锁后再发网络请求，避免持锁等待 IO。
    let (risk_enabled, max_position_notional, daily_limit) = {
        let rm = st.risk.lock().unwrap();
        (
            rm.is_enabled(),
            rm.limits().max_position_notional,
            rm.limits().max_daily_loss,
        )
    };

    // 只读客户端读取真实持仓（Binance / Gate 同一工厂分发）。
    let readonly_client = FutClient::build(&ex, &cred, false)?;

    // 幂等对账：已有成功回执直接返回；in_flight 先按单号反查；失败 / 陈旧记录允许继续下单。
    let decision = {
        let store = st.idem.lock().unwrap();
        decide(store.get(&ex, &cid), now)
    };
    match decision {
        IdemDecision::Cached => {
            let cached = {
                let store = st.idem.lock().unwrap();
                store.get(&ex, &cid).and_then(|r| r.receipt.clone())
            }
            .unwrap_or(Value::Null);
            let mut body = cached;
            body["duplicate"] = json!(true);
            body["client_order_id"] = json!(cid);
            return Ok(Json(body));
        }
        IdemDecision::Reconcile => {
            match readonly_client.find_order_by_client_id(&pair, &cid).await {
                Ok(Some(order)) => {
                    // 反查命中：回填为成功记录并返回交易所原订单（recovered）。
                    let receipt = serde_json::to_value(&order).unwrap_or(Value::Null);
                    {
                        let mut store = st.idem.lock().unwrap();
                        store.set_success(&ex, &cid, receipt, now);
                    }
                    st.save_idem();
                    let body = json!({
                        "ok": true,
                        "exchange": ex,
                        "receipt": order,
                        "client_order_id": cid,
                        "duplicate": true,
                        "recovered": true,
                    });
                    return Ok(Json(body));
                }
                Ok(None) => {
                    // 反查未命中且仍在安全窗口：保守阻止，避免盲目再发一笔。
                    return Err(bad("该单号订单状态未知，请先在交易所核对或稍后重试"));
                }
                // 网络 / 鉴权 / 限流错误不能判定订单不存在；保守阻止，等待下次对账。
                Err(e) => return Err(map_futures_err(e, &ex)),
            }
        }
        IdemDecision::Allow => {}
    }

    // Binance：下单前拉取 exchangeInfo 精度规则，校验价格 tick / 数量 step / 上下限 /
    // 最小名义；规则拉取失败保守阻止下单，避免发出必然被拒或精度错误的单。
    // Gate 的张数与名义口径由合约规格在交易所层校验。
    if ex == "binance" {
        let filters = readonly_client.exchange_filters(&pair).await.map_err(|_| {
            (
                StatusCode::BAD_GATEWAY,
                Json(json!({
                    "error": "无法获取交易对精度规则，已阻止下单",
                    "exchange": ex,
                })),
            )
        })?;
        validate_order_precision(
            input.price,
            input.qty,
            filters.tick_size,
            filters.step_size,
            filters.min_qty,
            filters.max_qty,
            filters.min_notional,
        )
        .map_err(bad)?;
    }

    let (positions, position_check_degraded) = match readonly_client.positions().await {
        Ok(p) => (p, false),
        Err(e) => {
            // 风控开启且配置了持仓限额时，读不到持仓就保守阻止下单；风控关闭持仓限额
            // 时降级为持仓名义按 0 处理并打标记，避免静默放过持仓限额口径。
            if risk_enabled && max_position_notional > 0.0 {
                return Err((
                    StatusCode::BAD_GATEWAY,
                    Json(json!({
                        "error": "无法读取真实持仓以校验持仓名义价值，已阻止下单；请稍后重试。",
                        "position_check_degraded": true,
                        "exchange": ex,
                    })),
                ));
            }
            let _ = e;
            (Vec::new(), true)
        }
    };
    let position_notional: f64 = positions
        .iter()
        .map(|p| p.position_amt.abs() * p.mark_price)
        .sum();

    // 当日已实现盈亏（交易所合约口径，UTC 日界）。风控开启且配置了日亏限额时，
    // 读取失败保守阻止下单；限额关闭则降级为 0 并打标记，不静默掩盖口径。
    let now_ms = now_secs() as u64 * 1000;
    let (realized_pnl_today, realized_pnl_degraded) =
        match readonly_client.realized_pnl_today(now_ms).await {
            Ok(p) => (p, false),
            Err(e) => {
                if risk_enabled && daily_limit > 0.0 {
                    return Err((
                        StatusCode::BAD_GATEWAY,
                        Json(json!({
                            "error": "无法读取当日已实现盈亏以校验日亏限额，已阻止下单",
                            "realized_pnl_degraded": true,
                            "exchange": ex,
                        })),
                    ));
                }
                let _ = e;
                (0.0, true)
            }
        };

    let account = Account::new(position_notional, realized_pnl_today);
    if let Err(e) = st.risk.lock().unwrap().approve(order_notional, &account) {
        let rejection = e.rejection();
        st.notify(NotifyLevel::Error, "风控拦截", rejection.message);
        return Err((
            StatusCode::from_u16(rejection.status).unwrap_or(StatusCode::FORBIDDEN),
            Json(json!({
                "ok": false,
                "risk_blocked": true,
                "error": rejection.message,
                "risk_error": format!("{e:?}"),
                "order_notional": order_notional,
                "position_notional": position_notional,
                "realized_pnl_today": realized_pnl_today,
            })),
        ));
    }

    let trade_client = FutClient::build(&ex, &cred, true)?;

    // Gate：下单前取合约规格，回填乘数与实际提交张数，便于前端 / 日志核对。
    // OKX：回填每张面值 ctVal（标的币/张）；张数可能为小数，不回填整数 contract_size。
    let mut contract_multiplier: Option<f64> = None;
    let mut contract_size: Option<i64> = None;
    if ex == "gate" {
        if let FutClient::Gate(c) = &trade_client {
            let spec = c
                .contract_spec(&pair)
                .await
                .map_err(|e| map_futures_err(e, &ex))?;
            contract_multiplier = Some(spec.quanto_multiplier);
            contract_size = Some(
                set_exchange::gate_futures::gate_size_from_qty(
                    input.qty,
                    spec.quanto_multiplier,
                    spec.order_size_min,
                    spec.order_size_max,
                )
                .map_err(bad)?,
            );
        }
    } else if ex == "okx" {
        if let FutClient::Okx(c) = &trade_client {
            let spec = c
                .contract_spec(&input.symbol)
                .await
                .map_err(|e| map_futures_err(e, &ex))?;
            contract_multiplier = Some(spec.ct_val);
        }
    }

    // 下单前落 in_flight（持久化）：响应丢失 / 超时也能在下次提交时按单号对账。
    {
        let mut store = st.idem.lock().unwrap();
        let rec = IdemRecord::new(
            &ex,
            &input.symbol,
            &cid,
            &input.side,
            input.qty,
            input.price,
            &input.position_side,
            input.reduce_only,
            now,
        );
        store.upsert(rec);
    }
    st.save_idem();

    let receipt = match trade_client
        .place_limit_order(
            &pair,
            &input.side,
            input.qty,
            input.price,
            input.reduce_only,
            Some(&input.position_side),
            Some(&cid),
        )
        .await
    {
        Ok(r) => r,
        Err(e) => {
            // 交易所明确拒绝 / 本地校验失败 → Failed；超时 / 连接 / 鉴权 / 限流 / 解析等
            // 结果未知的错误保持 InFlight，留给下次对账，不盲目重发。
            let status = match &e {
                ExchangeError::Api { .. } | ExchangeError::Invalid(_) => IdemStatus::Failed,
                _ => IdemStatus::InFlight,
            };
            {
                let mut store = st.idem.lock().unwrap();
                store.set_status(&ex, &cid, status, now);
            }
            st.save_idem();
            return Err(map_futures_err(e, &ex));
        }
    };

    let body = json!({
        "ok": true,
        "exchange": ex,
        "receipt": receipt,
        "client_order_id": cid,
        "duplicate": false,
        "order_notional": order_notional,
        "contract_multiplier": contract_multiplier,
        "contract_size": contract_size,
        "risk": {
            "position_notional": position_notional,
            "realized_pnl_today": realized_pnl_today,
            "position_check_degraded": position_check_degraded,
            "realized_pnl_degraded": realized_pnl_degraded,
        },
        "note": "真实订单未计入本地模拟交易日志；杠杆与保证金模式以交易所账户设置为准。"
    });

    // 成功回执写入幂等记录（磁盘持久化）；后续相同单号命中首笔回执。
    {
        let mut store = st.idem.lock().unwrap();
        store.set_success(&ex, &cid, body.clone(), now);
    }
    st.save_idem();

    ok(body)
}

// ---------- 合约限价挂单改价 / 改量 ----------

#[derive(Deserialize, Default)]
struct FuturesAmendReq {
    exchange: Option<String>,
    symbol: String,
    order_id: String,
    new_price: Option<f64>,
    new_qty: Option<f64>,
    /// 前端二次确认勾选；必须为 true 才允许真实改单。
    confirm: Option<bool>,
    /// 改单幂等键；为空时后端生成。
    client_order_id: Option<String>,
}

/// 校验通过后的改单计划：沿用旧单方向 / 持仓方向 / reduce-only，价格 / 数量取新值或旧值。
struct AmendPlan {
    side: String,
    position_side: String,
    reduce_only: bool,
    qty: f64,
    price: f64,
    notional: f64,
}

/// 纯函数校验改单请求：二次确认、交易对 / 订单号、价格 / 数量正数、至少一项修改。
fn validate_futures_amend_req(req: &FuturesAmendReq) -> Result<(), String> {
    if !req.confirm.unwrap_or(false) {
        return Err("需要二次确认：请勾选确认框后再提交改单。".into());
    }
    if req.symbol.trim().is_empty() {
        return Err("交易对不能为空".into());
    }
    if req.order_id.trim().is_empty() {
        return Err("订单号不能为空".into());
    }
    if req.new_price.is_none() && req.new_qty.is_none() {
        return Err("改单需至少提供新价格或新数量。".into());
    }
    if let Some(p) = req.new_price {
        if p <= 0.0 {
            return Err("限价价格必须大于 0".into());
        }
    }
    if let Some(q) = req.new_qty {
        if q <= 0.0 {
            return Err("数量必须大于 0".into());
        }
    }
    Ok(())
}

/// 仅允许未成交的限价挂单在线改单；部分成交 / 已成交 / 已撤销 / 失效单拒绝。
fn amendable_order(order: &FuturesOrder) -> Result<(), String> {
    if order.executed_qty > 1e-12 {
        return Err("部分成交订单请先处理剩余量或手动撤单，不在线改量。".into());
    }
    let status = order.status.to_ascii_lowercase();
    let blocked = ["filled", "cancel", "expired", "reject", "closed", "stop"];
    if status.is_empty() || blocked.iter().any(|k| status.contains(k)) {
        return Err("该订单已成交 / 撤销 / 失效，无法在线改单。".into());
    }
    Ok(())
}

/// 由旧挂单 + 新参数生成改单计划；价格缺省沿用旧价，数量缺省沿用旧量。
fn amend_plan(
    old: &FuturesOrder,
    new_price: Option<f64>,
    new_qty: Option<f64>,
) -> Result<AmendPlan, String> {
    let price = new_price.unwrap_or(old.price);
    let qty = new_qty.unwrap_or(old.orig_qty);
    if price <= 0.0 {
        return Err("限价价格必须大于 0".into());
    }
    if qty <= 0.0 {
        return Err("数量必须大于 0".into());
    }
    let position_side = old.position_side.trim().to_uppercase();
    let position_side = if position_side.is_empty() {
        "BOTH".to_string()
    } else {
        position_side
    };
    Ok(AmendPlan {
        side: old.side.trim().to_uppercase(),
        position_side,
        reduce_only: old.reduce_only,
        qty,
        price,
        notional: qty * price,
    })
}

/// 合约改单：优先交易所原生 amend；不支持的交易所由本路由编排「撤旧单 + 下新单」。
async fn account_futures_amend(
    State(st): State<AppState>,
    Json(req): Json<FuturesAmendReq>,
) -> ApiResult {
    let ex = req
        .exchange
        .clone()
        .unwrap_or_else(|| "binance".to_string())
        .trim()
        .to_ascii_lowercase();
    let cred = require_cred(&st, &ex)?;
    require_trading(&cred)?;
    validate_futures_amend_req(&req).map_err(bad)?;
    let symbol = req.symbol.trim().to_string();
    let old_order_id = req.order_id.trim().to_string();

    let cid = match req
        .client_order_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(id) => id.to_string(),
        None => gen_client_order_id(&ex),
    };
    if ex == "okx" {
        set_exchange::okx_futures::validate_okx_client_order_id(&cid)
            .map_err(|e| bad(e.to_string()))?;
    } else {
        let cid_max_len = if ex == "gate" { 32 } else { 36 };
        validate_client_order_id(&cid, cid_max_len).map_err(bad)?;
    }

    let pair = if ex == "gate" {
        set_exchange::gate::gate_pair(&symbol)
    } else {
        symbol.clone()
    };
    let now = now_secs();

    let readonly_client = FutClient::build(&ex, &cred, false)?;
    let open = readonly_client
        .open_orders()
        .await
        .map_err(|e| map_futures_err(e, &ex))?;
    let old = open
        .iter()
        .find(|o| o.order_id == old_order_id)
        .cloned()
        .ok_or_else(|| bad("订单不存在、已成交或已撤销，无法在线改单。"))?;
    amendable_order(&old).map_err(bad)?;
    let plan = amend_plan(&old, req.new_price, req.new_qty).map_err(bad)?;

    // 幂等：已有成功回执直接返回；in_flight 状态保守阻止重复 saga。
    let decision = {
        let store = st.idem.lock().unwrap();
        decide(store.get(&ex, &cid), now)
    };
    match decision {
        IdemDecision::Cached => {
            let cached = {
                let store = st.idem.lock().unwrap();
                store
                    .get(&ex, &cid)
                    .and_then(|r| r.receipt.clone())
                    .unwrap_or(Value::Null)
            };
            let mut body = cached;
            body["duplicate"] = json!(true);
            body["client_order_id"] = json!(cid);
            return Ok(Json(body));
        }
        IdemDecision::Reconcile => {
            return Err((
                StatusCode::CONFLICT,
                Json(json!({
                    "ok": false,
                    "error": "该改单请求状态未知（撤旧 / 下新可能未完成），请先在交易所核对，避免重复操作。",
                    "exchange": ex,
                    "client_order_id": cid,
                })),
            ));
        }
        IdemDecision::Allow => {}
    }

    // 风控：按改后名义校验（改量改变名义；纯改价不改变数量风险，仍走基本校验）。
    let (risk_enabled, max_position_notional, daily_limit) = {
        let rm = st.risk.lock().unwrap();
        (
            rm.is_enabled(),
            rm.limits().max_position_notional,
            rm.limits().max_daily_loss,
        )
    };
    let positions = match readonly_client.positions().await {
        Ok(p) => p,
        Err(e) => {
            if risk_enabled && max_position_notional > 0.0 {
                return Err((
                    StatusCode::BAD_GATEWAY,
                    Json(json!({
                        "error": "无法读取真实持仓以校验持仓名义价值，已阻止改单；请稍后重试。",
                        "exchange": ex,
                    })),
                ));
            }
            let _ = e;
            Vec::new()
        }
    };
    let position_notional: f64 = positions
        .iter()
        .map(|p| p.position_amt.abs() * p.mark_price)
        .sum();
    let now_ms = now as u64 * 1000;
    let realized_pnl_today = match readonly_client.realized_pnl_today(now_ms).await {
        Ok(p) => p,
        Err(e) => {
            if risk_enabled && daily_limit > 0.0 {
                return Err((
                    StatusCode::BAD_GATEWAY,
                    Json(json!({
                        "error": "无法读取当日已实现盈亏以校验日亏限额，已阻止改单",
                        "exchange": ex,
                    })),
                ));
            }
            let _ = e;
            0.0
        }
    };
    let account = Account::new(position_notional, realized_pnl_today);
    if let Err(e) = st.risk.lock().unwrap().approve(plan.notional, &account) {
        let rejection = e.rejection();
        return Err((
            StatusCode::from_u16(rejection.status).unwrap_or(StatusCode::FORBIDDEN),
            Json(json!({
                "ok": false,
                "risk_blocked": true,
                "error": rejection.message,
                "risk_error": format!("{e:?}"),
                "order_notional": plan.notional,
            })),
        ));
    }

    let trade_client = FutClient::build(&ex, &cred, true)?;

    // 先落 in_flight 记录：响应丢失 / 超时也能在下次提交时按单号对账。
    {
        let mut store = st.idem.lock().unwrap();
        let rec = IdemRecord::new(
            &ex,
            &pair,
            &cid,
            &plan.side,
            plan.qty,
            plan.price,
            &plan.position_side,
            plan.reduce_only,
            now,
        );
        store.upsert(rec);
    }
    st.save_idem();

    let native = trade_client
        .amend_limit_order(
            &pair,
            &old.order_id,
            Some(plan.price),
            Some(plan.qty),
            Some(&cid),
        )
        .await;

    match native {
        Ok(receipt) => {
            let body = json!({
                "ok": true,
                "exchange": ex,
                "receipt": receipt,
                "old_order_id": old.order_id,
                "new_order_id": receipt.order_id,
                "client_order_id": cid,
                "duplicate": false,
                "degraded": false,
                "order_notional": plan.notional,
            });
            {
                let mut store = st.idem.lock().unwrap();
                store.set_saga(
                    &ex,
                    &cid,
                    Some(old.order_id.clone()),
                    Some(receipt.order_id.clone()),
                    false,
                    now,
                );
                store.set_success(&ex, &cid, body.clone(), now);
            }
            st.save_idem();
            ok(body)
        }
        // 原生不支持（Binance / Gate 默认 Unsupported；OKX 订单类型 / 状态不支持时由调用方决定）：
        // 编排撤旧 + 下新 saga。
        Err(ExchangeError::Unsupported(_)) => {
            // 第一步：撤销旧挂单。撤单失败则绝不继续下新。
            if let Err(e) = trade_client.cancel(&pair, &old.order_id).await {
                let status = match &e {
                    ExchangeError::Api { .. } | ExchangeError::Invalid(_) => IdemStatus::Failed,
                    _ => IdemStatus::InFlight,
                };
                {
                    let mut store = st.idem.lock().unwrap();
                    store.set_status(&ex, &cid, status, now);
                    store.set_saga(&ex, &cid, Some(old.order_id.clone()), None, true, now);
                }
                st.save_idem();
                return Err(map_futures_err(e, &ex));
            }
            // 第二步：按旧单方向 / 持仓方向 / reduce-only 与新价新量下新单（独立新 cid）。
            let new_cid = gen_client_order_id(&ex);
            let placed = trade_client
                .place_limit_order(
                    &pair,
                    &plan.side,
                    plan.qty,
                    plan.price,
                    plan.reduce_only,
                    Some(&plan.position_side),
                    Some(&new_cid),
                )
                .await;
            match placed {
                Ok(new_receipt) => {
                    let body = json!({
                        "ok": true,
                        "exchange": ex,
                        "receipt": new_receipt,
                        "old_order_id": old.order_id,
                        "new_order_id": new_receipt.order_id,
                        "client_order_id": cid,
                        "new_client_order_id": new_cid,
                        "duplicate": false,
                        "degraded": true,
                        "order_notional": plan.notional,
                        "note": "原生不支持改单，已撤销旧单并按新价 / 新量重新下单；撤旧与下新之间存在成交空档。"
                    });
                    {
                        let mut store = st.idem.lock().unwrap();
                        store.set_saga(
                            &ex,
                            &cid,
                            Some(old.order_id.clone()),
                            Some(new_receipt.order_id.clone()),
                            true,
                            now,
                        );
                        store.set_success(&ex, &cid, body.clone(), now);
                    }
                    st.save_idem();
                    ok(body)
                }
                Err(e) => {
                    // 旧单已撤销、新单未成交：保持 InFlight（需人工核对补单），绝不返回成功。
                    {
                        let mut store = st.idem.lock().unwrap();
                        store.set_saga(
                            &ex,
                            &cid,
                            Some(old.order_id.clone()),
                            Some(new_cid.clone()),
                            true,
                            now,
                        );
                        store.set_status(&ex, &cid, IdemStatus::InFlight, now);
                    }
                    st.save_idem();
                    Err((
                        StatusCode::BAD_GATEWAY,
                        Json(json!({
                            "ok": false,
                            "saga_incomplete": true,
                            "degraded": true,
                            "exchange": ex,
                            "old_order_id": old.order_id,
                            "client_order_id": cid,
                            "new_client_order_id": new_cid,
                            "error": "旧单已撤销、新单未成交；请立即在交易所核对并手动补单，不要重复提交改单。",
                            "upstream_error": format!("{e:?}"),
                        })),
                    ))
                }
            }
        }
        Err(e) => {
            let status = match &e {
                ExchangeError::Api { .. } | ExchangeError::Invalid(_) => IdemStatus::Failed,
                _ => IdemStatus::InFlight,
            };
            {
                let mut store = st.idem.lock().unwrap();
                store.set_status(&ex, &cid, status, now);
            }
            st.save_idem();
            Err(map_futures_err(e, &ex))
        }
    }
}

// ---------- 合约条件单（止损 / 止盈 / 市价触发） ----------

#[derive(Deserialize, Default)]
struct FuturesTriggerReq {
    exchange: Option<String>,
    symbol: String,
    side: String,
    qty: Option<f64>,
    trigger_price: f64,
    /// `stop_market` / `take_profit_market`（`stop_limit` / `take_profit_limit` 预留）。
    kind: String,
    limit_price: Option<f64>,
    reduce_only: Option<bool>,
    position_side: Option<String>,
    /// 全仓平仓（Binance `closePosition=true`）；与数量互斥。
    close_position: Option<bool>,
    /// 参考价（最新价 / 标记价），用于触发方向校验；缺失时跳过方向关系检查。
    reference_price: Option<f64>,
    /// 前端二次确认勾选；必须为 true 才允许真实条件单。
    confirm: Option<bool>,
    client_order_id: Option<String>,
}

/// 校验通过后的条件单归一化请求与风控名义。
struct TriggerInput {
    order: TriggerOrderReq,
    notional: f64,
}

/// 条件单请求纯函数校验：二次确认、类型 / 方向 / 数量 / 触发价、互斥与方向关系。
fn validate_futures_trigger_req(req: &FuturesTriggerReq) -> Result<TriggerInput, String> {
    if !req.confirm.unwrap_or(false) {
        return Err("需要二次确认：请勾选确认框后再提交条件单。".into());
    }
    let symbol = req.symbol.trim().to_string();
    if symbol.is_empty() {
        return Err("交易对不能为空".into());
    }
    let kind = TriggerKind::parse_kind(req.kind.trim())
        .ok_or_else(|| format!("不支持的条件单类型: {}", req.kind.trim()))?;
    let side = req.side.trim().to_ascii_uppercase();
    if side != "BUY" && side != "SELL" {
        return Err("side 仅支持 BUY/SELL".into());
    }
    let position_side = req
        .position_side
        .clone()
        .unwrap_or_default()
        .trim()
        .to_ascii_uppercase();
    let position_side = if position_side.is_empty() {
        "BOTH".to_string()
    } else {
        position_side
    };
    if position_side != "BOTH" && position_side != "LONG" && position_side != "SHORT" {
        return Err("position_side 仅支持 BOTH/LONG/SHORT".into());
    }
    // 条件单默认平仓（reduce-only）；用于开仓需前端显式关闭并通过风控。
    let reduce_only = req.reduce_only.unwrap_or(true);
    let close_position = req.close_position.unwrap_or(false);
    let qty = req.qty.unwrap_or(0.0);
    if close_position && qty > 1e-12 {
        return Err("全仓平仓（closePosition）与指定数量互斥，请二选一。".into());
    }
    if !close_position && qty <= 0.0 {
        return Err("平仓数量必须大于 0".into());
    }
    if req.trigger_price <= 0.0 {
        return Err("触发价格必须大于 0".into());
    }
    let limit_price = req.limit_price;
    let order = TriggerOrderReq {
        symbol,
        side,
        qty,
        trigger_price: req.trigger_price,
        kind,
        reduce_only,
        position_side,
        client_order_id: None,
        limit_price,
        close_position,
    };
    validate_trigger_req(&order, req.reference_price).map_err(|e| e.to_string())?;
    let notional = if close_position {
        0.0
    } else {
        qty * req.trigger_price
    };
    Ok(TriggerInput { order, notional })
}

/// 条件单平台降级：非 Binance 不产生任何下单请求，返回 501 中文提示。
fn trigger_unsupported(ex: &str) -> (StatusCode, Json<Value>) {
    (
        StatusCode::NOT_IMPLEMENTED,
        Json(json!({
            "ok": false,
            "exchange": ex,
            "supports_trigger": false,
            "error": "该交易所条件单暂未适配（触发单字段需联网核对）；可改用限价 / 市价手动平仓，或撤旧单后重新下单。",
        })),
    )
}

/// 合约条件单（止损 / 止盈 / 市价触发）：凭据 → 交易开关 → 二次确认 → 风控 → 精度 → 幂等。
async fn account_futures_trigger(
    State(st): State<AppState>,
    Json(req): Json<FuturesTriggerReq>,
) -> ApiResult {
    let ex = req
        .exchange
        .clone()
        .unwrap_or_else(|| "binance".to_string())
        .trim()
        .to_ascii_lowercase();
    let cred = require_cred(&st, &ex)?;
    require_trading(&cred)?;
    require_recovery_open(&st)?;
    let input = validate_futures_trigger_req(&req).map_err(bad)?;
    if ex != "binance" {
        return Err(trigger_unsupported(&ex));
    }
    let order = input.order;

    // 客户端幂等键：同一表单重试在窗口内复用；为空时后端生成。
    let cid = match req
        .client_order_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(id) => id.to_string(),
        None => gen_client_order_id(&ex),
    };
    validate_client_order_id(&cid, 36).map_err(bad)?;

    let now = now_secs();
    let readonly_client = FutClient::build(&ex, &cred, false)?;

    // 幂等对账：已有成功回执直接返回；in_flight 先按单号反查；失败 / 陈旧记录允许继续。
    let decision = {
        let store = st.idem.lock().unwrap();
        decide(store.get(&ex, &cid), now)
    };
    match decision {
        IdemDecision::Cached => {
            let cached = {
                let store = st.idem.lock().unwrap();
                store
                    .get(&ex, &cid)
                    .and_then(|r| r.receipt.clone())
                    .unwrap_or(Value::Null)
            };
            let mut body = cached;
            body["duplicate"] = json!(true);
            body["client_order_id"] = json!(cid);
            return Ok(Json(body));
        }
        IdemDecision::Reconcile => {
            match readonly_client
                .find_order_by_client_id(&order.symbol, &cid)
                .await
            {
                Ok(Some(existing)) => {
                    let receipt = serde_json::to_value(&existing).unwrap_or(Value::Null);
                    {
                        let mut store = st.idem.lock().unwrap();
                        store.set_success(&ex, &cid, receipt, now);
                    }
                    st.save_idem();
                    let body = json!({
                        "ok": true,
                        "exchange": ex,
                        "receipt": existing,
                        "client_order_id": cid,
                        "duplicate": true,
                        "recovered": true,
                    });
                    return Ok(Json(body));
                }
                Ok(None) => {
                    return Err(bad("该单号条件单状态未知，请先在交易所核对或稍后重试"));
                }
                Err(e) => return Err(map_futures_err(e, &ex)),
            }
        }
        IdemDecision::Allow => {}
    }

    // Binance：触发价走 tickSize；指定数量走 stepSize / 上下限 / 最小名义。全仓平仓不传数量，
    // 仅校验触发价精度。规则拉取失败保守阻止，避免发出必然被拒或精度错误的单。
    let filters = readonly_client
        .exchange_filters(&order.symbol)
        .await
        .map_err(|_| {
            (
                StatusCode::BAD_GATEWAY,
                Json(json!({
                    "error": "无法获取交易对精度规则，已阻止条件单",
                    "exchange": ex,
                })),
            )
        })?;
    if order.close_position {
        if filters.tick_size > 0.0 {
            let rem = order.trigger_price / filters.tick_size;
            if (rem - rem.round()).abs() > 1e-9 {
                return Err(bad(format!(
                    "触发价格 {} 不是最小价格变动 tickSize {} 的整数倍",
                    order.trigger_price, filters.tick_size
                )));
            }
        }
    } else {
        validate_order_precision(
            order.trigger_price,
            order.qty,
            filters.tick_size,
            filters.step_size,
            filters.min_qty,
            filters.max_qty,
            filters.min_notional,
        )
        .map_err(bad)?;
    }

    // 风控：按条件单名义校验；全仓平仓单名义由交易所按整仓处理，本地按 0 口径提交。
    let (risk_enabled, max_position_notional, daily_limit) = {
        let rm = st.risk.lock().unwrap();
        (
            rm.is_enabled(),
            rm.limits().max_position_notional,
            rm.limits().max_daily_loss,
        )
    };
    let positions = match readonly_client.positions().await {
        Ok(p) => p,
        Err(e) => {
            if risk_enabled && max_position_notional > 0.0 {
                return Err((
                    StatusCode::BAD_GATEWAY,
                    Json(json!({
                        "error": "无法读取真实持仓以校验持仓名义价值，已阻止条件单；请稍后重试。",
                        "exchange": ex,
                    })),
                ));
            }
            let _ = e;
            Vec::new()
        }
    };
    let position_notional: f64 = positions
        .iter()
        .map(|p| p.position_amt.abs() * p.mark_price)
        .sum();
    let now_ms = now as u64 * 1000;
    let realized_pnl_today = match readonly_client.realized_pnl_today(now_ms).await {
        Ok(p) => p,
        Err(e) => {
            if risk_enabled && daily_limit > 0.0 {
                return Err((
                    StatusCode::BAD_GATEWAY,
                    Json(json!({
                        "error": "无法读取当日已实现盈亏以校验日亏限额，已阻止条件单",
                        "exchange": ex,
                    })),
                ));
            }
            let _ = e;
            0.0
        }
    };
    let account = Account::new(position_notional, realized_pnl_today);
    if let Err(e) = st.risk.lock().unwrap().approve(input.notional, &account) {
        let rejection = e.rejection();
        st.notify(NotifyLevel::Error, "风控拦截", rejection.message);
        return Err((
            StatusCode::from_u16(rejection.status).unwrap_or(StatusCode::FORBIDDEN),
            Json(json!({
                "ok": false,
                "risk_blocked": true,
                "error": rejection.message,
                "risk_error": format!("{e:?}"),
                "order_notional": input.notional,
            })),
        ));
    }

    let trade_client = FutClient::build(&ex, &cred, true)?;

    // 下单前落 in_flight（持久化）：响应丢失 / 超时也能在下次提交时按单号对账。
    {
        let mut store = st.idem.lock().unwrap();
        let rec = IdemRecord::new(
            &ex,
            &order.symbol,
            &cid,
            &order.side,
            order.qty,
            order.trigger_price,
            &order.position_side,
            order.reduce_only,
            now,
        );
        store.upsert(rec);
    }
    st.save_idem();

    // 条件单本地记录：先落 Pending；提交结果通过状态机迁移，失败 / 超时不臆造成交。
    let mut cond = ConditionalOrder::new(
        cid.clone(),
        ex.clone(),
        order.symbol.clone(),
        order.side.clone(),
        order.kind.as_str().to_string(),
        order.trigger_price,
        order.limit_price,
        order.qty,
        CondStatus::Pending,
        Some(cid.clone()),
        order.reduce_only,
        order.position_side.clone(),
        now,
    );
    {
        let mut tstore = st.triggers.lock().unwrap();
        tstore.upsert(cond.clone());
    }
    st.save_triggers();

    let mut order_with_cid = order.clone();
    order_with_cid.client_order_id = Some(cid.clone());
    let receipt = match trade_client.place_trigger_order(&order_with_cid).await {
        Ok(r) => r,
        Err(ExchangeError::Unsupported(_)) => {
            {
                let mut store = st.idem.lock().unwrap();
                store.set_status(&ex, &cid, IdemStatus::Failed, now);
            }
            st.save_idem();
            cond.status =
                transition(cond.status, CondEvent::Reject).unwrap_or(CondStatus::Rejected);
            cond.failure_reason = Some("该交易所条件单暂未适配（触发单字段需联网核对）".into());
            cond.updated_at = now;
            {
                let mut tstore = st.triggers.lock().unwrap();
                tstore.upsert(cond);
            }
            st.save_triggers();
            st.notify(
                NotifyLevel::Error,
                "条件单未适配",
                &format!("{ex} 条件单暂未适配（触发单字段需联网核对）。"),
            );
            return Err(trigger_unsupported(&ex));
        }
        Err(e) => {
            // 交易所明确拒绝 / 本地校验失败 → Rejected；超时 / 连接 / 鉴权 / 限流等结果未知
            // 保持 Unknown，留给下次对账，不盲目重发。
            let rejected = matches!(&e, ExchangeError::Api { .. } | ExchangeError::Invalid(_));
            let ev = if rejected {
                CondEvent::Reject
            } else {
                CondEvent::Timeout
            };
            let next = transition(cond.status, ev).unwrap_or(if rejected {
                CondStatus::Rejected
            } else {
                CondStatus::Unknown
            });
            cond.status = next;
            cond.last_error = Some(e.to_string());
            cond.updated_at = now;
            {
                let mut tstore = st.triggers.lock().unwrap();
                tstore.upsert(cond);
            }
            st.save_triggers();
            {
                let mut store = st.idem.lock().unwrap();
                let status = match &e {
                    ExchangeError::Api { .. } | ExchangeError::Invalid(_) => IdemStatus::Failed,
                    _ => IdemStatus::InFlight,
                };
                store.set_status(&ex, &cid, status, now);
            }
            st.save_idem();
            let level = if rejected {
                NotifyLevel::Error
            } else {
                NotifyLevel::Warn
            };
            let title = if rejected {
                "条件单提交被拒"
            } else {
                "条件单状态未知"
            };
            st.notify(
                level,
                title,
                &format!("{} {} 条件单结果：{e}", ex, order.symbol),
            );
            return Err(map_futures_err(e, &ex));
        }
    };

    cond.status = transition(cond.status, CondEvent::SubmitOk).unwrap_or(CondStatus::Pending);
    cond.exchange_order_id = Some(receipt.order_id.clone());
    cond.updated_at = now;
    {
        let mut tstore = st.triggers.lock().unwrap();
        tstore.upsert(cond.clone());
    }
    st.save_triggers();
    st.logger
        .trigger_status(&cond.id, cond.status.as_str(), &cond.symbol, &cond.exchange);
    st.notify(
        NotifyLevel::Info,
        "条件单已提交",
        &format!(
            "{} {} 触发价 {} 条件单已下发交易所。",
            ex, order.symbol, order.trigger_price
        ),
    );

    let body = json!({
        "ok": true,
        "exchange": ex,
        "receipt": receipt,
        "client_order_id": cid,
        "duplicate": false,
        "order_notional": input.notional,
        "kind": order.kind.as_str(),
        "close_position": order.close_position,
        "note": "条件单触发后的成交价格 / 数量以交易所撮合为准；本轮未实现条件单列表查询与在线改单。",
    });
    {
        let mut store = st.idem.lock().unwrap();
        store.set_success(&ex, &cid, body.clone(), now);
    }
    st.save_idem();
    ok(body)
}

#[derive(Deserialize, Default)]
struct TriggerListQ {
    exchange: Option<String>,
    symbol: Option<String>,
    status: Option<String>,
    limit: Option<usize>,
    cursor: Option<String>,
    /// 是否对活跃 / 未知记录发起 best-effort 对账（只读反查交易所委托）。
    reconcile: Option<bool>,
}

/// 条件单本地列表：按交易所 / 交易对 / 状态过滤 + 分页；`reconcile=true` 时 best-effort
/// 反查交易所委托并更新状态与成交汇总。Gate / OKX 返回 `supports_trigger:false` 与空列表，
/// 不产生任何下单 / 撤单请求。
async fn account_futures_triggers(
    State(st): State<AppState>,
    Query(q): Query<TriggerListQ>,
) -> ApiResult {
    let ex = q
        .exchange
        .clone()
        .unwrap_or_else(|| "binance".to_string())
        .trim()
        .to_ascii_lowercase();
    let cred = require_cred(&st, &ex)?;
    let supported = ex == "binance";
    let status = q.status.as_deref().and_then(CondStatus::parse);
    let filter = TriggerFilter {
        exchange: Some(ex.clone()),
        symbol: q.symbol.clone(),
        status,
        limit: q.limit.unwrap_or(0),
        cursor: q.cursor.clone(),
    };

    let mut degraded = false;
    let want_reconcile = supported && q.reconcile.unwrap_or(false);
    if want_reconcile {
        let readonly_client = FutClient::build(&ex, &cred, false)?;
        let now = now_secs();
        let active = {
            let tstore = st.triggers.lock().unwrap();
            tstore.active_records()
        };
        for mut rec in active {
            let cid = match rec.client_order_id.as_deref() {
                Some(c) if !c.is_empty() => c.to_string(),
                _ => continue,
            };
            match readonly_client
                .find_order_by_client_id(&rec.symbol, &cid)
                .await
            {
                Ok(Some(order)) => {
                    let prev = rec.status;
                    rec.reconcile_from_order(&order, now);
                    rec.last_error = None;
                    rec.updated_at = now;
                    if rec.status != prev {
                        let (level, title) = match rec.status {
                            CondStatus::Filled => (NotifyLevel::Info, "条件单已成交"),
                            CondStatus::PartiallyFilled => (NotifyLevel::Info, "条件单部分成交"),
                            CondStatus::Canceled => (NotifyLevel::Info, "条件单已撤"),
                            CondStatus::CancelFailed => (NotifyLevel::Error, "条件单撤单失败"),
                            CondStatus::Unknown => (NotifyLevel::Warn, "条件单状态未知"),
                            _ => continue,
                        };
                        st.notify(
                            level,
                            title,
                            &format!("{} {} 条件单当前状态：{:?}。", ex, rec.symbol, rec.status),
                        );
                    }
                    let mut tstore = st.triggers.lock().unwrap();
                    tstore.upsert(rec);
                }
                // 查不到：保留原状态，不臆造成交；等待下次对账。
                Ok(None) => {}
                Err(e) => {
                    degraded = true;
                    rec.last_error = Some(e.to_string());
                    rec.updated_at = now;
                    let mut tstore = st.triggers.lock().unwrap();
                    tstore.upsert(rec);
                }
            }
        }
        st.save_triggers();
    }

    let (records, total, next_cursor) = {
        let tstore = st.triggers.lock().unwrap();
        tstore.list(&filter)
    };
    ok(json!({
        "exchange": ex,
        "supports_trigger": supported,
        "reconciled": want_reconcile,
        "degraded": degraded,
        "records": if supported { records } else { Vec::new() },
        "total": if supported { total } else { 0 },
        "next_cursor": if supported { next_cursor } else { None::<String> },
        "note": if supported {
            "条件单触发后的成交价格 / 数量以交易所撮合为准；状态未知表示回报延迟或超时，需到交易所核对。"
        } else {
            "该交易所条件单暂未适配（触发单字段需联网核对）；可改用限价 / 市价手动平仓，或撤旧单后重新下单。"
        },
    }))
}

/// 按需对账查询参数：`exchange` 选择交易所；`apply` 取值 `none`（只读）/ `local`（仅本地
/// 安全修正）/ `auto`（`local` 的兼容别名）；缺省时跟随 `auto_apply_local` 设置。
#[derive(Deserialize, Default)]
struct ReconcileQ {
    exchange: Option<String>,
    apply: Option<String>,
}

/// 本地修正模式：`None` 纯只读；`Local` 仅更新本地记录 / 快照 / 幂等状态，不发起交易所写请求。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ApplyMode {
    None,
    Local,
}

/// 解析 `apply` 查询参数；未显式指定时跟随 `auto_apply_local` 设置。
fn resolve_apply(param: &Option<String>, auto_apply_local: bool) -> ApplyMode {
    match param.as_deref() {
        Some("none") => ApplyMode::None,
        Some("local") | Some("auto") => ApplyMode::Local,
        _ => {
            if auto_apply_local {
                ApplyMode::Local
            } else {
                ApplyMode::None
            }
        }
    }
}

fn idem_status_str(status: IdemStatus) -> &'static str {
    match status {
        IdemStatus::InFlight => "in_flight",
        IdemStatus::Success => "success",
        IdemStatus::Failed => "failed",
    }
}

/// 对账计划的本地安全修正：仅更新幂等记录与条件单本地状态；不发起任何交易所写请求。
/// 返回（被修正的本地记录条数，逐条审计记录）。超时 / Unknown / 冲突复核条目不会被自动推进。
#[allow(clippy::too_many_arguments)]
fn apply_reconcile_plan(
    st: &AppState,
    exchange: &str,
    plan: &ReconcilePlan,
    exchange_orders: &[FuturesOrder],
    now: i64,
    report_id: Option<&str>,
    source: &str,
) -> (usize, Vec<ReconcileAuditEntry>) {
    let mut applied = 0;
    let mut audits: Vec<ReconcileAuditEntry> = Vec::new();
    let exch_by_id: std::collections::HashMap<&str, &FuturesOrder> = exchange_orders
        .iter()
        .filter(|o| !o.order_id.is_empty())
        .map(|o| (o.order_id.as_str(), o))
        .collect();

    {
        let mut idem = st.idem.lock().unwrap();
        for o in &plan.orders {
            match o.action {
                OrderActionKind::MarkFilled => {
                    let before = idem
                        .get(exchange, &o.client_order_id)
                        .map(|r| (r.status, r.symbol.clone()));
                    let receipt = json!({
                        "order_id": o.exchange_order_id,
                        "executed_qty": o.executed_qty,
                        "avg_price": o.avg_price,
                    });
                    idem.set_success(exchange, &o.client_order_id, receipt, now);
                    let (before_status, symbol) = before
                        .map(|(s, sym)| (idem_status_str(s).to_string(), sym))
                        .unwrap_or_else(|| ("—".to_string(), o.symbol.clone()));
                    audits.push(ReconcileAuditEntry {
                        ts: now,
                        exchange: exchange.to_string(),
                        source: source.to_string(),
                        report_id: report_id.map(|s| s.to_string()),
                        client_order_id: Some(o.client_order_id.clone()),
                        symbol,
                        record_kind: "idem_order".to_string(),
                        field: "status".to_string(),
                        before: before_status,
                        after: "success".to_string(),
                        reason: o.detail.clone(),
                        action: order_action_key(o.action).to_string(),
                    });
                    applied += 1;
                }
                OrderActionKind::MarkRejected => {
                    let before = idem
                        .get(exchange, &o.client_order_id)
                        .map(|r| (r.status, r.symbol.clone()));
                    idem.set_status(exchange, &o.client_order_id, IdemStatus::Failed, now);
                    let (before_status, symbol) = before
                        .map(|(s, sym)| (idem_status_str(s).to_string(), sym))
                        .unwrap_or_else(|| ("—".to_string(), o.symbol.clone()));
                    audits.push(ReconcileAuditEntry {
                        ts: now,
                        exchange: exchange.to_string(),
                        source: source.to_string(),
                        report_id: report_id.map(|s| s.to_string()),
                        client_order_id: Some(o.client_order_id.clone()),
                        symbol,
                        record_kind: "idem_order".to_string(),
                        field: "status".to_string(),
                        before: before_status,
                        after: "failed".to_string(),
                        reason: o.detail.clone(),
                        action: order_action_key(o.action).to_string(),
                    });
                    applied += 1;
                }
                OrderActionKind::Conflict => {
                    if let Some(rec) = idem.get(exchange, &o.client_order_id).cloned() {
                        let before = format!("{}", rec.degraded);
                        let symbol = rec.symbol.clone();
                        let mut rec = rec;
                        rec.degraded = true;
                        rec.updated_at = now;
                        idem.upsert(rec);
                        audits.push(ReconcileAuditEntry {
                            ts: now,
                            exchange: exchange.to_string(),
                            source: source.to_string(),
                            report_id: report_id.map(|s| s.to_string()),
                            client_order_id: Some(o.client_order_id.clone()),
                            symbol,
                            record_kind: "idem_order".to_string(),
                            field: "degraded".to_string(),
                            before,
                            after: "true".to_string(),
                            reason: o.detail.clone(),
                            action: order_action_key(o.action).to_string(),
                        });
                        applied += 1;
                    }
                }
                // 部分成交 / 已撤 / 待确认 / 未知：幂等记录保持 InFlight，等待后续对账证据。
                _ => {}
            }
        }
    }

    {
        let mut tstore = st.triggers.lock().unwrap();
        for t in &plan.triggers {
            let Some(order) = t
                .exchange_order_id
                .as_deref()
                .and_then(|id| exch_by_id.get(id).copied())
            else {
                continue;
            };
            let Some(cid) = t.client_order_id.as_deref() else {
                continue;
            };
            let Some(mut rec) = tstore.get(exchange, cid).cloned() else {
                continue;
            };
            let before_status = rec.status.as_str().to_string();
            let symbol = rec.symbol.clone();
            rec.reconcile_from_order(order, now);
            rec.last_error = None;
            rec.updated_at = now;
            tstore.upsert(rec);
            if before_status != t.suggested_status {
                audits.push(ReconcileAuditEntry {
                    ts: now,
                    exchange: exchange.to_string(),
                    source: source.to_string(),
                    report_id: report_id.map(|s| s.to_string()),
                    client_order_id: Some(cid.to_string()),
                    symbol,
                    record_kind: "trigger".to_string(),
                    field: "status".to_string(),
                    before: before_status,
                    after: t.suggested_status.clone(),
                    reason: t.detail.clone(),
                    action: "trigger_status".to_string(),
                });
            }
            applied += 1;
        }
    }

    (applied, audits)
}

/// 对账编排服务：只读拉取 → 本地快照比对 → 报告；`apply=true` 仅修正本地状态。
///
/// 网络 / 鉴权 / 超时错误不覆盖本地状态；不调用下单 / 撤单 / 改单。
/// 测试可通过 [`ReconcileSource`] 注入预设结果，生产入口为 [`FutClient`]。
async fn run_reconciliation(
    st: &AppState,
    source: &ReconcileSource,
    exchange: &str,
    mode: ApplyMode,
    source_tag: &str,
    now: i64,
) -> ReconcileReport {
    let orders_pull = (source.pull_orders)().await;
    let positions_pull = (source.pull_positions)().await;
    let (exchange_orders, exchange_positions, pull_error) = match (orders_pull, positions_pull) {
        (Ok(orders), Ok(positions)) => (orders, positions, None),
        (Err(e), _) | (_, Err(e)) => (Vec::new(), Vec::new(), Some(e.to_string())),
    };
    let reachable = pull_error.is_none();

    let local_orders: Vec<LocalOrder> = {
        let store = st.idem.lock().unwrap();
        store
            .all_records()
            .iter()
            .map(LocalOrder::from_idem)
            .collect()
    };
    let local_triggers = { st.triggers.lock().unwrap().active_records() };

    let plan = run_reconcile(
        &local_orders,
        &[],
        &local_triggers,
        &exchange_orders,
        &exchange_positions,
        reachable,
    );
    let plan_clone = plan.clone();
    let mut report = build_report(
        plan_clone,
        &local_orders,
        &local_triggers,
        &exchange_orders,
        exchange,
        now,
        pull_error.as_deref(),
    );

    let report_id = report.generated_at.to_string();
    let mut applied = 0;
    match mode {
        ApplyMode::Local => {
            let (n, audits) = apply_reconcile_plan(
                st,
                exchange,
                &plan,
                &exchange_orders,
                now,
                Some(&report_id),
                source_tag,
            );
            applied = n;
            if !audits.is_empty() {
                st.append_reconcile_audit(&audits);
            }
            report.notes.push(format!(
                "本地自动修正应用记录数：{applied}（仅本地状态；未发起下单 / 撤单 / 改单；审计 {} 条）",
                audits.len()
            ));
            st.save_idem();
            st.save_triggers();
        }
        ApplyMode::None => {
            report.notes.push(
                "本次为只读对账：未写回本地存储；如需应用本地安全修正，使用 apply=local（仍不触发任何交易所写操作）"
                    .to_string(),
            );
        }
    }

    if let Err(e) = save_report(&st.data_dir, &report) {
        eprintln!("对账报告写入失败（不阻断查询）: {e}");
    }

    {
        let mut rt = st.reconcile.lock().unwrap();
        rt.last_at = Some(now);
        rt.applied_count = applied;
        if reachable {
            rt.last_status = "ok".to_string();
            rt.last_error = None;
        } else {
            rt.last_status = "error".to_string();
            rt.last_error = pull_error;
        }
    }

    report
}

/// 按需对账：拉取交易所挂单 / 持仓，与本地幂等记录、条件单比对并生成报告。
///
/// 模式由 `apply=none|local|auto` 或 `auto_apply_local` 设置决定；本地修正仅更新本地记录 /
/// 快照 / 幂等状态，不调用下单 / 撤单 / 改单；冲突、超时、未知条目保持待人工确认。
async fn account_reconcile(State(st): State<AppState>, Query(q): Query<ReconcileQ>) -> ApiResult {
    let ex = q
        .exchange
        .clone()
        .unwrap_or_else(|| "binance".to_string())
        .trim()
        .to_ascii_lowercase();
    let cred = require_cred(&st, &ex)?;
    let client = Arc::new(FutClient::build(&ex, &cred, false)?);
    let source = FutClient::reconcile_source(client);
    let now = now_secs();
    let auto_apply_local = st.reconcile.lock().unwrap().auto_apply_local;
    let mode = resolve_apply(&q.apply, auto_apply_local);
    let report = run_reconciliation(&st, &source, &ex, mode, "on_demand", now).await;
    ok(json!(report))
}

/// 定时对账间隔 / 自动应用开关 / 最近一次运行状态查询。
async fn get_reconcile_settings(State(st): State<AppState>) -> ApiResult {
    let rt = st.reconcile.lock().unwrap();
    ok(json!({
        "interval_secs": rt.interval_secs,
        "auto_apply_local": rt.auto_apply_local,
        "last_at": rt.last_at,
        "last_status": rt.last_status,
        "last_error": rt.last_error,
        "applied_count": rt.applied_count,
    }))
}

#[derive(Deserialize, Default)]
struct ReconcileSettingsReq {
    interval_secs: Option<u64>,
    auto_apply_local: Option<bool>,
}

/// 更新定时对账间隔与本地自动应用开关；`interval_secs=0` 关闭后台任务。后台任务始终只读。
async fn set_reconcile_settings(
    State(st): State<AppState>,
    Json(req): Json<ReconcileSettingsReq>,
) -> ApiResult {
    {
        let mut rt = st.reconcile.lock().unwrap();
        if let Some(secs) = req.interval_secs {
            rt.interval_secs = secs;
            if secs == 0 {
                rt.last_status = "disabled".to_string();
            } else if rt.last_status == "disabled" {
                rt.last_status = "idle".to_string();
            }
        }
        if let Some(a) = req.auto_apply_local {
            rt.auto_apply_local = a;
        }
    }
    st.save_settings();
    let rt = st.reconcile.lock().unwrap();
    ok(json!({
        "interval_secs": rt.interval_secs,
        "auto_apply_local": rt.auto_apply_local,
        "last_at": rt.last_at,
        "last_status": rt.last_status,
        "last_error": rt.last_error,
        "applied_count": rt.applied_count,
    }))
}

/// 对账审计记录查询（最近 `limit` 条，默认 100，上限 500）。
#[derive(Deserialize, Default)]
struct ReconcileAuditQ {
    limit: Option<usize>,
}

async fn list_reconcile_audit(
    State(st): State<AppState>,
    Query(q): Query<ReconcileAuditQ>,
) -> ApiResult {
    let limit = q.limit.unwrap_or(100).clamp(1, 500);
    ok(json!(st.read_reconcile_audit(limit)))
}

/// 后台只读对账循环：间隔为 0 时低频轮询配置；开启后只拉取挂单 / 持仓并生成报告，
/// 不应用本地修正、不发起任何交易所写请求。连续失败按间隔指数退避，封顶 30 分钟。
const RECON_BACKOFF_CAP_SECS: u64 = 1800;

async fn reconcile_background(state: Arc<AppState>) {
    let mut failures: u32 = 0;
    loop {
        let interval = { state.reconcile.lock().unwrap().interval_secs };
        if interval == 0 {
            tokio::time::sleep(std::time::Duration::from_secs(30)).await;
            failures = 0;
            continue;
        }

        tokio::time::sleep(std::time::Duration::from_secs(interval.max(30))).await;

        let exchange = {
            state
                .credentials
                .lock()
                .unwrap()
                .list_masked()
                .first()
                .map(|c| c.exchange.clone())
        };
        let Some(exchange) = exchange else {
            state.reconcile.lock().unwrap().last_status = "idle".to_string();
            continue;
        };

        let source = match state.credentials.lock().unwrap().get(&exchange) {
            Some(cred) => match FutClient::build(&exchange, &cred, false) {
                Ok(client) => Some(FutClient::reconcile_source(Arc::new(client))),
                Err((_, body)) => {
                    let msg = body["error"]
                        .as_str()
                        .unwrap_or("客户端初始化失败")
                        .to_string();
                    let mut rt = state.reconcile.lock().unwrap();
                    rt.last_status = "error".to_string();
                    rt.last_error = Some(msg);
                    None
                }
            },
            None => None,
        };

        let Some(source) = source else {
            failures += 1;
            let backoff = interval
                .saturating_mul(2u64.saturating_pow(failures.min(5)))
                .min(RECON_BACKOFF_CAP_SECS);
            tokio::time::sleep(std::time::Duration::from_secs(backoff.max(30))).await;
            continue;
        };

        let now = now_secs();
        let report = run_reconciliation(
            &state,
            &source,
            &exchange,
            ApplyMode::None,
            "scheduled",
            now,
        )
        .await;
        if report.reachable {
            failures = 0;
        } else {
            failures += 1;
            state
                .logger
                .degraded("reconcile", "对账上游暂不可达，继续退避重试");
            let backoff = interval
                .saturating_mul(2u64.saturating_pow(failures.min(5)))
                .min(RECON_BACKOFF_CAP_SECS);
            tokio::time::sleep(std::time::Duration::from_secs(backoff.max(30))).await;
        }
    }
}

async fn log_api_request(State(st): State<AppState>, req: Request<Body>, next: Next) -> Response {
    st.logger
        .api_request(req.method().as_str(), req.uri().path(), None);
    next.run(req).await
}

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/", get(index))
        .route("/terminal", get(terminal_page))
        .route("/terminal.html", get(terminal_page))
        .route("/static/{*path}", get(static_asset))
        .route("/api/health", get(health))
        .route("/api/sources/mt5/status", get(mt5_source_status))
        .route("/api/mt5/config", post(mt5_config_save))
        .route("/api/market/klines", get(market_klines))
        .route("/api/cards", get(list_cards).post(add_card))
        .route("/api/cards/clear", post(cards_clear))
        .route("/api/cards/{id}", delete(delete_card))
        .route("/api/cards/{id}/note", post(card_note))
        .route("/api/cards/{id}/archive", post(card_archive))
        .route("/api/trades", get(list_trades))
        .route("/api/trades/summary", get(trades_summary))
        .route("/api/paper/state", get(paper_state))
        .route("/api/review", get(review_state))
        .route("/api/review/clear", post(review_clear))
        .route("/api/recovery/status", get(recovery_status))
        .route("/api/recovery/refresh", post(recovery_refresh))
        .route("/api/mode", get(get_mode).post(set_mode))
        .route("/api/rules", get(get_rules).post(set_rules))
        .route("/api/risk", get(get_risk).post(set_risk))
        .route(
            "/api/account/notifications",
            get(get_notifications).post(set_notifications),
        )
        .route("/api/backtest", post(run_backtest))
        .route("/api/live/start", post(live_start))
        .route("/api/live/stop", post(live_stop))
        .route("/api/live/status", get(live_status))
        .route("/api/live/sources", get(live_sources))
        .route("/api/ai/decide", post(ai_decide))
        .route("/api/ai/analyze", post(ai_analyze))
        .route("/api/ai/config", get(ai_config_get).post(ai_config_save))
        .route("/api/ai/history", get(ai_history))
        .route("/api/ai/history/clear", post(ai_history_clear))
        .route("/api/orders/manual", post(manual_order))
        .route("/api/orders/preview", post(order_preview))
        .route("/api/trades/{id}/amend", post(amend_trade))
        .route("/api/trades/{id}/close", post(close_trade))
        .route(
            "/api/account/credentials",
            get(account_credentials_list).post(account_credentials_save),
        )
        .route(
            "/api/account/credentials/{exchange}",
            delete(account_credentials_delete),
        )
        .route("/api/account/futures", get(account_futures))
        .route("/api/account/futures/history", get(account_futures_history))
        .route("/api/account/futures/cancel", post(account_futures_cancel))
        .route("/api/account/futures/order", post(account_futures_order))
        .route("/api/account/futures/amend", post(account_futures_amend))
        .route(
            "/api/account/futures/trigger",
            post(account_futures_trigger),
        )
        .route(
            "/api/account/futures/triggers",
            get(account_futures_triggers),
        )
        .route(
            "/api/account/futures/settings",
            get(account_futures_settings),
        )
        .route(
            "/api/account/futures/leverage",
            post(account_futures_leverage),
        )
        .route("/api/account/futures/margin", post(account_futures_margin))
        .route(
            "/api/account/futures/position-mode",
            post(account_futures_position_mode),
        )
        .route("/api/account/reconcile", post(account_reconcile))
        .route(
            "/api/account/reconcile/settings",
            get(get_reconcile_settings).post(set_reconcile_settings),
        )
        .route("/api/account/reconcile/audit", get(list_reconcile_audit))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            log_api_request,
        ))
        .with_state(state)
}

/// 默认数据目录：`SET_DATA_DIR` > Windows `%APPDATA%/SET` > `~/.set`。
pub fn default_data_dir() -> PathBuf {
    if let Some(p) = std::env::var_os("SET_DATA_DIR") {
        return PathBuf::from(p);
    }
    #[cfg(windows)]
    if let Some(appdata) = std::env::var_os("APPDATA") {
        return PathBuf::from(appdata).join("SET");
    }
    if let Some(home) = std::env::var_os("HOME") {
        return PathBuf::from(home).join(".set");
    }
    PathBuf::from(".set")
}

/// 启动 Web 控制台。
pub async fn serve(data_dir: PathBuf, addr: &str) -> std::io::Result<()> {
    std::fs::create_dir_all(&data_dir)?;
    let state = Arc::new(AppState::load(data_dir));
    state.logger.startup();
    let app = router(state.as_ref().clone());
    tokio::spawn(reconcile_background(state.clone()));
    let listener = tokio::net::TcpListener::bind(addr).await?;
    eprintln!("SET 控制台已启动: http://{addr}");
    let result = axum::serve(listener, app)
        .await
        .map_err(std::io::Error::other);
    state.logger.shutdown();
    result
}

/// 在随机本地端口启动控制台（供 Tauri 桌面壳使用），返回实际端口。
///
/// 服务在当前 tokio runtime 上后台运行；调用方需保证 runtime 存活。
/// `notifier` 为桌面壳注入的通知出口；`None` 使用 no-op sink。
pub async fn start_ephemeral(
    data_dir: PathBuf,
    notifier: Option<Arc<dyn NotifySink>>,
) -> std::io::Result<u16> {
    std::fs::create_dir_all(&data_dir)?;
    let state = Arc::new(AppState::load_with(data_dir, notifier));
    state.logger.startup();
    let app = router(state.as_ref().clone());
    tokio::spawn(reconcile_background(state));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    tokio::spawn(async move {
        if let Err(e) = axum::serve(listener, app).await {
            eprintln!("SET Web 服务退出: {e}");
        }
    });
    Ok(port)
}

#[cfg(test)]
mod paper_broker_loop_tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("set_paper_loop_{}_{}", tag, std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[tokio::test]
    async fn manual_order_fills_closes_and_syncs_journal_pnl() {
        let dir = temp_dir("manual-close");
        let st = AppState::load(dir.clone());
        let order_req = ManualOrderReq {
            symbol: "BTC/USDT".to_string(),
            side: "long".to_string(),
            kind: Some("market".to_string()),
            qty: 0.1,
            entry: 100.0,
            sl: Some(95.0),
            tp1: Some(110.0),
            tp2: None,
            client_order_id: None,
        };
        let Json(order_value) = manual_order(State(st.clone()), Json(order_req))
            .await
            .expect("manual order should succeed");
        assert_eq!(order_value["status"], "filled");
        assert!(order_value["record"].is_object());

        {
            let broker = st.paper.lock().unwrap();
            assert!(broker.has_position());
            assert_eq!(broker.fills.len(), 1);
            assert_eq!(broker.pending_count(), 0);
        }

        let close_req = CloseTradeReq {
            exit_price: Some(105.0),
            outcome: Some("测试平仓".to_string()),
        };
        let Json(close_value) = close_trade(State(st.clone()), Path(1u64), Json(close_req))
            .await
            .expect("manual close should succeed");
        assert!(close_value["exit"].is_object());

        {
            let broker = st.paper.lock().unwrap();
            assert!(!broker.has_position());
            assert_eq!(broker.exits.len(), 1);
            assert_eq!(broker.open_qty(), 0.0);
        }
        {
            let journal = st.journal.lock().unwrap();
            let record = journal.records().first().expect("journal record exists");
            assert!(record.is_closed());
            assert!(record.net_r.is_some());
            assert_eq!(journal.summary().closed, 1);
        }

        let Json(state_value) = paper_state(State(st.clone()))
            .await
            .expect("paper state should succeed");
        assert_eq!(state_value["summary"]["closed"], 1);
        assert_eq!(state_value["pending_count"], 0);
        assert!(state_value["realized_net_r"].is_number());

        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn manual_order_risk_reject_records_rejected_review() {
        let dir = temp_dir("review-risk");
        let st = AppState::load(dir.clone());
        st.risk.lock().unwrap().kill();
        let order_req = ManualOrderReq {
            symbol: "BTC/USDT".to_string(),
            side: "long".to_string(),
            kind: Some("market".to_string()),
            qty: 0.1,
            entry: 100.0,
            sl: Some(95.0),
            tp1: Some(110.0),
            tp2: None,
            client_order_id: None,
        };
        let result = manual_order(State(st.clone()), Json(order_req)).await;
        assert!(result.is_err(), "风控拦截应返回错误");

        let Json(review) = review_state(State(st.clone())).await.expect("review ok");
        assert_eq!(review["summary"]["rejected"], 1);
        assert_eq!(review["records"][0]["status"], "rejected");
        assert_eq!(review["records"][0]["reject_kind"], "risk");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn manual_order_filled_and_closed_review_lifecycle() {
        let dir = temp_dir("review-lifecycle");
        let st = AppState::load(dir.clone());
        let order_req = ManualOrderReq {
            symbol: "BTC/USDT".to_string(),
            side: "long".to_string(),
            kind: Some("market".to_string()),
            qty: 0.1,
            entry: 100.0,
            sl: Some(95.0),
            tp1: Some(110.0),
            tp2: None,
            client_order_id: None,
        };
        let Json(order_value) = manual_order(State(st.clone()), Json(order_req))
            .await
            .expect("manual order should succeed");
        assert_eq!(order_value["status"], "filled");

        let Json(review) = review_state(State(st.clone())).await.expect("review ok");
        assert_eq!(review["summary"]["filled"], 1);
        assert_eq!(review["records"][0]["status"], "filled");
        assert_eq!(review["records"][0]["order_id"], 1);

        let close_req = CloseTradeReq {
            exit_price: Some(105.0),
            outcome: Some("测试平仓".to_string()),
        };
        let _ = close_trade(State(st.clone()), Path(1u64), Json(close_req))
            .await
            .expect("close should succeed");

        let Json(review) = review_state(State(st.clone())).await.expect("review ok");
        assert_eq!(review["summary"]["closed"], 1);
        assert_eq!(review["records"][0]["status"], "closed");
        assert!(review["records"][0]["net_r"].is_number());

        // 重启后复盘账本保留。
        let st2 = AppState::load(dir.clone());
        let Json(review2) = review_state(State(st2)).await.expect("review ok");
        assert_eq!(review2["summary"]["closed"], 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn review_clear_resets_and_persists_empty() {
        let dir = temp_dir("review-clear");
        let st = AppState::load(dir.clone());
        let order_req = ManualOrderReq {
            symbol: "BTC/USDT".to_string(),
            side: "long".to_string(),
            kind: Some("market".to_string()),
            qty: 0.1,
            entry: 100.0,
            sl: Some(95.0),
            tp1: Some(110.0),
            tp2: None,
            client_order_id: None,
        };
        let _ = manual_order(State(st.clone()), Json(order_req))
            .await
            .expect("order ok");
        let Json(before) = review_state(State(st.clone())).await.expect("review ok");
        assert_eq!(before["summary"]["total"], 1);

        let Json(_) = review_clear(State(st.clone())).await.expect("clear ok");
        let Json(after) = review_state(State(st.clone())).await.expect("review ok");
        assert_eq!(after["summary"]["total"], 0);

        let st2 = AppState::load(dir.clone());
        let Json(reloaded) = review_state(State(st2)).await.expect("review ok");
        assert_eq!(reloaded["summary"]["total"], 0);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn sim_bar_advances_paper_broker_and_syncs_stop_exit() {
        let dir = temp_dir("sim-advance");
        let st = AppState::load(dir.clone());
        let order_req = ManualOrderReq {
            symbol: "ETH/USDT".to_string(),
            side: "short".to_string(),
            kind: Some("limit".to_string()),
            qty: 0.2,
            entry: 3000.0,
            sl: Some(3050.0),
            tp1: Some(2900.0),
            tp2: None,
            client_order_id: None,
        };
        let _ = manual_order(State(st.clone()), Json(order_req))
            .await
            .expect("order accepted");

        let bars = sim::sim_bars("ETH/USDT", "15m", 20);
        for bar in &bars {
            st.advance_paper_broker(bar);
        }

        let journal = st.journal.lock().unwrap();
        let summary = journal.summary();
        assert!(summary.closed >= 1 || summary.open >= 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn paper_state_restores_position_and_exits_after_reload() {
        let dir = temp_dir("paper-reload");
        let st = AppState::load(dir.clone());
        let order_req = ManualOrderReq {
            symbol: "BTC/USDT".to_string(),
            side: "long".to_string(),
            kind: Some("market".to_string()),
            qty: 0.1,
            entry: 100.0,
            sl: Some(95.0),
            tp1: Some(110.0),
            tp2: None,
            client_order_id: None,
        };
        let _ = manual_order(State(st.clone()), Json(order_req))
            .await
            .expect("manual order should succeed");

        // 重启：从 paper_state.json 恢复持仓与成交。
        let st2 = AppState::load(dir.clone());
        {
            let broker = st2.paper.lock().unwrap();
            assert!(broker.has_position(), "重启后应恢复持仓");
            assert_eq!(broker.fills.len(), 1);
            assert_eq!(broker.pending_count(), 0);
        }

        // 平仓后再次重启，平仓事件与净 R 保留。
        let close_req = CloseTradeReq {
            exit_price: Some(105.0),
            outcome: Some("测试平仓".to_string()),
        };
        let _ = close_trade(State(st2.clone()), Path(1u64), Json(close_req))
            .await
            .expect("manual close should succeed");
        let st3 = AppState::load(dir.clone());
        {
            let broker = st3.paper.lock().unwrap();
            assert!(!broker.has_position());
            assert_eq!(broker.exits.len(), 1);
            assert!((broker.exits[0].net_r).is_finite());
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn paper_state_restores_pending_order_after_reload() {
        let dir = temp_dir("paper-pending");
        let st = AppState::load(dir.clone());
        // 直接在券商里挂一笔未成交限价单（手动下单 handler 会立即撮合，
        // 这里验证快照本身对 pending 状态的往返）。
        {
            let mut broker = st.paper.lock().unwrap();
            let order = Order::new(
                0,
                "ETH/USDT",
                Side::Long,
                OrderKind::Limit,
                0.2,
                Some(3000.0),
                Some(2900.0),
                Some(3200.0),
                None,
                now_secs(),
            );
            broker.submit(order);
        }
        st.save_paper();

        let st2 = AppState::load(dir.clone());
        {
            let broker = st2.paper.lock().unwrap();
            assert_eq!(broker.pending_count(), 1, "重启后挂单应恢复");
            assert!(!broker.has_position());
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn corrupt_paper_state_backup_and_fallback() {
        let dir = temp_dir("paper-corrupt");
        std::fs::write(dir.join("paper_state.json"), "{not valid json").unwrap();
        let st = AppState::load(dir.clone());
        let broker = st.paper.lock().unwrap();
        assert!(!broker.has_position());
        assert_eq!(broker.pending_count(), 0);
        assert!(dir.join("paper_state.json.bak").exists(), "损坏文件应备份");
        let _ = std::fs::remove_dir_all(dir);
    }
}

#[cfg(test)]
mod ai_persist_tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("set_ai_test_{}_{}", tag, std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn ai_config_roundtrip_and_mask() {
        let dir = temp_dir("cfg");
        let st = AppState::load(dir.clone());
        assert_eq!(st.ai_config.lock().unwrap().model, "");

        let cfg = AiConfig {
            base_url: "https://example.com/v1".into(),
            model: "m-1".into(),
            api_key: "sk-secret-1234".into(),
            updated_at: 123,
        };
        st.save_ai_config(&cfg);
        *st.ai_config.lock().unwrap() = cfg.clone();

        let st2 = AppState::load(dir.clone());
        let got = st2.ai_config.lock().unwrap();
        assert_eq!(got.base_url, "https://example.com/v1");
        assert_eq!(got.model, "m-1");
        assert_eq!(got.api_key, "sk-secret-1234");
        assert_eq!(set_decision::mask_secret(&got.api_key), "sk-****1234");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ai_history_append_reload_and_clear() {
        let dir = temp_dir("hist");
        let st = AppState::load(dir.clone());
        let rec = AiDecisionRecord {
            ts: 1,
            source: "chart".into(),
            symbol: "BTCUSDT".into(),
            interval: "15m".into(),
            model: "m".into(),
            action: "long".into(),
            side: "long".into(),
            entry: Some(60000.0),
            sl: Some(59000.0),
            tp1: Some(61000.0),
            tp2: None,
            reason: "test".into(),
            confidence: Some(0.6),
            raw_excerpt: "raw".into(),
        };
        assert_eq!(st.append_ai_decision(rec.clone()), 1);
        assert!(dir.join("ai_decisions.jsonl").exists());

        let st2 = AppState::load(dir.clone());
        {
            let hist = st2.ai_history.lock().unwrap();
            assert_eq!(hist.len(), 1);
            assert_eq!(hist[0].symbol, "BTCUSDT");
            assert_eq!(hist[0].entry, Some(60000.0));
        }

        st2.clear_ai_history();
        assert_eq!(st2.ai_history.lock().unwrap().len(), 0);
        assert!(!dir.join("ai_decisions.jsonl").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod signal_draft_tests {
    use super::*;

    fn ai_signal() -> Signal {
        Signal::new(
            "binance",
            "BTCUSDT",
            Side::Long,
            Some(100.0),
            Some(98.0),
            Some(102.0),
            Some(104.0),
            Some(0.1),
            Some(0.8),
            1_700_000_000,
            Some(1_700_000_900),
            "ai",
            Some("model-x".to_string()),
            "AI做多",
            1.0,
        )
    }

    #[test]
    fn draft_maps_long_signal_to_buy_and_keeps_meta() {
        let draft = draft_from_signal(
            "binance",
            &ai_signal(),
            0.1,
            Some(100.0),
            false,
            Some("set-1".to_string()),
        )
        .unwrap();
        assert_eq!(draft.side, "BUY");
        assert_eq!(draft.qty, 0.1);
        assert_eq!(draft.price, Some(100.0));
        assert!(!draft.reduce_only);
        assert_eq!(draft.signal.source, "ai");
        assert_eq!(draft.signal.model, Some("model-x".to_string()));
        assert_eq!(draft.signal.confidence, Some(0.8));
        assert!(draft.signal.expires_at.is_some());
    }

    #[test]
    fn draft_maps_short_signal_to_sell() {
        let mut sig = ai_signal();
        sig.side = Side::Short;
        let draft = draft_from_signal("okx", &sig, 0.2, None, true, None).unwrap();
        assert_eq!(draft.side, "SELL");
        assert!(draft.reduce_only);
        assert_eq!(draft.exchange, "okx");
    }

    #[test]
    fn unsupported_exchange_reports_no_private_trading() {
        let caps = capabilities("bybit");
        assert!(!caps.supports_private_trading());
        assert!(!caps.place_order && !caps.cancel && !caps.trigger);
    }
}

mod futures_order_req_tests {
    use super::*;

    fn base() -> FuturesOrderReq {
        FuturesOrderReq {
            exchange: Some("binance".into()),
            symbol: "BTCUSDT".into(),
            side: "BUY".into(),
            qty: 0.1,
            price: 60000.0,
            position_side: None,
            reduce_only: None,
            confirm: Some(true),
            client_order_id: None,
        }
    }

    #[test]
    fn accepts_valid_default_both_order() {
        let out = validate_futures_order_req(&base()).unwrap();
        assert_eq!(out.symbol, "BTCUSDT");
        assert_eq!(out.side, "BUY");
        assert_eq!(out.position_side, "BOTH");
        assert!(!out.reduce_only);
        assert_eq!(out.qty, 0.1);
        assert_eq!(out.price, 60000.0);
    }

    #[test]
    fn rejects_missing_confirm() {
        let mut req = base();
        req.confirm = None;
        assert!(validate_futures_order_req(&req).is_err());
        req.confirm = Some(false);
        assert!(validate_futures_order_req(&req).is_err());
    }

    #[test]
    fn rejects_nonpositive_qty() {
        let mut req = base();
        req.qty = 0.0;
        assert!(validate_futures_order_req(&req).is_err());
        req.qty = -1.0;
        assert!(validate_futures_order_req(&req).is_err());
    }

    #[test]
    fn rejects_nonpositive_price() {
        let mut req = base();
        req.price = 0.0;
        assert!(validate_futures_order_req(&req).is_err());
        req.price = -5.0;
        assert!(validate_futures_order_req(&req).is_err());
    }

    #[test]
    fn rejects_bad_side() {
        let mut req = base();
        req.side = "LONG".into();
        assert!(validate_futures_order_req(&req).is_err());
        req.side = "buy".into();
        let out = validate_futures_order_req(&req).unwrap();
        assert_eq!(out.side, "BUY");
    }

    #[test]
    fn rejects_bad_position_side() {
        let mut req = base();
        req.position_side = Some("CROSS".into());
        assert!(validate_futures_order_req(&req).is_err());
        req.position_side = Some("long".into());
        let out = validate_futures_order_req(&req).unwrap();
        assert_eq!(out.position_side, "LONG");
    }

    #[test]
    fn rejects_hedge_position_side_with_reduce_only() {
        for ps in ["LONG", "SHORT"] {
            let mut req = base();
            req.position_side = Some(ps.into());
            req.reduce_only = Some(true);
            assert!(validate_futures_order_req(&req).is_err());
        }
        // 单向持仓 BOTH 允许 reduce-only。
        let mut req = base();
        req.position_side = Some("BOTH".into());
        req.reduce_only = Some(true);
        assert!(validate_futures_order_req(&req).is_ok());
    }

    #[test]
    fn generated_client_ids_match_exchange_rules() {
        let binance = gen_client_order_id("binance");
        assert!(binance.starts_with("set-"));
        assert!(binance.len() <= 36);
        assert!(validate_client_order_id(&binance, 36).is_ok());

        let gate = gen_client_order_id("gate");
        assert!(gate.starts_with("t-set-"));
        assert!(gate.len() <= 32);
        assert!(validate_client_order_id(&gate, 32).is_ok());

        let okx = gen_client_order_id("okx");
        assert!(okx.len() <= 32);
        assert!(!okx.contains('-'));
        assert!(set_exchange::okx_futures::validate_okx_client_order_id(&okx).is_ok());
    }

    #[test]
    fn idem_record_transitions_and_exchange_isolation() {
        let mut dir = std::env::temp_dir();
        dir.push(format!(
            "set-web-idem-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let mut store = IdemStore::new(dir.join("futures_idem.json"));
        let now = 1_700_000_000i64;
        let rec = IdemRecord::new(
            "binance", "BTCUSDT", "cid-1", "BUY", 0.1, 100.0, "BOTH", false, now,
        );
        store.upsert(rec);

        // 初次落库为 in_flight：需要反查对账。
        assert_eq!(
            decide(store.get("binance", "cid-1"), now),
            IdemDecision::Reconcile
        );
        // 反查命中 / 下单成功：迁移成功，重复提交直接命中缓存。
        store.set_success("binance", "cid-1", json!({"ok": true}), now);
        assert_eq!(
            decide(store.get("binance", "cid-1"), now),
            IdemDecision::Cached
        );
        // 不同交易所即使复用同一单号也互不影响。
        assert!(store.get("okx", "cid-1").is_none());
        // 明确失败后允许同单号重试。
        store.set_status("binance", "cid-1", IdemStatus::Failed, now);
        assert_eq!(
            decide(store.get("binance", "cid-1"), now),
            IdemDecision::Allow
        );
    }

    fn sample_order(status: &str, executed: f64) -> FuturesOrder {
        FuturesOrder {
            order_id: "o-1".into(),
            symbol: "BTCUSDT".into(),
            side: "BUY".into(),
            position_side: "BOTH".into(),
            price: 60000.0,
            orig_qty: 0.1,
            executed_qty: executed,
            status: status.into(),
            order_type: "LIMIT".into(),
            reduce_only: false,
            time: 1,
            client_order_id: String::new(),
            avg_price: 0.0,
            stop_price: 0.0,
            close_position: false,
            update_time: 1,
        }
    }

    #[test]
    fn amend_validator_requires_confirm_and_positive_fields() {
        let mut req = FuturesAmendReq {
            symbol: "BTCUSDT".into(),
            order_id: "o-1".into(),
            new_price: Some(60100.0),
            ..Default::default()
        };
        assert!(validate_futures_amend_req(&req).is_err());
        req.confirm = Some(true);
        assert!(validate_futures_amend_req(&req).is_ok());
        req.new_qty = Some(0.0);
        assert!(validate_futures_amend_req(&req).is_err());
        req.new_qty = Some(-1.0);
        assert!(validate_futures_amend_req(&req).is_err());
        req.new_qty = Some(0.1);
        req.new_price = None;
        assert!(validate_futures_amend_req(&req).is_ok());
    }

    #[test]
    fn amend_rejects_filled_partially_or_canceled_order() {
        assert!(amendable_order(&sample_order("NEW", 0.0)).is_ok());
        assert!(amendable_order(&sample_order("LIVE", 0.0)).is_ok());
        assert!(amendable_order(&sample_order("FILLED", 0.1)).is_err());
        assert!(amendable_order(&sample_order("PARTIALLY_FILLED", 0.05)).is_err());
        assert!(amendable_order(&sample_order("CANCELED", 0.0)).is_err());
        assert!(amendable_order(&sample_order("", 0.0)).is_err());
    }

    #[test]
    fn amendable_order_blocks_rejected_expired_orders() {
        assert!(amendable_order(&sample_order("REJECTED", 0.0)).is_err());
        assert!(amendable_order(&sample_order("EXPIRED", 0.0)).is_err());
    }

    #[test]
    fn amend_plan_keeps_old_side_and_unmodified_fields() {
        let old = sample_order("NEW", 0.0);
        let plan = amend_plan(&old, Some(60200.0), None).unwrap();
        assert_eq!(plan.side, "BUY");
        assert_eq!(plan.position_side, "BOTH");
        assert!(!plan.reduce_only);
        assert_eq!(plan.price, 60200.0);
        assert_eq!(plan.qty, 0.1);
        assert_eq!(plan.notional, 6020.0);

        let plan2 = amend_plan(&old, None, Some(0.2)).unwrap();
        assert_eq!(plan2.price, 60000.0);
        assert_eq!(plan2.qty, 0.2);
        assert_eq!(plan2.notional, 12000.0);
        assert!(amend_plan(&old, Some(0.0), None).is_err());
    }

    #[test]
    fn idem_record_persists_saga_old_new_ids_and_degraded() {
        let mut dir = std::env::temp_dir();
        dir.push(format!(
            "set-amend-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let mut store = IdemStore::new(dir.join("futures_idem.json"));
        let now = 1_700_000_000i64;
        let rec = IdemRecord::new(
            "binance", "BTCUSDT", "cid-a", "BUY", 0.1, 100.0, "BOTH", false, now,
        );
        store.upsert(rec);
        store.set_saga(
            "binance",
            "cid-a",
            Some("old-1".into()),
            Some("new-1".into()),
            true,
            now,
        );
        let rec = store.get("binance", "cid-a").unwrap();
        assert_eq!(rec.old_order_id, Some("old-1".into()));
        assert_eq!(rec.new_order_id, Some("new-1".into()));
        assert!(rec.degraded);
        // InFlight saga 记录再次提交走 Reconcile：保守阻止重复撤旧 / 下新。
        assert_eq!(
            decide(store.get("binance", "cid-a"), now),
            IdemDecision::Reconcile
        );
    }

    fn base_trigger() -> FuturesTriggerReq {
        FuturesTriggerReq {
            exchange: Some("binance".into()),
            symbol: "BTCUSDT".into(),
            side: "SELL".into(),
            qty: Some(0.1),
            trigger_price: 90.0,
            kind: "stop_market".into(),
            reference_price: Some(100.0),
            confirm: Some(true),
            ..Default::default()
        }
    }

    #[test]
    fn trigger_validator_requires_confirm_recognizes_kind_and_notional() {
        let mut req = base_trigger();
        req.confirm = Some(false);
        assert!(validate_futures_trigger_req(&req).is_err());

        let mut bad_kind = base_trigger();
        bad_kind.kind = "iceberg".into();
        assert!(validate_futures_trigger_req(&bad_kind).is_err());

        let ok = validate_futures_trigger_req(&base_trigger()).unwrap();
        assert_eq!(ok.order.kind, TriggerKind::StopMarket);
        assert_eq!(ok.order.side, "SELL");
        assert!(ok.order.reduce_only);
        assert_eq!(ok.notional, 9.0);
    }

    #[test]
    fn trigger_validator_close_position_excludes_qty_and_zero_notional() {
        let mut req = base_trigger();
        req.close_position = Some(true);
        req.qty = Some(0.1);
        assert!(validate_futures_trigger_req(&req).is_err());

        let mut close = base_trigger();
        close.close_position = Some(true);
        close.qty = None;
        let out = validate_futures_trigger_req(&close).unwrap();
        assert!(out.order.close_position);
        assert_eq!(out.notional, 0.0);
    }

    #[test]
    fn trigger_validator_checks_direction_only_when_reference_price_available() {
        // 多头止损触发价高于参考价 → 方向错误。
        let mut wrong = base_trigger();
        wrong.trigger_price = 110.0;
        assert!(validate_futures_trigger_req(&wrong).is_err());

        // 无参考价：只做正数 / 类型校验，不臆造方向关系。
        let mut no_ref = base_trigger();
        no_ref.reference_price = None;
        no_ref.trigger_price = 110.0;
        assert!(validate_futures_trigger_req(&no_ref).is_ok());

        // 空头止盈触发价高于参考价 → 方向错误。
        let mut tp_short = base_trigger();
        tp_short.side = "BUY".into();
        tp_short.kind = "take_profit_market".into();
        tp_short.trigger_price = 110.0;
        assert!(validate_futures_trigger_req(&tp_short).is_err());
    }

    #[test]
    fn trigger_validator_limit_kind_requires_limit_price() {
        let mut limit = base_trigger();
        limit.kind = "stop_limit".into();
        assert!(validate_futures_trigger_req(&limit).is_err());
        limit.limit_price = Some(89.5);
        assert!(validate_futures_trigger_req(&limit).is_ok());

        // 市价触发单不应携带限价价格。
        let mut market = base_trigger();
        market.limit_price = Some(89.5);
        assert!(validate_futures_trigger_req(&market).is_err());
    }
}

#[cfg(test)]
mod notify_tests {
    use super::*;
    use notify::{NoopSink, RecordingSink};

    fn temp_dir(tag: &str) -> PathBuf {
        let d =
            std::env::temp_dir().join(format!("set_notify_test_{}_{}", tag, std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn notify_respects_enabled_switch() {
        let dir = temp_dir("switch");
        let sink = Arc::new(RecordingSink::new());
        let st = AppState::load_with(dir.clone(), Some(sink.clone()));
        st.notify(NotifyLevel::Error, "t1", "b1");
        assert_eq!(sink.snapshot().len(), 1);

        // 关闭开关后，后续通知直接跳过，sink 不再收到记录。
        *st.notify_enabled.lock().unwrap() = false;
        st.notify(NotifyLevel::Warn, "t2", "b2");
        assert_eq!(sink.snapshot().len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn notify_setting_persists_across_reload() {
        let dir = temp_dir("persist");
        let st = AppState::load_with(dir.clone(), None);
        *st.notify_enabled.lock().unwrap() = false;
        st.save_settings();

        let st2 = AppState::load(dir.clone());
        assert!(!*st2.notify_enabled.lock().unwrap());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn noop_sink_drops_notify() {
        let sink = NoopSink;
        sink.notify(NotifyLevel::Info, "x", "y");
    }
}

#[cfg(test)]
mod reconcile_service_tests {
    use super::*;
    use crate::reconcile::EntryKind;

    fn temp_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("set_recon_svc_{}_{}", tag, std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[derive(Default)]
    struct MockPull {
        orders: Vec<FuturesOrder>,
        positions: Vec<PositionRisk>,
        /// 非空时挂单 / 持仓拉取返回鉴权类错误（模拟网络 / 鉴权失败，不判定委托缺失）。
        orders_fail: Option<String>,
        positions_fail: Option<String>,
    }

    struct MockSource {
        inner: Mutex<MockPull>,
    }

    fn build_mock(pull: MockPull) -> ReconcileSource {
        let m = Arc::new(MockSource {
            inner: Mutex::new(pull),
        });
        let m1 = m.clone();
        let m2 = m.clone();
        ReconcileSource {
            pull_orders: Arc::new(move || {
                let m = m1.clone();
                Box::pin(async move {
                    let guard = m.inner.lock().unwrap();
                    match &guard.orders_fail {
                        Some(msg) => Err(ExchangeError::Auth(msg.clone())),
                        None => Ok(guard.orders.clone()),
                    }
                })
            }),
            pull_positions: Arc::new(move || {
                let m = m2.clone();
                Box::pin(async move {
                    let guard = m.inner.lock().unwrap();
                    match &guard.positions_fail {
                        Some(msg) => Err(ExchangeError::Auth(msg.clone())),
                        None => Ok(guard.positions.clone()),
                    }
                })
            }),
        }
    }

    fn mock_order(
        cid: &str,
        status: &str,
        orig_qty: f64,
        executed_qty: f64,
        avg_price: f64,
        side: &str,
    ) -> FuturesOrder {
        FuturesOrder {
            order_id: format!("ex-{cid}"),
            symbol: "BTCUSDT".to_string(),
            side: side.to_string(),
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

    fn mock_position(amt: f64, entry: f64) -> PositionRisk {
        PositionRisk {
            symbol: "BTCUSDT".to_string(),
            position_amt: amt,
            entry_price: entry,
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

    fn seed_in_flight(st: &AppState, cid: &str, qty: f64, side: &str) {
        let rec = IdemRecord::new(
            "binance", "BTCUSDT", cid, side, qty, 30_000.0, "LONG", false, 1_000,
        );
        st.idem.lock().unwrap().upsert(rec);
    }

    #[tokio::test]
    async fn partial_fill_keeps_idem_in_flight_without_local_write() {
        let dir = temp_dir("partial");
        let st = AppState::load(dir.clone());
        seed_in_flight(&st, "cid-partial", 1.0, "BUY");

        let source = build_mock(MockPull {
            orders: vec![mock_order(
                "cid-partial",
                "PARTIALLY_FILLED",
                1.0,
                0.4,
                30_050.0,
                "BUY",
            )],
            ..Default::default()
        });
        let report =
            run_reconciliation(&st, &source, "binance", ApplyMode::None, "on_demand", 2_000).await;

        let entry = report
            .entries
            .iter()
            .find(|e| e.client_order_id == Some("cid-partial".to_string()))
            .unwrap();
        assert!(entry.auto_applicable);
        assert!(!entry.requires_manual);

        // 部分成交证据不足以把幂等记录推进为成功；只读运行后记录仍是 InFlight。
        {
            let guard = st.idem.lock().unwrap();
            let rec = guard.get("binance", "cid-partial").unwrap();
            assert_eq!(rec.status, IdemStatus::InFlight);
        }

        // apply=auto 同样不推进部分成交记录（等待剩余成交回报）。
        let source2 = build_mock(MockPull {
            orders: vec![mock_order(
                "cid-partial",
                "PARTIALLY_FILLED",
                1.0,
                0.4,
                30_050.0,
                "BUY",
            )],
            ..Default::default()
        });
        let _ = run_reconciliation(
            &st,
            &source2,
            "binance",
            ApplyMode::Local,
            "on_demand",
            2_000,
        )
        .await;
        let guard = st.idem.lock().unwrap();
        let rec = guard.get("binance", "cid-partial").unwrap();
        assert_eq!(rec.status, IdemStatus::InFlight);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn absent_order_is_manual_when_reachable_query_again_when_unreachable() {
        let dir = temp_dir("absent");
        let st = AppState::load(dir.clone());
        seed_in_flight(&st, "cid-ghost", 1.0, "BUY");

        let source = build_mock(MockPull::default());
        let report =
            run_reconciliation(&st, &source, "binance", ApplyMode::None, "on_demand", 2_000).await;
        let entry = report
            .entries
            .iter()
            .find(|e| e.client_order_id == Some("cid-ghost".to_string()))
            .unwrap();
        assert_eq!(entry.action, "absent_manual_check");
        assert!(entry.requires_manual);
        assert!(!entry.auto_applicable);

        let fail_source = build_mock(MockPull {
            orders_fail: Some("network timeout".to_string()),
            ..Default::default()
        });
        let report = run_reconciliation(
            &st,
            &fail_source,
            "binance",
            ApplyMode::None,
            "on_demand",
            2_001,
        )
        .await;
        let entry = report
            .entries
            .iter()
            .find(|e| e.client_order_id == Some("cid-ghost".to_string()))
            .unwrap();
        assert_eq!(entry.action, "query_again");
        assert!(report.summary.error >= 1);
        let guard = st.idem.lock().unwrap();
        let rec = guard.get("binance", "cid-ghost").unwrap();
        assert_eq!(rec.status, IdemStatus::InFlight);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn conflict_entry_is_manual_and_marks_degraded_on_apply() {
        let dir = temp_dir("conflict");
        let st = AppState::load(dir.clone());
        seed_in_flight(&st, "cid-conf", 1.0, "BUY");

        let exch = mock_order("cid-conf", "NEW", 2.0, 0.0, 0.0, "SELL");
        let source = build_mock(MockPull {
            orders: vec![exch.clone()],
            ..Default::default()
        });
        let report =
            run_reconciliation(&st, &source, "binance", ApplyMode::None, "on_demand", 2_000).await;
        let conflict = report
            .entries
            .iter()
            .find(|e| e.kind == EntryKind::Idempotent)
            .unwrap();
        assert!(conflict.requires_manual);
        assert!(!conflict.auto_applicable);

        let source2 = build_mock(MockPull {
            orders: vec![exch],
            ..Default::default()
        });
        let report = run_reconciliation(
            &st,
            &source2,
            "binance",
            ApplyMode::Local,
            "on_demand",
            2_001,
        )
        .await;
        assert!(report.notes.iter().any(|n| n.contains("本地自动修正")));
        let guard = st.idem.lock().unwrap();
        let rec = guard.get("binance", "cid-conf").unwrap();
        assert!(rec.degraded);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn position_mismatch_is_reported_manual_without_touching_margin() {
        let dir = temp_dir("position");
        let st = AppState::load(dir.clone());
        let source = build_mock(MockPull {
            positions: vec![mock_position(2.0, 30_000.0)],
            ..Default::default()
        });
        let report =
            run_reconciliation(&st, &source, "binance", ApplyMode::None, "on_demand", 2_000).await;
        let pos = report
            .entries
            .iter()
            .find(|e| e.kind == EntryKind::Position)
            .unwrap();
        assert!(pos.requires_manual);
        assert!(!pos.auto_applicable);
        assert_eq!(pos.bucket, "diff");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn auth_error_preserves_local_state_and_sets_error_status() {
        let dir = temp_dir("auth");
        let st = AppState::load(dir.clone());
        seed_in_flight(&st, "cid-auth", 1.0, "BUY");
        let source = build_mock(MockPull {
            orders_fail: Some("invalid api key".to_string()),
            positions_fail: Some("invalid api key".to_string()),
            ..Default::default()
        });
        let report =
            run_reconciliation(&st, &source, "binance", ApplyMode::None, "on_demand", 2_000).await;
        assert!(!report.reachable);
        assert_eq!(report.summary.error, 1);
        assert_eq!(st.reconcile.lock().unwrap().last_status, "error");
        assert!(st.reconcile.lock().unwrap().last_error.is_some());
        let guard = st.idem.lock().unwrap();
        let rec = guard.get("binance", "cid-auth").unwrap();
        assert_eq!(rec.status, IdemStatus::InFlight);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn empty_exchange_lists_do_not_panic_or_mark_missing() {
        let dir = temp_dir("empty");
        let st = AppState::load(dir.clone());
        seed_in_flight(&st, "cid-empty", 1.0, "BUY");
        let source = build_mock(MockPull::default());
        let report =
            run_reconciliation(&st, &source, "binance", ApplyMode::None, "on_demand", 2_000).await;
        assert!(report.reachable);
        assert_eq!(report.summary.error, 0);
        assert!(report
            .entries
            .iter()
            .any(|e| e.client_order_id == Some("cid-empty".to_string())));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn local_apply_writes_audit_entries_with_before_after() {
        let dir = temp_dir("audit-filled");
        let st = AppState::load(dir.clone());
        seed_in_flight(&st, "cid-audit", 1.0, "BUY");
        let source = build_mock(MockPull {
            orders: vec![mock_order("cid-audit", "FILLED", 1.0, 1.0, 30_050.0, "BUY")],
            ..Default::default()
        });
        let _ = run_reconciliation(
            &st,
            &source,
            "binance",
            ApplyMode::Local,
            "on_demand",
            2_000,
        )
        .await;

        let audit = st.read_reconcile_audit(50);
        assert_eq!(audit.len(), 1);
        let e = &audit[0];
        assert_eq!(e.client_order_id, Some("cid-audit".to_string()));
        assert_eq!(e.record_kind, "idem_order");
        assert_eq!(e.field, "status");
        assert_eq!(e.before, "in_flight");
        assert_eq!(e.after, "success");
        assert_eq!(e.source, "on_demand");
        assert_eq!(e.exchange, "binance");
        assert_eq!(e.symbol, "BTCUSDT");
        assert!(e.report_id.is_some());

        let guard = st.idem.lock().unwrap();
        assert_eq!(
            guard.get("binance", "cid-audit").unwrap().status,
            IdemStatus::Success
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn read_only_mode_writes_no_audit_entries() {
        let dir = temp_dir("audit-none");
        let st = AppState::load(dir.clone());
        seed_in_flight(&st, "cid-none", 1.0, "BUY");
        let source = build_mock(MockPull {
            orders: vec![mock_order("cid-none", "FILLED", 1.0, 1.0, 30_050.0, "BUY")],
            ..Default::default()
        });
        let _ =
            run_reconciliation(&st, &source, "binance", ApplyMode::None, "scheduled", 2_000).await;

        assert!(st.read_reconcile_audit(50).is_empty());
        let guard = st.idem.lock().unwrap();
        assert_eq!(
            guard.get("binance", "cid-none").unwrap().status,
            IdemStatus::InFlight
        );
        drop(guard);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn resolve_apply_maps_param_and_fallback() {
        assert_eq!(
            resolve_apply(&Some("none".to_string()), true),
            ApplyMode::None
        );
        assert_eq!(
            resolve_apply(&Some("local".to_string()), false),
            ApplyMode::Local
        );
        assert_eq!(
            resolve_apply(&Some("auto".to_string()), false),
            ApplyMode::Local
        );
        assert_eq!(resolve_apply(&None, true), ApplyMode::Local);
        assert_eq!(resolve_apply(&None, false), ApplyMode::None);
        assert_eq!(
            resolve_apply(&Some("bogus".to_string()), true),
            ApplyMode::Local
        );
        assert_eq!(
            resolve_apply(&Some("bogus".to_string()), false),
            ApplyMode::None
        );
    }

    #[test]
    fn audit_read_skips_bad_lines_and_returns_newest_first() {
        let dir = temp_dir("audit-io");
        let st = AppState::load(dir.clone());
        let mk = |ts: i64| ReconcileAuditEntry {
            ts,
            exchange: "binance".to_string(),
            source: "on_demand".to_string(),
            report_id: None,
            client_order_id: Some(format!("cid-{ts}")),
            symbol: "BTCUSDT".to_string(),
            record_kind: "idem_order".to_string(),
            field: "status".to_string(),
            before: "in_flight".to_string(),
            after: "success".to_string(),
            reason: "r".to_string(),
            action: "mark_filled".to_string(),
        };
        st.append_reconcile_audit(&[mk(1), mk(2), mk(3)]);

        let path = dir.join("reconcile_audit.jsonl");
        let existing = std::fs::read_to_string(&path).unwrap();
        std::fs::write(&path, format!("{existing}\n{{not json\n")).unwrap();

        let all = st.read_reconcile_audit(50);
        assert_eq!(all.len(), 3);
        assert_eq!(all[0].client_order_id, Some("cid-3".to_string()));

        let limited = st.read_reconcile_audit(2);
        assert_eq!(limited.len(), 2);
        assert_eq!(limited[0].client_order_id, Some("cid-3".to_string()));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod offline_preview_mt5_tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("set_preview_mt5_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[tokio::test]
    async fn order_preview_returns_draft_and_notional_without_network() {
        let req = OrderPreviewReq {
            exchange: "binance".to_string(),
            symbol: "BTCUSDT".to_string(),
            side: "buy".to_string(),
            qty: 0.1,
            price: Some(100.0),
            reduce_only: Some(false),
            client_order_id: Some("cid-1".to_string()),
            signal: Some(PreviewSignalReq {
                source: Some("ai".to_string()),
                model: Some("model-x".to_string()),
                confidence: Some(0.8),
                reason: Some("测试信号".to_string()),
                created_at: None,
                expires_at: Some(9999),
            }),
        };
        let Json(v) = order_preview(Json(req)).await.expect("preview ok");
        assert_eq!(v["draft"]["side"], "BUY");
        assert_eq!(v["draft"]["qty"], 0.1);
        assert_eq!(v["draft"]["price"], 100.0);
        assert_eq!(v["estimated_notional"], 10.0);
        assert_eq!(v["place_order_supported"], true);
        assert_eq!(v["draft"]["signal"]["source"], "ai");
        assert_eq!(v["draft"]["signal"]["model"], "model-x");
    }

    #[tokio::test]
    async fn order_preview_rejects_bad_qty_and_side() {
        let bad_qty = OrderPreviewReq {
            exchange: "binance".to_string(),
            symbol: "BTCUSDT".to_string(),
            side: "BUY".to_string(),
            qty: 0.0,
            price: None,
            reduce_only: None,
            client_order_id: None,
            signal: None,
        };
        assert!(order_preview(Json(bad_qty)).await.is_err());

        let bad_side = OrderPreviewReq {
            exchange: "binance".to_string(),
            symbol: "BTCUSDT".to_string(),
            side: "HOLD".to_string(),
            qty: 0.1,
            price: None,
            reduce_only: None,
            client_order_id: None,
            signal: None,
        };
        assert!(order_preview(Json(bad_side)).await.is_err());
    }

    #[tokio::test]
    async fn mt5_status_defaults_disconnected_and_config_save_persists() {
        let dir = temp_dir("mt5");
        let st = AppState::load(dir.clone());

        let Json(initial) = mt5_source_status(State(st.clone())).await.expect("status");
        assert_eq!(initial["connected"], false);
        assert_eq!(initial["market_available"], false);
        assert_eq!(initial["trading_available"], false);

        let save_req = Mt5ConfigReq {
            enabled: Some(true),
            terminal_path: Some("C:\\MT5\\terminal64.exe".to_string()),
            account: Some("demo-123".to_string()),
            encrypted_credential_ref: Some("local-keyring-ref".to_string()),
        };
        let Json(saved) = mt5_config_save(State(st.clone()), Json(save_req))
            .await
            .expect("save");
        assert_eq!(saved["connected"], false);
        assert_eq!(saved["market_available"], false);
        assert_eq!(saved["trading_available"], false);
        assert_eq!(saved["config"]["enabled"], true);
        assert_eq!(saved["config"]["terminal_path"], "C:\\MT5\\terminal64.exe");

        // 重启后配置仍在，但行情与交易能力依旧关闭。
        let st2 = AppState::load(dir.clone());
        let Json(reloaded) = mt5_source_status(State(st2)).await.expect("reload status");
        assert_eq!(reloaded["config"]["account"], "demo-123");
        assert_eq!(reloaded["market_available"], false);
        assert_eq!(reloaded["trading_available"], false);

        let _ = std::fs::remove_dir_all(dir);
    }
}

#[cfg(test)]
mod recovery_tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("set_recovery_{}_{}", tag, std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn report_restored_without_in_flight_and_fail_closed_with_orders() {
        let clean = build_recovery_report(0);
        assert!(clean.restored);
        assert!(!clean.fail_closed);
        assert_eq!(clean.missing_active_orders, 0);

        let gap = build_recovery_report(2);
        assert!(!gap.restored);
        assert!(gap.fail_closed);
        assert_eq!(gap.missing_active_orders, 2);
        assert!(gap.message.contains("保守拒绝"));
    }

    #[tokio::test]
    async fn startup_gate_blocks_in_flight_and_refresh_clears() {
        let dir = temp_dir("gate");
        let st = AppState::load(dir.clone());

        // 启动时无未确认委托：状态正常，报告落盘。
        let Json(status) = recovery_status(State(st.clone())).await.expect("status");
        assert_eq!(status["fail_closed"], false);
        assert_eq!(status["missing_active_orders"], 0);
        assert!(dir.join("recovery_report.json").exists());

        // 插入一条未确认的真实委托（InFlight），新开仓被保守拦截。
        {
            let mut store = st.idem.lock().unwrap();
            store.upsert(IdemRecord::new(
                "binance",
                "BTC/USDT",
                "cid-flight-1",
                "BUY",
                0.1,
                60000.0,
                "BOTH",
                false,
                now_secs(),
            ));
        }
        let err = require_recovery_open(&st).expect_err("in-flight must block new opens");
        assert_eq!(err.0, StatusCode::CONFLICT);
        assert!(err.1["fail_closed"].as_bool().unwrap());

        let Json(blocked) = recovery_status(State(st.clone()))
            .await
            .expect("status after block");
        assert_eq!(blocked["fail_closed"], true);
        assert_eq!(blocked["missing_active_orders"], 1);

        // 对账 / 人工核对后该委托已成功，刷新报告并放行。
        {
            let mut store = st.idem.lock().unwrap();
            let mut rec = store.all_records().pop().unwrap();
            rec.status = IdemStatus::Success;
            store.upsert(rec);
        }
        let Json(refreshed) = recovery_refresh(State(st.clone())).await.expect("refresh");
        assert_eq!(refreshed["fail_closed"], false);
        require_recovery_open(&st).expect("gate opens after clear");

        let _ = std::fs::remove_dir_all(dir);
    }
}
