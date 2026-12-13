//! SET 本地 Web 控制台。
//!
//! 单进程、仅绑定 127.0.0.1，静态页面内嵌进二进制（rust-embed），
//! 提供经验卡管理、交易日志、手动下单记录、交易模式与实盘确认级别设置。
//!
//! 注意：当前手动下单仅写入本地模拟交易日志，**不会**向交易所发送真实订单；
//! 私有交易接口（签名/下单/撤单/持仓）在后续版本接入。

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::Html;
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use rust_embed::RustEmbed;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use set_broker::{
    LiveConfirm, OrderKind, RulePolicy, Side, TradeJournal, TradeRecord, TradingMode,
};
use set_data::{BarSource, CsvBarSource};
use set_decision::{
    parse_ai_decision, system_prompt, user_prompt, CardStore, ChatMessage, ExperienceCard,
    LlmClient,
};
use set_engine::{BacktestRunner, EngineConfig};

mod live;
use live::{LiveManager, LiveStartReq};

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
    pub data_dir: PathBuf,
    pub live: LiveManager,
}

type ApiResult = Result<Json<Value>, (StatusCode, Json<Value>)>;

fn ok(v: Value) -> ApiResult {
    Ok(Json(v))
}
fn bad(msg: impl Into<String>) -> (StatusCode, Json<Value>) {
    (StatusCode::BAD_REQUEST, Json(json!({ "error": msg.into() })))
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
}

impl AppState {
    fn load(data_dir: PathBuf) -> Self {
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

        let mut mode = TradingMode::Paper;
        let mut confirm = LiveConfirm::default();
        let settings_path = data_dir.join("settings.json");
        if let Ok(text) = std::fs::read_to_string(&settings_path) {
            if let Ok(s) = serde_json::from_str::<Settings>(&text) {
                if let Some(m) = s.mode.as_deref().and_then(TradingMode::from_str) {
                    mode = m;
                }
                if let Some(c) = s.confirm.as_deref().and_then(LiveConfirm::from_str) {
                    confirm = c;
                }
            }
        }

        Self {
            cards,
            journal: Arc::new(Mutex::new(journal)),
            mode: Arc::new(Mutex::new(mode)),
            confirm: Arc::new(Mutex::new(confirm)),
            rules: Arc::new(Mutex::new(rules)),
            data_dir,
            live: LiveManager::new(),
        }
    }

    fn save_rules(&self) {
        let rules = self.rules.lock().unwrap();
        let _ = std::fs::create_dir_all(&self.data_dir);
        let _ = std::fs::write(
            self.data_dir.join("rules.json"),
            serde_json::to_string_pretty(&*rules).unwrap_or_default(),
        );
    }

