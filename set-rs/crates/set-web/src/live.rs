//! 实时模拟盘会话：按周期轮询公共行情，仅喂入已收盘 K 线，复用增量引擎。
//!
//! 只读行情、只做纸面模拟，不产生任何真实下单。会话状态与最近成交通过
//! [`LiveManager`] 暴露给 Web；平仓记录并入交易日志、经验卡写入 CardStore。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Notify;

use serde::{Deserialize, Serialize};
use set_broker::{RiskGate, RiskRequest, TradeRecord};
use set_core::indicators::atr;
use set_core::model::Bar;
use set_decision::{parse_ai_decision, system_prompt, user_prompt, ChatMessage};
use set_engine::{
    DecisionMapStrategy, EmaStrategy, EngineConfig, LiveEngine, LiveSnapshot, Signal, SOURCE_AI,
};
use set_exchange::{ExchangeError, ExchangeId, FuturesMarketSource, MarketData, Symbol};
use tokio::task::JoinHandle;

use crate::{format_bars, now_secs, sim, AppState};

/// 启动实时模拟所需参数。
#[derive(Debug, Clone, Deserialize)]
pub struct LiveStartReq {
    /// binance / gate / okx 合约公共行情；`local` 为离线模拟。
    pub exchange: String,
    /// `BTC/USDT`。
    pub symbol: String,
    /// 1m/5m/15m/30m/1h/4h/1d。
    pub interval: String,
    #[serde(default = "default_qty")]
    pub qty: f64,
    #[serde(default = "default_fast")]
    pub fast: usize,
    #[serde(default = "default_slow")]
    pub slow: usize,
    /// 信号源：`ema`（默认）或 `ai`（需配置 AI_API_KEY，失败自动回退 EMA）。
    #[serde(default = "default_strategy")]
    pub strategy: String,
    /// AI 两次调用之间的最小间隔（秒），0 表示不额外限频（仍只在新收盘 K 线且空仓时调用）。
    #[serde(default)]
    pub ai_cooldown_secs: u64,
    /// AI 最大调用次数，0 表示不限。
    #[serde(default)]
    pub ai_max_calls: usize,
}

fn default_strategy() -> String {
    "ema".to_string()
}

fn default_qty() -> f64 {
    0.1
}
fn default_fast() -> usize {
    9
}
fn default_slow() -> usize {
    21
}

/// 对外状态快照。
#[derive(Debug, Clone, Serialize, Default)]
pub struct LiveStatus {
    pub running: bool,
    pub exchange: String,
    pub symbol: String,
    pub interval: String,
    pub strategy: String,
    pub last_bar_time: Option<i64>,
    pub last_price: Option<f64>,
    pub position_open: bool,
    pub signals: usize,
    pub closed: usize,
    pub total_net_r: f64,
    pub updated_at: i64,
    pub error: Option<String>,
    /// 最近一次行情拉取是否成功（断线/重连状态）。
    pub connected: bool,
    /// 连续失败次数（用于前端展示退避重连）。
    pub consecutive_errors: u32,
    pub last_signal_reason: Option<String>,
    pub ai_note: Option<String>,
    pub ai_calls: usize,
    pub ai_last_at: Option<i64>,
    pub recent_records: Vec<TradeRecord>,
    /// 自动交易被风控拦截的累计开仓次数。
    pub risk_rejections: u64,
    /// 最近一次风控拦截原因（可读消息 + Debug 变体）。
    pub last_risk_block: Option<String>,
    /// 最近一次信号拒绝的结构化类别（`kill_switch` / `signal_expired` / `duplicate_signal` 等）。
    pub last_signal_reject: Option<String>,
    /// 累计检测到的 K 线缺口数（断线/停摆跳过的缺失根数，仅提示，不补造）。
    pub gap_count: u64,
    /// 最近一次缺口的可读描述；无缺口为 None。
    pub last_gap: Option<String>,
}

struct Running {
    stop: Arc<AtomicBool>,
    wake: Arc<Notify>,
    status: Arc<Mutex<LiveStatus>>,
    task: Mutex<Option<JoinHandle<()>>>,
}