    fn save_settings(&self) {
        let settings = Settings {
            mode: Some(self.mode.lock().unwrap().as_str().to_string()),
            confirm: Some(self.confirm.lock().unwrap().as_str().to_string()),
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
}

#[derive(Serialize, Deserialize, Default)]
struct Settings {
    mode: Option<String>,
    confirm: Option<String>,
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

// ---------- 回测 ----------

#[derive(Deserialize)]
struct BacktestReq {
    path: String,
    qty: Option<f64>,
    fast: Option<usize>,
    slow: Option<usize>,
}

async fn run_backtest(
    State(st): State<AppState>,
    Json(req): Json<BacktestReq>,
) -> ApiResult {
    let bars = CsvBarSource::new(&req.path)
        .load()
        .map_err(|e| bad(format!("读取 CSV 失败: {e}")))?;
    if bars.len() < 25 {
        return Err(bad(format!("K 线不足（当前 {} 根，至少约 25 根）", bars.len())));
    }

    let cfg = EngineConfig {
        qty: req.qty.unwrap_or(0.1),
        fast: req.fast.unwrap_or(9),
        slow: req.slow.unwrap_or(21),
        ..EngineConfig::default()
    };
    let result = BacktestRunner::new(cfg).run(&bars);

    // 并入持久化交易日志（重新分配订单号，避免与既有记录冲突）。
    let mut journal = st.journal.lock().unwrap();
    let mut next_id = journal.records().iter().map(|r| r.order_id).max().unwrap_or(0) + 1;
    for mut rec in result.records.clone() {
        rec.order_id = next_id;
        next_id += 1;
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
        "cards_added": cards_added,
        "records": result.records,
    }))
}

// ---------- 实时模拟盘（公共行情轮询，仅纸面成交） ----------

async fn live_start(
    State(st): State<AppState>,
    Json(req): Json<LiveStartReq>,
) -> ApiResult {
    match st.live.start(st.clone(), req) {
        Ok(status) => ok(json!({ "ok": true, "status": status })),
        Err(e) => Err(bad(e)),
    }
}

async fn live_stop(State(st): State<AppState>) -> ApiResult {
    let status = st.live.stop();
    ok(json!({ "ok": true, "status": status }))
}

async fn live_status(State(st): State<AppState>) -> ApiResult {
    ok(json!({ "status": st.live.status() }))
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

async fn ai_decide(
    State(st): State<AppState>,
    Json(req): Json<AiDecideReq>,
) -> ApiResult {
    let bars = CsvBarSource::new(&req.path)
        .load()
        .map_err(|e| bad(format!("读取 CSV 失败: {e}")))?;
    if bars.len() < 25 {
        return Err(bad(format!("K 线不足（当前 {} 根，至少约 25 根）", bars.len())));
    }

    let lookback = req.lookback.unwrap_or(60).clamp(10, 500);
    let recent: Vec<_> = bars[bars.len().saturating_sub(lookback)..].to_vec();
    let symbol = req.symbol.unwrap_or_else(|| "BTCUSDT".to_string());
    let cycle = req.cycle.unwrap_or_else(|| "15m".to_string());

    // 检索该周期未归档经验卡（最多 20 张，提示词内部再截断）。
    let cards = st.cards.list(Some(&cycle), false);
    let prompt = user_prompt(&symbol, &cycle, &format_bars(&recent), &cards);

    let client = LlmClient::from_env();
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

    let decision = parse_ai_decision(&completion.content)
        .map_err(|e| bad(format!("AI 返回无法解析: {e}；原始内容: {}", completion.content.chars().take(300).collect::<String>())))?;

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

// ---------- 手动下单（仅记录模拟交易） ----------

async fn manual_order(
    State(st): State<AppState>,
    Json(req): Json<ManualOrderReq>,
) -> ApiResult {
    if req.symbol.trim().is_empty() {
        return Err(bad("交易对不能为空"));
    }
    let side = match req.side.to_ascii_lowercase().as_str() {
        "long" | "buy" | "多" => Side::Long,
        "short" | "sell" | "空" => Side::Short,
        _ => return Err(bad("方向必须是 long/short")),
    };
    let kind = match req.kind.as_deref().unwrap_or("limit").to_ascii_lowercase().as_str() {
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

    let mut journal = st.journal.lock().unwrap();
    let next_id = journal.records().iter().map(|r| r.order_id).max().unwrap_or(0) + 1;
    let record = TradeRecord::open(
        next_id,
        req.symbol.trim(),
        side,
        req.entry,
        req.sl.unwrap_or(0.0),
        req.tp1.unwrap_or(0.0),
        req.tp2.unwrap_or(0.0),
        req.qty,
        now_secs(),
    );
    journal.open(record.clone());
    drop(journal);
    st.save_journal();

    ok(json!({
        "ok": true,
        "record": record,
        "warnings": warnings,
        "note": "已记录为本地模拟/手动交易；真实交易所下单将在私有交易接口接入后开放。",
        "kind": kind.as_str(),
    }))
}

fn rand_suffix() -> u64 {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut h = DefaultHasher::new();
    std::time::SystemTime::now().hash(&mut h);
    h.finish() % 1_000_000
}

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/", get(index))
        .route("/api/health", get(health))
        .route("/api/cards", get(list_cards).post(add_card))
        .route("/api/cards/clear", post(cards_clear))
        .route("/api/cards/{id}", delete(delete_card))
        .route("/api/cards/{id}/note", post(card_note))
        .route("/api/cards/{id}/archive", post(card_archive))
        .route("/api/trades", get(list_trades))
        .route("/api/trades/summary", get(trades_summary))
        .route("/api/mode", get(get_mode).post(set_mode))
        .route("/api/rules", get(get_rules).post(set_rules))
        .route("/api/backtest", post(run_backtest))
        .route("/api/live/start", post(live_start))
        .route("/api/live/stop", post(live_stop))
        .route("/api/live/status", get(live_status))
        .route("/api/ai/decide", post(ai_decide))
        .route("/api/orders/manual", post(manual_order))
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
    let state = AppState::load(data_dir);
    let app = router(state);
    let listener = tokio::net::TcpListener::bind(addr).await?;
    eprintln!("SET 控制台已启动: http://{addr}");
    axum::serve(listener, app).await.map_err(|e| {
        std::io::Error::new(std::io::ErrorKind::Other, e.to_string())
    })
}

/// 在随机本地端口启动控制台（供 Tauri 桌面壳使用），返回实际端口。
///
/// 服务在当前 tokio runtime 上后台运行；调用方需保证 runtime 存活。
pub async fn start_ephemeral(data_dir: PathBuf) -> std::io::Result<u16> {
    std::fs::create_dir_all(&data_dir)?;
    let state = AppState::load(data_dir);
    let app = router(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    tokio::spawn(async move {
        if let Err(e) = axum::serve(listener, app).await {
            eprintln!("SET Web 服务退出: {e}");
        }
    });
    Ok(port)
}