/// 实时会话行情来源：合约公共行情（无需密钥）或离线确定性模拟 K 线。
#[derive(Debug)]
enum LiveMarket {
    Remote(FuturesMarketSource),
    Sim,
}

impl LiveMarket {
    fn label(&self) -> &'static str {
        match self {
            LiveMarket::Remote(source) => source.id().as_str(),
            LiveMarket::Sim => "local",
        }
    }

    async fn klines(
        &self,
        symbol: &Symbol,
        interval: &str,
        limit: u32,
    ) -> Result<Vec<Bar>, ExchangeError> {
        match self {
            LiveMarket::Remote(source) => source.klines(symbol, interval, limit).await,
            LiveMarket::Sim => Ok(sim::sim_bars(&symbol.ccxt(), interval, limit)),
        }
    }
}

#[derive(Clone, Default)]
pub struct LiveManager {
    inner: Arc<Mutex<Option<Running>>>,
}

impl LiveManager {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn status(&self) -> LiveStatus {
        let guard = self.inner.lock().unwrap();
        guard
            .as_ref()
            .map(|r| r.status.lock().unwrap().clone())
            .unwrap_or_default()
    }

    pub fn is_running(&self) -> bool {
        self.inner
            .lock()
            .unwrap()
            .as_ref()
            .map(|r| r.status.lock().unwrap().running)
            .unwrap_or(false)
    }

    pub fn start(&self, state: AppState, req: LiveStartReq) -> Result<LiveStatus, String> {
        let mut inner = self.inner.lock().unwrap();
        if inner
            .as_ref()
            .map(|r| r.status.lock().unwrap().running)
            .unwrap_or(false)
        {
            return Err("实时模拟已在运行".into());
        }

        let market = build_live_market(&req.exchange)?;
        let exchange_label = market.label();
        let symbol = Symbol::parse(&req.symbol).map_err(|e| format!("交易对格式错误: {e}"))?;
        let interval_secs = interval_seconds(&req.interval)
            .ok_or_else(|| format!("不支持的周期: {}", req.interval))?;

        let ai_mode = req.strategy.eq_ignore_ascii_case("ai");
        let strategy_name = if ai_mode {
            "AI决策(实时)".to_string()
        } else {
            "EMA基线(实时)".to_string()
        };
        let cfg = EngineConfig {
            symbol: symbol.compact(),
            qty: req.qty,
            fast: req.fast,
            slow: req.slow,
            cycle: req.interval.clone(),
            strategy_name,
            ..EngineConfig::default()
        };
        let mode = if ai_mode { "ai" } else { "ema" };
        let snapshot_path = snapshot_path(
            &state.data_dir,
            exchange_label,
            &symbol,
            &req.interval,
            mode,
        );

        // 同参数会话存在快照时恢复持仓/挂单/日志，否则全新启动。
        let engine = match load_snapshot(&snapshot_path, &req, mode, &symbol) {
            Some(snap) => {
                eprintln!("[live] 恢复实时会话快照: {}", snapshot_path.display());
                LiveEngine::restore(snap, Box::new(EmaStrategy::new(req.fast, req.slow, 14)))
            }
            None => LiveEngine::new(cfg, Box::new(EmaStrategy::new(req.fast, req.slow, 14))),
        };

        let status = Arc::new(Mutex::new(LiveStatus {
            running: true,
            exchange: exchange_label.to_string(),
            symbol: symbol.ccxt(),
            interval: req.interval.clone(),
            strategy: mode.to_string(),
            updated_at: now_secs(),
            ..Default::default()
        }));
        let stop = Arc::new(AtomicBool::new(false));
        let wake = Arc::new(Notify::new());

        let task = tokio::spawn(run_loop(
            state,
            market,
            symbol,
            req.interval.clone(),
            interval_secs,
            ai_mode,
            req.ai_cooldown_secs,
            req.ai_max_calls,
            engine,
            status.clone(),
            stop.clone(),
            wake.clone(),
            snapshot_path,
            mode.to_string(),
        ));

        *inner = Some(Running {
            stop,
            wake,
            status,
            task: Mutex::new(Some(task)),
        });
        Ok(self.status())
    }

    /// 优雅停止：先通知循环立即退出并落盘快照，最多等待 3 秒，超时再 abort 兜底。
    ///
    /// 直接 abort 会在 sleep 中被杀死，导致最后一次快照来不及写入，重启后可能丢失
    /// 持仓/挂单/最后 K 线时间；因此先唤醒，让循环走完收尾保存。
    pub async fn stop(&self) -> LiveStatus {
        // 先把 Running 取出并释放锁，避免 MutexGuard 跨 await 导致 future 非 Send。
        let taken = {
            let mut inner = self.inner.lock().unwrap();
            inner.take()
        };
        if let Some(r) = taken {
            r.stop.store(true, Ordering::Relaxed);
            r.wake.notify_one();
            let handle = {
                let mut task = r.task.lock().unwrap();
                task.take()
            };
            if let Some(mut handle) = handle {
                match tokio::time::timeout(Duration::from_secs(3), &mut handle).await {
                    Ok(_) => {}
                    Err(_) => handle.abort(),
                }
            }
            let mut st = r.status.lock().unwrap();
            st.running = false;
            st.updated_at = now_secs();
        }
        self.status()
    }
}

/// 按交易所构造实时会话行情源：本地模拟走 Sim；其余走合约公共行情（无需密钥）。
///
/// 本应用只做合约，实时会话不再使用现货 K 线；未适配合约公共行情的交易所
/// （如 bybit/huobi）直接报错，不静默回退到现货。
fn build_live_market(exchange: &str) -> Result<LiveMarket, String> {
    match exchange.to_ascii_lowercase().as_str() {
        "local" | "sim" | "offline" | "demo" => Ok(LiveMarket::Sim),
        _ => {
            let id = ExchangeId::from_str(exchange)
                .ok_or_else(|| format!("不支持的交易所: {exchange}"))?;
            let source = FuturesMarketSource::from_id(id)
                .map_err(|e| format!("合约行情源初始化失败: {e}"))?;
            Ok(LiveMarket::Remote(source))
        }
    }
}

/// 把行情拉取错误归类成用户能看懂的类别，避免只显示一句笼统的“请求失败”。
///
/// 类别只按错误类型与常见 HTTP/交易所码做保守判断；真实交易所错误码需联网回归，
/// 未命中时统一归为“交易所返回错误”，不臆造具体原因。
fn classify_market_error(e: &ExchangeError) -> &'static str {
    match e {
        ExchangeError::Http(_) => "网络连接失败",
        ExchangeError::Json(_) => "响应解析失败",
        ExchangeError::Invalid(_) => "交易对或参数错误",
        ExchangeError::Unsupported(_) => "该交易所/接口尚未适配",
        ExchangeError::Auth(_) => "权限或凭据错误",
        ExchangeError::RateLimited => "触发限流",
        ExchangeError::Api { code, .. } => match *code {
            401 | 403 => "权限或凭据错误",
            429 => "触发限流",
            400 | 404 | 1003 | 1004 | 1121 | 1122 => "交易对或参数错误",
            _ => "交易所返回错误",
        },
    }
}

/// 相邻已处理 K 线之间是否存在缺口：第一根新 K 线比上一根晚超过一个周期，
/// 则按跨度估算缺失根数（向下取整，保守不计半根）。只提示，不补造 K 线。
fn detect_gap(last_time: i64, first_new_time: i64, interval_secs: i64) -> Option<GapInfo> {
    if interval_secs <= 0 || last_time <= 0 || first_new_time <= last_time {
        return None;
    }
    let span = first_new_time - last_time;
    if span <= interval_secs {
        return None;
    }
    let missing_i64 = (span / interval_secs).saturating_sub(1);
    if missing_i64 <= 0 {
        return None;
    }
    Some(GapInfo {
        missing: missing_i64 as u64,
        gap_secs: missing_i64.saturating_mul(interval_secs),
    })
}

struct GapInfo {
    missing: u64,
    gap_secs: i64,
}

/// 把缺口时长转成用户可读的“约 X 分钟/小时”，不依赖时区。
fn format_gap_duration(secs: i64) -> String {
    if secs >= 3600 {
        format!("约 {} 小时", secs / 3600)
    } else {
        format!("约 {} 分钟", secs / 60)
    }
}

/// 周期对应的秒数。
fn interval_seconds(interval: &str) -> Option<i64> {
    Some(match interval {
        "1m" => 60,
        "5m" => 300,
        "15m" => 900,
        "30m" => 1800,
        "1h" => 3600,
        "4h" => 14400,
        "1d" => 86400,
        _ => return None,
    })
}

#[allow(clippy::too_many_arguments)]
async fn run_loop(
    state: AppState,
    source: LiveMarket,
    symbol: Symbol,
    interval: String,
    interval_secs: i64,
    ai_mode: bool,
    ai_cooldown_secs: u64,
    ai_max_calls: usize,
    mut engine: LiveEngine,
    status: Arc<Mutex<LiveStatus>>,
    stop: Arc<AtomicBool>,
    wake: Arc<Notify>,
    snapshot_path: PathBuf,
    mode: String,
) {
    // 恢复场景：从快照的最后 K 线时间继续，且不重复追加已持久化的记录/卡片。
    let mut last_time: i64 = engine.last_bar_time().unwrap_or(0);
    let mut persisted_records = engine.records().len();
    let mut persisted_cards = engine.cards().len();
    let mut ai_calls = 0usize;
    let mut ai_last_at: Option<i64> = None;
    // 连续失败计数：用于指数退避（10s→20s→40s→60s 封顶），成功后立即复位。
    let mut fail_streak: u32 = 0;
    // 缺口累计与最近一次描述：只提示，不补造 K 线。
    let mut gap_count: u64 = 0;
    let mut last_gap: Option<String> = None;

    // 自动开仓也走共享风控：熔断/单笔/持仓/当日亏损与手动下单同一套口径。
    // 复用 broker 的 `RiskManager::check` / `RiskGate` / `RiskReason`，不另起限额逻辑；
    // 账户快照取共享交易日志（含手动单与已同步的自动单）；同一轮批量内刚成交、
    // 尚未同步的持仓至多滞后一根 K 线（轮询 10s、周期通常 ≥1m，影响可忽略）。
    let risk_handle = state.risk.clone();
    let journal_handle = state.journal.clone();
    let default_qty = engine.configured_qty();
    engine.set_signal_risk_gate(Box::new(move |sig: &Signal| {
        let account = journal_handle.lock().unwrap().account_snapshot(now_secs());
        let req = RiskRequest {
            symbol: sig.symbol.clone(),
            side: sig.side,
            qty: sig.quantity.unwrap_or(default_qty),
            entry: sig.entry,
            reference_price: sig.entry,
            leverage: 0.0,
            requested_slippage_bps: None,
            min_notional: 0.0,
            duplicate_client_order_id: false,
        };
        risk_handle.lock().unwrap().check(&req, &account)
    }));

    while !stop.load(Ordering::Relaxed) {
        // 健康时每 10s 轮询；断线时指数退避，避免对交易所造成压力。
        let delay_secs = if fail_streak == 0 {
            10
        } else {
            10u64
                .saturating_mul(2u64.saturating_pow(fail_streak.saturating_sub(1).min(3)))
                .min(60)
        };
        // 停止时立即唤醒，不必等满退避间隔，保证收尾快照能及时写入。
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(delay_secs)) => {}
            _ = wake.notified() => { break; }
        }
        if stop.load(Ordering::Relaxed) {
            break;
        }

        let now = now_secs();
        let fetched = source.klines(&symbol, &interval, 200).await;
        let bars = match fetched {
            Ok(mut b) => {
                fail_streak = 0;
                {
                    let mut st = status.lock().unwrap();
                    st.connected = true;
                    st.consecutive_errors = 0;
                    st.error = None;
                }
                b.sort_by_key(|x| x.time);
                // 只保留已收盘 K 线（当前未走完的根不参与成交，避免未来函数）。
                b.into_iter()
                    .filter(|x| x.time + interval_secs <= now)
                    .collect::<Vec<_>>()
            }
            Err(e) => {
                fail_streak = fail_streak.saturating_add(1);
                let category = classify_market_error(&e);
                let mut st = status.lock().unwrap();
                st.connected = false;
                st.consecutive_errors = fail_streak;
                st.error = Some(format!(
                    "行情拉取失败（第 {fail_streak} 次，{delay_secs}s 后重试）：[{category}] {e}"
                ));
                st.updated_at = now;
                continue;
            }
        };

        if bars.is_empty() {
            continue;
        }

        let mut processed_this_round = 0usize;
        if last_time == 0 {
            // 首次：用历史做指标预热，不把历史 K 线当成新成交。
            engine.warmup_history(&bars);
            last_time = bars.last().map(|b| b.time).unwrap_or(0);
        } else {
            let new_bars: Vec<Bar> = bars
                .iter()
                .filter(|b| b.time > last_time)
                .cloned()
                .collect();
            let processed = new_bars.len();
            processed_this_round = processed;
            // 缺口检测：首根新 K 线与上一根之间跳过了若干周期，只提示不补造。
            if let Some(first) = new_bars.first() {
                if let Some(gap) = detect_gap(last_time, first.time, interval_secs) {
                    gap_count = gap_count.saturating_add(gap.missing);
                    last_gap = Some(format!(
                        "跳过 {} 根缺失 K 线（{}），指标按现有 K 线继续，不补造",
                        gap.missing,
                        format_gap_duration(gap.gap_secs)
                    ));
                    let mut st = status.lock().unwrap();
                    st.gap_count = gap_count;
                    st.last_gap = last_gap.clone();
                }
            }
            for bar in new_bars {
                engine.process_bar(bar);
                last_time = bar.time;
                if !ai_mode {
                    // EMA 模式：每根收盘立即评估，信号等待下一根开盘成交。
                    engine.generate_signal();
                }
            }
            // AI 模式：仅在本批有新收盘 K 线、空仓且无挂单（can_accept_signal）时调用。
            if ai_mode && processed > 0 && engine.can_accept_signal() {
                let now = now_secs();
                let mut skip_reason: Option<String> = None;
                if ai_max_calls > 0 && ai_calls >= ai_max_calls {
                    skip_reason = Some(format!("AI 已达最大调用次数 {ai_max_calls}，本根改用 EMA"));
                } else if let Some(last) = ai_last_at {
                    if ai_cooldown_secs > 0 && now - last < ai_cooldown_secs as i64 {
                        let wait = ai_cooldown_secs as i64 - (now - last);
                        skip_reason = Some(format!("AI 冷却中，还需 {wait}s，本根改用 EMA"));
                    }
                }

                if let Some(reason) = skip_reason {
                    // 限频时不调用 LLM，直接用 EMA 兜底，保持逐根推进。
                    engine.generate_signal();
                    status.lock().unwrap().ai_note = Some(reason);
                } else {
                    ai_calls += 1;
                    ai_last_at = Some(now);
                    match ai_live_decide(&state, source.label(), &symbol, &interval, &mut engine)
                        .await
                    {
                        Ok(Some(note)) => {
                            status.lock().unwrap().ai_note = Some(note);
                        }
                        Ok(None) => {}
                        Err(e) => {
                            // AI 不可用/解析失败时回退 EMA，保证会话不中断。
                            engine.generate_signal();
                            status.lock().unwrap().ai_note =
                                Some(format!("AI 不可用，已回退 EMA：{e}"));
                        }
                    }
                }
            }
        }

        // 持久化新增交易记录（重新分配订单号，避免与既有日志冲突）。
        let all_records = engine.records();
        if all_records.len() > persisted_records {
            let fresh = &all_records[persisted_records..];
            let mut journal = state.journal.lock().unwrap();
            let base_id = journal
                .records()
                .iter()
                .map(|r| r.order_id)
                .max()
                .unwrap_or(0)
                + 1;
            for (idx, mut rec) in fresh.iter().cloned().enumerate() {
                rec.order_id = base_id + idx as u64;
                journal.open(rec);
            }
            drop(journal);
            state.save_journal();
            persisted_records = all_records.len();
        }

        // 持久化新增经验卡。
        let all_cards = engine.cards();
        if all_cards.len() > persisted_cards {
            for card in &all_cards[persisted_cards..] {
                let _ = state.cards.add(card);
            }
            persisted_cards = all_cards.len();
        }

        // 每处理一批新 K 线就落盘一次快照，崩溃/被强制结束时也能恢复最近状态，
        // 不必只依赖循环正常退出时的最后一次写入。
        if processed_this_round > 0 {
            save_snapshot(&snapshot_path, &engine, &mode);
        }

        let summary = engine.summary();
        let recent: Vec<TradeRecord> = engine.records().iter().rev().take(10).cloned().collect();
        let mut st = status.lock().unwrap();
        st.last_bar_time = engine.last_bar_time();
        st.last_price = engine.last_close();
        st.position_open = engine.has_position();
        st.signals = engine.signals_count();
        st.closed = summary.closed;
        st.total_net_r = summary.total_net_r;
        st.recent_records = recent;
        st.last_signal_reason = engine.last_signal_reason().map(str::to_string);
        st.ai_calls = ai_calls;
        st.ai_last_at = ai_last_at;
        st.risk_rejections = engine.risk_rejections();
        st.last_risk_block = engine.last_risk_block().map(str::to_string);
        st.last_signal_reject = engine.last_signal_reject().map(|r| r.kind().to_string());
        st.gap_count = gap_count;
        st.last_gap = last_gap.clone();
        st.error = None;
        st.updated_at = now;
    }

    // 每轮落盘快照（原子写），重启后可恢复持仓/挂单/日志。
    save_snapshot(&snapshot_path, &engine, &mode);

    let mut st = status.lock().unwrap();
    st.running = false;
    st.updated_at = now_secs();
}

/// 快照文件路径：按交易所/交易对/周期/信号源区分。
fn snapshot_path(
    data_dir: &Path,
    exchange: &str,
    symbol: &Symbol,
    interval: &str,
    mode: &str,
) -> PathBuf {
    data_dir.join("live").join(format!(
        "live_{}_{}_{}_{}.json",
        exchange,
        symbol.compact(),
        interval,
        mode
    ))
}

/// 仅当快照参数与本次启动完全一致时才恢复，避免错配交易对/数量/周期。
fn load_snapshot(
    path: &Path,
    req: &LiveStartReq,
    mode: &str,
    symbol: &Symbol,
) -> Option<LiveSnapshot> {
    let raw = std::fs::read(path).ok()?;
    let snap: LiveSnapshot = serde_json::from_slice(&raw).ok()?;
    let qty_ok = (snap.qty - req.qty).abs() < 1e-9;
    let symbol_ok = snap.symbol == symbol.compact();
    let params_ok = snap.mode == mode
        && snap.cycle == req.interval
        && snap.fast == req.fast
        && snap.slow == req.slow
        && qty_ok
        && symbol_ok;
    if params_ok {
        Some(snap)
    } else {
        eprintln!("[live] 快照参数不匹配，忽略: {}", path.display());
        None
    }
}

/// 原子写入引擎快照（先写临时文件再 rename），失败仅记录日志不影响轮询。
fn save_snapshot(path: &Path, engine: &LiveEngine, mode: &str) {
    if let Some(parent) = path.parent() {
        if std::fs::create_dir_all(parent).is_err() {
            return;
        }
    }
    let Ok(json) = serde_json::to_vec_pretty(&engine.snapshot(mode)) else {
        return;
    };
    let tmp = path.with_file_name(format!(
        "{}.tmp",
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("live.json")
    ));
    if std::fs::write(&tmp, json).is_ok() {
        let _ = std::fs::rename(&tmp, path);
    }
}

/// AI 实时决策：取最近 K 线与未归档经验卡，调用 LLM，解析并注入引擎。
///
/// 返回 `Ok(Some(note))` 表示已产生并注入信号（或 AI 选择观望）；
/// `Ok(None)` 表示当前不满足开仓条件；`Err` 表示调用/解析失败，由调用方回退 EMA。
async fn ai_live_decide(
    state: &AppState,
    exchange: &str,
    symbol: &Symbol,
    interval: &str,
    engine: &mut LiveEngine,
) -> Result<Option<String>, String> {
    let bars = engine.bars();
    if bars.len() < 25 {
        return Ok(None);
    }
    let lookback = 100;
    let recent: Vec<Bar> = bars[bars.len().saturating_sub(lookback)..].to_vec();
    let cards = state.cards.list(Some(interval), false);

    let prompt = user_prompt(&symbol.ccxt(), interval, &format_bars(&recent), &cards);
    let client = state.ai_client();
    let completion = client
        .chat(
            vec![
                ChatMessage::system(system_prompt()),
                ChatMessage::user(prompt),
            ],
            true,
        )
        .await
        .map_err(|e| format!("LLM 调用失败: {e}"))?;

    let decision =
        parse_ai_decision(&completion.content).map_err(|e| format!("AI 返回无法解析: {e}"))?;

    let now = now_secs();
    let expires_at = interval_seconds(interval).map(|secs| now + secs * 2);
    let model = client.config().model.clone();

    state.append_ai_decision(crate::AiDecisionRecord {
        ts: now,
        source: "live".to_string(),
        symbol: symbol.ccxt(),
        interval: interval.to_string(),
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

    if !decision.is_entry_action() {
        return Ok(Some("AI 选择观望（skip/modify/cancel）".to_string()));
    }

    // 若 AI 未给全价位，用最近 ATR 推导止损/止盈。
    let highs: Vec<f64> = recent.iter().map(|b| b.high).collect();
    let lows: Vec<f64> = recent.iter().map(|b| b.low).collect();
    let closes: Vec<f64> = recent.iter().map(|b| b.close).collect();
    let atr_last = atr(&highs, &lows, &closes, 14)
        .last()
        .copied()
        .unwrap_or(0.0);

    let legacy =
        DecisionMapStrategy::signal_from_decision_with_model(&decision, atr_last, Some(model))
            .ok_or_else(|| "AI 决策方向无法识别".to_string())?;
    let reason = legacy.reason.clone();

    // 统一信号：携带 source=ai、模型、置信度、生成时间、有效期与理由。
    let mut sig = legacy.to_signal(exchange, &symbol.compact(), now);
    sig.confidence = decision.confidence;
    sig.expires_at = expires_at;
    if sig.source != SOURCE_AI {
        sig.source = SOURCE_AI.to_string();
    }

    // 边界：AI 信号只注入本地引擎 PaperBroker；本函数不持有、也不调用任何真实交易客户端，
    // 真实合约订单只能由 Web 手动 handler 在凭据开关、二次确认、风控与幂等校验后提交。
    let outcome = engine.inject_unified(sig, now);
    if outcome.accepted {
        Ok(Some(format!("AI 信号：{reason}")))
    } else {
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_market_is_sim() {
        for ex in ["local", "SIM", "offline", "demo"] {
            assert!(
                matches!(build_live_market(ex), Ok(LiveMarket::Sim)),
                "{ex} 应走离线模拟"
            );
        }
    }

    #[test]
    fn futures_exchanges_build_remote() {
        for ex in ["binance", "gate", "okx"] {
            let market = build_live_market(ex).unwrap();
            match market {
                LiveMarket::Remote(source) => assert_eq!(source.id().as_str(), ex),
                LiveMarket::Sim => panic!("{ex} 应构造合约行情源"),
            }
        }
    }

    #[test]
    fn unsupported_futures_exchange_errors() {
        // bybit 暂无合约公共行情适配器，应明确报错而不是回退现货。
        let err = build_live_market("bybit").unwrap_err();
        assert!(
            err.contains("合约公共行情尚未适配") || err.contains("合约行情源初始化失败"),
            "got: {err}"
        );
    }

    #[test]
    fn unknown_exchange_errors() {
        assert!(build_live_market("nope").is_err());
    }

    #[test]
    fn classify_market_error_categories() {
        assert_eq!(
            classify_market_error(&ExchangeError::Invalid("bad symbol".into())),
            "交易对或参数错误"
        );
        assert_eq!(
            classify_market_error(&ExchangeError::Unsupported("no futures".into())),
            "该交易所/接口尚未适配"
        );
        assert_eq!(
            classify_market_error(&ExchangeError::Auth("bad key".into())),
            "权限或凭据错误"
        );
        assert_eq!(
            classify_market_error(&ExchangeError::RateLimited),
            "触发限流"
        );
        assert_eq!(
            classify_market_error(&ExchangeError::Api {
                code: 401,
                msg: "unauthorized".into()
            }),
            "权限或凭据错误"
        );
        assert_eq!(
            classify_market_error(&ExchangeError::Api {
                code: 429,
                msg: "rate limit".into()
            }),
            "触发限流"
        );
        assert_eq!(
            classify_market_error(&ExchangeError::Api {
                code: 1121,
                msg: "invalid symbol".into()
            }),
            "交易对或参数错误"
        );
        assert_eq!(
            classify_market_error(&ExchangeError::Api {
                code: -1001,
                msg: "unknown".into()
            }),
            "交易所返回错误"
        );
        let json_err = serde_json::from_str::<serde_json::Value>("{").unwrap_err();
        assert_eq!(
            classify_market_error(&ExchangeError::Json(json_err)),
            "响应解析失败"
        );
    }

    #[test]
    fn snapshot_save_load_roundtrip_and_mismatch_rejected() {
        let dir = std::env::temp_dir().join(format!("set-live-snap-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("live_binance_BTCUSDT_15m_ema.json");
        let symbol = Symbol::parse("BTC/USDT").unwrap();
        let cfg = EngineConfig {
            symbol: symbol.compact(),
            qty: 0.1,
            fast: 9,
            slow: 21,
            cycle: "15m".to_string(),
            strategy_name: "EMA基线(实时)".to_string(),
            ..EngineConfig::default()
        };
        let engine = LiveEngine::new(cfg, Box::new(EmaStrategy::new(9, 21, 14)));
        save_snapshot(&path, &engine, "ema");

        let req = LiveStartReq {
            exchange: "binance".into(),
            symbol: "BTC/USDT".into(),
            interval: "15m".into(),
            qty: 0.1,
            fast: 9,
            slow: 21,
            strategy: "ema".into(),
            ai_cooldown_secs: 0,
            ai_max_calls: 0,
        };
        // 参数完全匹配时可恢复。
        assert!(load_snapshot(&path, &req, "ema", &symbol).is_some());
        // 数量不一致拒绝，避免错配仓位。
        let mut bad = req.clone();
        bad.qty = 0.2;
        assert!(load_snapshot(&path, &bad, "ema", &symbol).is_none());
        // 周期不一致拒绝。
        let mut bad = req.clone();
        bad.interval = "1h".into();
        assert!(load_snapshot(&path, &bad, "ema", &symbol).is_none());
        // 信号源模式不一致拒绝。
        assert!(load_snapshot(&path, &req, "ai", &symbol).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn detect_gap_contiguous_and_invalid() {
        // 相邻一根：无缺口。
        assert!(detect_gap(1000, 1060, 60).is_none());
        // 刚好超过一个周期但不足两根：保守不计。
        assert!(detect_gap(1000, 1061, 60).is_none());
        // 非法参数：周期为 0、上一根时间为 0、新根不晚于上一根。
        assert!(detect_gap(1000, 2000, 0).is_none());
        assert!(detect_gap(0, 2000, 60).is_none());
        assert!(detect_gap(2000, 1000, 60).is_none());
    }

    #[test]
    fn detect_gap_counts_missing_candles() {
        // 跨度 2 个周期：中间缺 1 根。
        let g = detect_gap(1000, 1120, 60).unwrap();
        assert_eq!(g.missing, 1);
        assert_eq!(g.gap_secs, 60);
        // 跨度 4 个周期：中间缺 3 根。
        let g = detect_gap(1000, 1240, 60).unwrap();
        assert_eq!(g.missing, 3);
        assert_eq!(g.gap_secs, 180);
    }

    #[test]
    fn format_gap_duration_readable() {
        assert_eq!(format_gap_duration(60), "约 1 分钟");
        assert_eq!(format_gap_duration(1800), "约 30 分钟");
        assert_eq!(format_gap_duration(3600), "约 1 小时");
        assert_eq!(format_gap_duration(7200), "约 2 小时");
    }
}
