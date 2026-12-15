# SET Rust 重写 · 进度与接续说明

> 分支：`feat/rust-full-rewrite`。目标：把 Python 版 Self-Evolving Trader 迁移为
> 多交易所、可模拟/实盘、带美观 GUI、可打包为 Windows 单 exe 的 Rust 实现。
>
> 本文档随迭代更新；最后更新：2026-12-15。

## 1. 当前状态（可编译、可测试、CI 绿）

工作区 `set-rs/`，5 个 crate，**113 个单元测试全部通过**，release 构建通过；
桌面端 `cargo check --features desktop` 通过（Tauri 2 单实例/托盘）。

### 规则与风控的可配置性

- `RulePolicy`：方向校验、TP1 盈亏比夹区间（默认 1.0–1.5）、TP2 顺序、最小 ATR
  点距均可独立开关；`permissive()` 一键全关（仅保留价格有限性等基础校验）。
- `RiskManager`：数值限额可 `set_enabled(false)`（回测/自定义策略），但一键熔断
  `kill()` 始终生效。
- `TradingMode`：`Backtest / Paper / Live`；只有 `Live` 允许真实下单，且需界面显式
  切换 + 二次确认。

| Crate | 职责 | 状态 |
|---|---|---|
| `set-core` | 配置/周期/数据路径、EMA 与 Wilder ATR（对齐 pandas 口径）、K 线/周期模型 | ✅ 11 测试 |
| `set-broker` | 订单/成交/账户、TP1 盈亏比与点距校验、**可开关规则策略**、风控限额/熔断（限额可关、熔断常驻）、**OHLC 模拟撮合（TP1 半仓/成本 R）**、交易模式（回测/模拟/实盘） | ✅ 26 测试 |
| `set-data` | CSV/内存数据源（秒/毫秒自动识别、排序去重）；parquet 待接入 | ✅ 5 测试 |
| `set-exchange` | 交易所枚举/归一化、`MarketData` trait；公共行情 **Binance/Bybit/OKX/Gate/火币**；私有 HMAC：Binance(SHA256)、Gate(SHA512)、火币(SHA256+Base64)，含余额/限价单/撤单与 `allow_trading` 安全开关 | ✅ 35 测试 |
| `set-decision` | 三重障碍标签（MFE/MAE/TP/SL/时间）、OpenAI 兼容 LLM 客户端（重试/脱敏） | ✅ 10 测试 |
| `set-cli` | 版本/自检、`data inspect <csv>` | ✅ 可运行 |

GitHub Actions（`.github/workflows/ci.yml`）在 Ubuntu + Windows 上跑 `cargo test`，
Windows 构建并上传 `set-cli.exe`，Linux 上传 `set-cli`。

## 2. 怎么在本机跑

```bash
# 需要 Rust 1.75+（当前开发机为 1.100）
cd set-rs
cargo test --workspace
cargo build --release --workspace

# 检查一份 CSV（列：time/open/high/low/close/tick_volume，秒或毫秒均可）
cargo run --release -p set-cli -- data inspect ../examples/sample_m15.csv
```

parquet 数据先转 CSV（无需 Rust 侧 arrow 依赖）：

```bash
python tools/parquet_to_csv.py D:/path/M15.parquet M15.csv
```

## 3. 已对齐的关键口径（迁移时不要改）

- 周期秒数：1m=60、5m=300、15m=900、30m=1800、1h=3600、2h=7200、4h=14400、1d=86400。
- `TF_PAIR`：1m→15m、5m→30m、15m→1h、30m→2h、1h→4h、4h→1d。
- EMA：`ewm(adjust=False, min_periods=n)`，从第 0 根递推、第 n 根起输出。
- ATR：Wilder 平滑（`alpha=1/n`）。
- 策略默认值：WARMUP=200、MAX_BARS=80、ATR_PERIOD=14、ATR_MULT=0.75、
  MIN_TP1_ATR=3.0、MAX_TP1_RETRY=2 等（见 `set-core/src/config.rs`）。
- 撮合：向上触发=买入止损/卖出限价（`high>=entry`），向下触发=买入限价/卖出止损；
  同根同时碰止损与止盈且无 tick 时**保守按止损**；TP1 平半仓，剩余半仓保留原止损到 TP2。
- 成本：`rate=(spread/2+slippage+commission)/1e4`，默认全 0。
- 标签：R=`方向*(px-entry)/risk`，同根双触记 `sl`，MFE/MAE 与三位小数对齐 Python。

## 4. 尚未迁移（按优先级）

1. **数据层补 parquet**：用 `arrow`/`parquet`（可选 feature `parquet`）直接读
   `time/open/high/low/close/tick_volume`；tick 回放（`ms/bid_p/ask_p`）。
2. **决策引擎闭环**：提示词 `prompt.py`、经验卡 `cards.py`/`card_features.py`、
   动作解析、`EpisodeRunner` 逐根推进；用 Python golden 数据做一致性对比。
3. **回测运行器**：把 `sim/runner.py`、`engine.py` 的状态机迁移为 Rust，
   输出每局 R、标签、成交明细与统计报表。
4. **交易所适配扩展**：在 `MarketData`/交易 trait 下接 Bybit/OKX/Bitget 等；
   私有交易（HMAC 签名、下单/撤单/余额/持仓）、精度与限速、WebSocket 行情。
5. **GUI（Tauri 2 倾向）**：Rust 后端 + 现代 Web 前端，复用现有 lightweight-charts
   K 线；配置页、经验卡、实时状态、日志、回测报告。需要：
   - 数据目录/配置目录与密钥本地加密（不要明文存 `.env`/`.live_settings.json`）；
   - Windows 单 exe / NSIS 安装包、代码签名（可选）、开机自启、WebView2 引导。
6. **实盘安全**：默认模拟盘；实盘需显式开关 + 二次确认；仅“读取+交易”权限、
   禁止提币、IP 白名单、限额/熔断/日亏停机；不绕过交易所风控、不做刷单/高频对倒。

## 4.1 面向界面的管理能力（本轮新增）

- **经验卡可视化管理**（`set-decision::cards::CardStore`）：按周期 JSONL 存储，
  支持列表/按周期筛选、单张删除、整周期或全部清空、编辑用户备注 `note`、
  修改 AI 理由 `reason`、归档/恢复（软删除）。字段与 Python `sim/cards.py`
  的 `decision`/`result` 嵌套兼容，旧卡片可直接读取。
- **交易日志**（`set-broker::journal::TradeJournal`）：按"一笔完整交易"聚合
  开仓/平仓/出场原因/净 R，提供持仓中列表与汇总（胜率、总 R、平均 R），
  供 GUI 一键查看"AI 下了什么单、何时平、盈亏多少"。
- **手动改价/手动下单**（`set-broker::intent::OrderIntent` + `OrderSource`）：
  区分 AI 单与人工单；人工单默认跳过 AI 规则的自动盈亏比修正，保留基础合法性
  校验，来源写入日志便于复盘。
- **实盘确认强度可配置**（`mode::LiveConfirm`）：`none`（不弹二次确认，仍需
  手动切换模式）/`single`（默认一次）/`double`（两次）。熔断、密钥安全与
  禁提币等底线不随确认级别关闭。

> 说明：AI 决策本身输出完整价位（entry/sl/tp1/tp2），止盈分两批——TP1 平半仓、
> 剩余仓位以原止损扛到 TP2（与 Python 一致）。手动改价入口与上述存储/日志的
> GUI 绑定将在界面阶段完成；当前为可单测的后端能力。

## 4.2 本地 Web 控制台（本轮新增，可直接体验）

- 新 crate `set-web`（axum + rust-embed，静态页面内嵌，单 exe 无外部资源），
  CLI 新增 `serve [--port] [--data-dir] [--no-open]`，启动后自动开浏览器。
- 页面四个标签：
  - **交易总览**：总交易/已平仓/持仓中/胜率/累计净 R/平均 R，逐笔展示方向、
    入场、SL、TP1/TP2、数量、开平仓时间、结果与净 R。
  - **经验卡**：按周期筛选、显示已归档、编辑备注、归档/恢复、删除、清空。
  - **手动下单**：多空/订单类型/数量/入场/SL/TP1/TP2，方向性提示（不强制阻断），
    写入本地交易日志；明确标注当前不发送真实订单。
  - **设置**：回测/模拟/实盘模式 + 实盘确认级别（none/single/double），
    前端按级别执行 0/1/2 次确认；安全底线不关闭。
  - **下单规则开关**：方向一致性、盈亏比区间、TP2 顺序、最小 ATR 点距可逐项
    开关，盈亏比上下限与 ATR 倍数可调（`GET/PUT /api/rules`，持久化 `rules.json`）；
    仅作用于 AI 单，手动单默认不自动修正。
- 持久化：`cards/<周期>.jsonl`、`trades.jsonl`、`settings.json`（默认
  `%APPDATA%/SET`，可用 `--data-dir`/`SET_DATA_DIR` 覆盖），重启不丢。
- 已在 Linux 本机用 curl 端到端验证：健康检查、卡片增/查/备注/删除、
  手动下单、汇总、模式切换、重启持久化、参数校验。
- CI（`.github/workflows/ci.yml`）Windows 产物改为 `SET.exe` 并附带使用说明，
  打包为 `SET-windows-x86_64`；release 单文件约 1.9 MB（strip + thin LTO）。

## 4.3 回测/模拟自动交易闭环（本轮新增）

- 新 crate `set-engine`：`BacktestRunner` 逐根 K 线运行。当前内置**确定性
  EMA 金叉/死叉 + ATR 止损止盈**基线（无 LLM 也能跑通），信号在收盘确认、
  次根开盘提交（避免未来函数），经 `PaperBroker` 完成 TP1 半仓、TP2/止损/超时，
  产出 `TradeRecord` 与汇总（胜率、累计/平均净 R）。
- `PaperBroker` 新增 `exits: Vec<ExitRecord>`（含出场原因、价格、时间、扣成本净 R），
  供引擎与交易日志使用。
- CLI：`set-cli backtest <csv> [--qty] [--fast] [--slow]`，打印汇总与最近交易。
- Web：`POST /api/backtest`（`{path,qty,fast,slow}`）读取 CSV、运行并把结果
  重新编号并入持久化交易日志；交易总览页新增"运行回测"面板。
- 引擎单测 2 个（合成数据跑通、宽松规则也可运行）；全工作区测试通过。

## 4.4 回测自动沉淀经验卡（本轮新增）

- 每笔平仓（止盈/止损/超时/末尾强平）在写入交易日志的同时，由
  `close_and_card` 生成一张 `ExperienceCard`：含周期、策略名、入场/止损/TP1/TP2、
  出场结果与净 R；`BacktestResult.cards` 返回。
- Web `POST /api/backtest` 把卡片按周期写入 `CardStore`（`cards/<cycle>.jsonl`），
  响应新增 `cards_added`；前端提示生成数量，可直接在「经验卡」页备注/归档/删除。
- 卡片 `card_id` 形如 `bt_<order_id>_<closed_time>`，与 Python 卡片字段兼容
  （`decision`/`result` 嵌套结构）。
- 引擎单测断言"平仓数 == 卡片数"且卡片含 decision/result；全工作区 72 个测试通过。

## 4.5 可替换信号源与 AI 决策解析（本轮新增）

- 引擎新增 `Strategy` trait（`prepare/warmup/evaluate`）与 `StrategySignal`
  （方向、ATR、可选完整价位、理由）。`BacktestRunner` 改为持有 `Box<dyn Strategy>`，
  新增 `with_strategy`；默认仍是 `EmaStrategy`（金叉/死叉）。
- 内置：
  - `EmaStrategy`：指标预计算，行为与旧内联逻辑一致；
  - `ScriptedStrategy`：按 K 线索引返回预设信号，用于确定性测试；
  - `DecisionMapStrategy`：把离线批量得到的 AI 决策按索引注入，`skip/modify/cancel`
    与非法方向被忽略，缺失价位由 ATR 推导。
- `set-decision` 新增 `ai_decision`：
  - `parse_ai_decision` 兼容 ```json 代码块、前后缀文字、`decision` 嵌套、字符串数字；
  - `system_prompt` / `user_prompt`（最近 K 线 + 相关经验卡），并内置风控底线约束。
- Web 新增 `POST /api/ai/decide`：读取 CSV 最近 N 根、检索该周期未归档经验卡、
  调用 OpenAI 兼容接口并解析；**只分析不下单**，返回价位与理由。回测面板新增
  "AI 分析当前数据"按钮，可把结果一键填入手动下单表单（仍需人工核对提交）。
- 测试：`set-decision` 20 个、`set-engine` 4 个；全工作区 75 个测试通过，release 构建通过。

> 说明：逐根实时 LLM 回测成本高且引擎为同步模型，当前 AI 以"离线批量决策映射 +
> 单次看盘分析"两种方式接入；实时模拟盘（行情驱动、异步决策）在下一步实现。
> 基线策略仅用于打通工程闭环与验证撮合/日志口径，**不是**原版 AI 决策；
> 后续对齐 Python `EpisodeRunner` 的逐根口径与经验卡检索排序。

## 5. 已知差异与风险

- 成交当根的精细区间推断（Python `_entry_bar_exit`）目前用统一保守 OHLC 规则，
  可能略高估不利成交；tick 判先后待数据层补齐后对齐。
- 交易所私有接口、合约/杠杆/资金费、不同交易所精度与错误码尚未实现。
- 国内网络访问币安等可能受限，可用 `BINANCE_API_BASE` 指向可用端点；
  合规风险见 `docs/ARCHITECTURE.md` 与 README。
- GitHub Actions 产物目前是 **CLI 自检程序**，不是最终 GUI；GUI 接入后才会产出
  完整 Windows 应用 exe/安装包。

## 5.1 桌面壳（Tauri）现状与计划

- 当前"界面"是 `set-web` 内嵌的单页控制台（rust-embed，随 `SET.exe` 分发），
  启动后由系统浏览器打开；**尚未接入 Tauri 原生窗口/托盘/安装包**。
- 本轮做了界面打磨：顶部服务健康指示灯（30s 轮询 `/api/health`）、
  移动端导航横滑、表格横向滚动、窄屏自适应。
- 已落地（`crates/set-desktop`）：
  1. Tauri 2 工程，前端直接复用 `set-web/static`（vanilla JS，无需 Node 构建链）；
  2. `set-web` 新增 `default_data_dir()` 与 `start_ephemeral()`（随机本地端口、后台 axum）；
     桌面壳用独立 tokio runtime 拉起服务，再用 `WebviewWindowBuilder` 加载 `http://127.0.0.1:<port>`；
  3. `tauri.conf.json`（1280×860、最小 960×640、NSIS/MSI、图标）、`capabilities/default.json`
     （仅 `core:default`）、Pillow 生成的 PNG/ICO/ICNS 图标；
  4. Tauri 依赖为**可选 feature `desktop`**，默认 `cargo test --workspace` 只编译占位 main，
     不影响现有 CI；独立工作流 `.github/workflows/tauri.yml` 在 windows-latest 做
     `cargo check --features desktop` 与 `cargo tauri build`（NSIS/MSI）。
- 已验证（2026-12-13，run 49098438086）：windows-latest 上 `cargo check --features desktop`
  与 `cargo tauri build` 均成功，产物 `SET_0.1.0_x64-setup.exe`（NSIS，约 3.2MB）与
  `SET_0.1.0_x64_en-US.msi`（约 4.7MB），artifact 名 `SET-tauri-windows`。
- 2026-12-13 新增（`set-desktop/src/main.rs`，均在 `desktop` feature 内）：
  1. **单实例**：`tauri-plugin-single-instance`，第二次启动时聚焦并还原已有窗口，
     不再重复拉起本地服务/端口；
  2. **系统托盘**：`TrayIconBuilder` 菜单"显示窗口/退出 SET"，左键单击在显示/隐藏间切换；
     点窗口关闭按钮改为隐藏到托盘（托盘构建失败时回退为默认关闭即退出）；
  3. **自动更新骨架**：`tauri.conf.updater.example.json` 给出 updater 插件配置模板与
     签名/发布步骤；因需要 minisign 密钥与静态更新源，未写入正式 `tauri.conf.json`、
     未默认启用 `tauri-plugin-updater`，避免无密钥时更新检查报错。
- 已在本机（Ubuntu 22.04，安装 webkit2gtk-4.1/gtk3 等依赖）`cargo check --features desktop`
  通过（Tauri 2.13.1、single-instance 2.5.5）；托盘/单实例的实际窗口行为仍需 Windows/macOS 实测。
- 待真实 Windows 实测：WebView2 运行时、端口占用/防火墙、托盘图标与关闭行为、单实例聚焦。
- 后续可选：开机自启、代码签名（EV/OV）、配置真实更新源并启用 updater、更新下载进度 UI。

## 5.2 多交易所公共行情 + 实时模拟盘（2026-12-13）

### 多交易所行情（`set-exchange`）
- 新增 `bybit.rs`（Bybit v5：`/v5/market/kline`、`/v5/market/tickers`）与
  `okx.rs`（OKX v5：`/api/v5/market/candles`、`/api/v5/market/ticker`），
  与既有 `binance.rs` 共用 `http.rs`（超时、HTTP 429/403/418 限流归一、JSON 错误码）。
- 统一处理：毫秒→秒、K 线倒序转正序、交易对格式（Bybit/币安 `BTCUSDT`，
  OKX `BTC-USDT`）、周期映射（`1h→60/1H`、`4h→240/4H`、`1d→D/1D`）、
  业务错误码（Bybit 必须 `retCode==0`，OKX 必须 `code=="0"`，HTTP 200 也可能报错）。
- `source.rs` 提供 `MarketSource` 枚举与 `from_id/with_base` 工厂，
  实现统一 `MarketData` trait；`ExchangeId` 已含 Binance/Bybit/OKX/Bitget/
  Coinbase/Kraken/Gate。各交易所可用 `*_API_BASE` 环境变量指向代理/备用域名。
- 解析单测覆盖 Bybit/OKX 倒序、周期映射、交易对格式；`set-exchange` 共 10 个测试。
- 其他候选（尚未适配，落地前需再核实字段/限速）：Coinbase v3 candles、
  Kraken OHLC、Gate v4 candlesticks、Bitget v2、MEXC、HTX。

### 增量实时引擎（`set-engine`）
- 新增 `live.rs` 的 `LiveEngine`：保留券商/挂单/成交/日志/经验卡状态，
  `process_bar`（开盘提交上一根信号→撮合→成交/平仓/超时）、
  `generate_signal`（收盘评估，信号等下一根）、`warmup_history`（只预热指标不成交）、
  `finalize`（末尾强平）。
- 批量 `BacktestRunner.run` 改为复用 `LiveEngine.feed`，保证实时与回测逐根口径一致；
  `Strategy` 增加 `clone_box`（trait object 加 `Send` 以跨 tokio 任务）。
- 新增增量/批量逐笔一致性回归测试（信号数、平仓数、累计净 R、经验卡数、每笔净 R）。

### Web 实时会话（`set-web`）
- 新增 `live.rs`：`LiveManager` 后台 tokio 轮询（10s），每次拉最近 200 根，
  仅喂入**已收盘** K 线（`time + 周期秒数 <= now`），首次用历史预热；
  新增平仓记录并入共享交易日志（重排订单号）、经验卡写入 CardStore。
- 路由：`POST /api/live/start`、`POST /api/live/stop`、`GET /api/live/status`；
  前端新增「实时模拟」页（交易所/交易对/周期/数量、启停、状态卡片、最近 10 笔），
  每 5s 轮询状态。停止时保留持仓、不自动平仓。
- CLI 新增 `set-cli fetch <exchange> <symbol> <interval> [limit]` 验证行情连通性。
- 仅读公共行情 + 纸面模拟，不做任何真实下单；沙箱无外网，未做真实联网验证，
  需在可访问对应交易所的网络环境实测。

### 实时会话接入 AI 逐根决策（EMA 失败回退）

- `LiveEngine` 新增 `inject_signal()`（仅空仓、无挂单、已过预热时接受外部信号）、
  `can_accept_signal()`、`last_signal_reason()`；`generate_signal` 复用同一守卫。
- 实时会话支持 `strategy="ai"`：每根新收盘 K 线取最近 100 根 + 本周期未归档经验卡，
  用与回测一致的提示词和 LLM（`parse_ai_decision`），把 AI 给的入场/止损/止盈转成
  带 ATR 兜底价位的信号注入；AI 观望、缺 Key、调用或解析失败时自动回退 EMA，
  状态写入 `ai_note`，不中断模拟。
- 前端「实时模拟」新增信号源下拉（EMA / AI），状态卡显示当前信号源、最近信号理由与 AI 提示。
- AI 限频：`ai_cooldown_secs` / `ai_max_calls`（0=不限），限频时回退 EMA 并在 `ai_note` 说明；
  状态新增 `ai_calls` / `ai_last_at`，前端可配置并显示调用次数。

### 实时会话跨重启持久化

- `LiveEngine` 新增 `LiveSnapshot`（K 线、券商持仓/挂单/成交、交易日志、经验卡、
  订单表、成交去重集合、信号与计数）与 `snapshot()/restore()/is_idle()`；
  策略对象不序列化，恢复后用历史 K 线重新 `prepare`。
- Web 每轮轮询后原子写入 `data_dir/live/live_<交易所>_<交易对>_<周期>_<模式>.json`，
  启动时仅当交易所/交易对/周期/数量/快慢线/信号源完全一致才恢复；
  恢复后从最后一根 K 线继续，不重复追加交易记录与经验卡。
- 限制：长时间停机超过最近 200 根窗口时，窗口内成交/止损无法回放，持仓以快照为准
  （后续可接历史 K 线补回放）。

### 交易所私有接口（HMAC 签名，仅现货读取/下单/撤单）

- 新增 `set-exchange/src/crypto.rs`：基于 `sha2` crate 的 SHA-256 与 RFC 2104 HMAC-SHA256、
  小写 hex；含 NIST/RFC 4231 向量与 openssl 交叉验证。
- 新增 `set-exchange/src/private.rs`：`PrivateConfig`（环境变量读取密钥、recvWindow、
  `allow_trading` 默认 false）、`PrivateTrading` trait、`BinancePrivate` 实现
  `account_balances` / `place_limit_order` / `cancel_order`，统一错误映射（401/403→Auth）。
- 安全边界：**不提供提币/杠杆/合约**；下单与撤单需显式 `with_trading()` 且经上层风控与
  二次确认；不被实时模拟自动调用；密钥不写日志。Bybit/OKX 私有签名待按同 trait 补齐。
- 沙箱无外网，未做真实联网调用；签名/参数编码/开关拦截均有单测。

### Gate.io / 火币（HTX）行情与私有接口（2026-12-13）

- `gate.rs`：公共 K 线/ticker（`BTC_USDT` 下划线、字段 `[t,vol,close,high,low,open]`）；
  私有 `GatePrivate` 用 **HMAC-SHA512**（签名串 `METHOD\npath?query\nsha512(body)\nts`，
  头 `KEY/Timestamp/SIGN`），余额 `/wallet/accounts`、下单 `POST /orders`、撤单 `DELETE /orders/{id}`。
- `huobi.rs`：公共 K 线/ticker（小写 `btcusdt`、`[id,open,close,high,low,vol,count]` 降序）；
  私有 `HuobiPrivate` 用 **HMAC-SHA256+Base64 签名 v2**（`METHOD\nhost\npath\ncanonical_query`，
  头 `Access-Key/Signature-*`），自动取现货账户 ID、聚合 trade/frozen 余额、
  `buy-limit/sell-limit` 下单与 `submitcancel` 撤单；自带 UTC ISO8601 时间戳格式化（无 chrono）。
- `crypto.rs` 增补 `sha512/hmac_sha512/base64_encode`，向量经 openssl 交叉验证。
- `ExchangeId` 增加 `Huobi`（别名 `htx/huobipro`），`MarketSource` 工厂与前端交易所下拉同步；
  Web 实时会话走通用 `ExchangeId::from_str` + `MarketSource::from_id`，无需额外改动。
- 测试：set-exchange 35 个通过；全工作区 111 个通过。真实联网与下单需用户在本机用密钥验证。
- **MT5 说明**：MetaTrader 5 无公开 REST/HMAC 接口，必须经本地 MT5 终端 + EA/Python 桥接，
  不能像交易所那样直连；集成方案见 `docs/MT5_BRIDGE.md`。

### Web 控制台界面美化与接入状态面板（2026-12-13）

- 视觉：渐变背景/标题、卡片与面板阴影、悬停上浮、按钮焦点环与按压反馈、自定义滚动条、
  tab 下划线动画、状态点脉冲、数字等宽（`tabular-nums`）、移动端横向滚动优化。
- 功能：价格按量级自适应小数位（`fmtPrice`，适配低价币）；交易对输入随交易所显示原生格式提示
  （Gate `BTC_USDT`、火币 `btcusdt`）；实时页新增运行状态横幅（交易所/交易对/周期/数量/最新价/持仓）；
  AI 会话展示最近调用时间 `ai_last_at`；设置页新增「交易所接入状态」表，明确各所行情/签名/下单边界
  与 MT5 桥接路径；页脚补充合规提示。
- 纯静态 vanilla JS，无构建链；`node` 解析校验通过，不影响 Rust 测试。
- 仍未开放：前端密钥录入/加密存储、私有余额与真实下单/撤单路由（需二次确认、风控联调）；
  Bybit/OKX 私有签名；MT5 Rust 直连（待本地桥契约确认）。

### 专业图表交易终端 `/terminal`（2026-12-13，未提交待确认）

- 新增 `crates/set-web/static/terminal.html`：深色专业交易终端布局
  （顶栏行情/状态、左自选与搜索、中央 K 线+成交量+副图、右侧下单/持仓/委托/成交、底部日志），
  统一配色/字体/间距/控件样式，等宽数字，响应式断点。
- 图表库：**TradingView lightweight-charts v4.2.0 UMD**，本地化 vendoring 到
  `static/vendor/lightweight-charts.js`（Apache-2.0），离线可用、无 npm 构建链。
  注意该 standalone 包运行时仅暴露 v3 风格 `addCandlestickSeries/addHistogramSeries/
  addLineSeries`，无 `addSeries`/系列类/`paneIndex`；副图用独立第二图表并双向同步时间轴。
- 指标：K 线、成交量、MA(5/20/60)、EMA(12/26)、BOLL(20,2)，副图 MACD/RSI/KDJ 切换；
  多周期（1m/5m/15m/30m/1h/4h/1d）、缩放、十字光标、价格/时间轴。
- 画线：水平线/趋势线/矩形/斐波那契/文字，localStorage 按交易所+交易对+周期持久化，
  可选中删除/清空。
- 订单可视化与估算：canvas 叠加入场/止损/TP1/TP2 价格线，可拖拽改价；拖动实时显示
  数量、名义价值、手续费、风险金额、盈亏比；松手弹确认（默认开启确认，「一键下单」开关默认关）。
- 下单校验：数量/价格>0、最小名义 10 USDT、多空方向与 SL/TP 顺序；确认后走既有
  `POST /api/orders/manual`（仅本地模拟日志，不发真实单）。
- 数据：新增公共行情路由 `GET /api/market/klines`（limit 10–1000，复用
  `MarketSource::klines`，上游失败 502）与 `/static/{*path}` 静态资源、`/terminal` 页面路由；
  前端异步加载（AbortController 8s 超时）+ loading/错误态，失败回退 seeded 随机游走 300 根，
  顶栏与日志明确标注「模拟数据（非真实行情）」。
- 面板：持仓/委托/成交读 `/api/live/status`、`/api/trades`；定时状态轮询+手动刷新；
  交易对搜索/自选；精度按价格量级自适应。
- 真实浏览器验证（Chromium）：300 根模拟 K 线、指标切换、画线、拖拽估算、确认弹窗、
  提交后成交表与日志闭环均通过；截图存 `docs/screenshots/terminal-*.png`。
- 仍未做（需后续确认）：真实账户余额/委托/成交的私有路由与密钥加密存储；
  按各交易所 tickSize/lotSize 的精确精度与最小量；滑点/重复下单保护；
  订单线拖拽的真实改单/撤单后端；模拟/实盘隔离目前为模式标记，无真实实盘路由；
  画线命中删除的完整回归；Bybit/OKX 私有签名、MT5 桥接。

### 信号口径/后台可靠性/幂等与冒烟（2026-12-13，分支 feature/chart-advanced-ui，未提交待确认）

- 新增 `docs/SIGNAL_SEMANTICS.md`：明确图表渲染（含未收盘根）、策略信号（仅收盘根）、
  撮合（下根开盘、同根双触保守按止损）三层口径；轮询非 tick/盘口；断线补处理与边界。
  终端图上增加「未收盘 K 线仅展示」提示。
- 实时会话 `set-web/src/live.rs`：状态新增 `connected`/`consecutive_errors`，
  断线指数退避（10→20→40→60s 封顶），恢复自动复位；失败不产生信号/成交。
- 终端告警：应用内 toast + 可选浏览器/系统 `Notification`（断线/重连/开仓/平仓），
  「开启通知」按钮；`/api/live/status` 轮询做状态跳变检测。
- 重复下单保护：前端提交锁（防双击/并发）+ 每笔确认生成 `client_order_id`；
  后端 `ORDER_IDEM` 120s 窗口幂等去重，重复请求返回首笔 `duplicate:true`，不重复写日志。
- 工程：新增 `set-rs/.gitignore`（target/、运行数据、jsonl、settings、.env、密钥、日志）；
  新增跨平台冒烟脚本 `scripts/smoke.py`（健康/终端/图表库/行情容错/状态/成交/幂等/400），
  实测全部通过；新增 `docs/BACKGROUND_TRAY.md`、`docs/PACKAGING_WINDOWS.md`。
- 测试：全工作区 111 个单测通过；`cargo build` 与 JS `node --check` 通过；
  真实浏览器验证通知按钮、脚注、toast、成交量杂标清除。
- 仍待办：真实账户/委托/成交私有路由与密钥加密；按交易所 tickSize/lotSize 精确精度；
  滑点模型；订单线拖拽的真实改单/撤单；Tauri 原生通知插件与托盘状态图标（需桌面环境验证）；
  开机自启/崩溃重启。

### AI 模型配置与决策记录持久化、单 exe 数据目录审计（2026-12-14，分支 feature/chart-advanced-ui）

- 模型配置：终端「AI」页可保存 OpenAI 兼容 `base_url`/`model`/`api_key` 到
  数据目录 `ai_config.json`（原子写），读取仅回显脱敏密钥；未配置时回退
  `SET_LLM_BASE`/`SET_LLM_MODEL`/`AI_API_KEY`/`CC_KEY`。
- 决策历史：图表分析、CSV 分析、实时逐根 AI 决策成功后均追加到
  `ai_decisions.jsonl`（内存最近 500 条 + 文件追加，重启重载），终端可查看/清空。
- 新增接口：`GET/POST /api/ai/config`、`GET /api/ai/history`、
  `POST /api/ai/history/clear`、`POST /api/ai/analyze`（直接提交当前图表 K 线）。
- 实时会话 `live.rs` 改用 `AppState::ai_client()`，复用保存的模型并落历史。
- 自包含审计：静态资源经 `rust-embed` 内嵌；所有运行期写入（cards/trades/rules/
  settings/live 快照/AI 配置与历史）均位于数据目录（Windows `%APPDATA%\SET`、
  Linux `~/.set`、`SET_DATA_DIR` 覆盖），无相对 cwd 的配置依赖；单 exe 无需
  Node/Python/外部配置。
- 安全：`ai_config.json`、`ai_decisions.jsonl` 已加入 `.gitignore`；当前密钥为
  本机明文存储，后续可接系统密钥环加密（见 `docs/AI_CONFIG.md`）。
- 测试：新增 2 个持久化往返单测（共 113 通过）；冒烟脚本新增配置保存/脱敏/历史/
  参数校验/清空用例，全部通过；浏览器实测 AI 标签页与历史渲染。
- 提交：`91436d3`（amend 后；本地，未 push；推送目标仍待确认上游或个人 fork）。

### AI 结果一键填单 + CI 触发修复/发布工作流（2026-12-14，分支 feature/chart-advanced-ui）

- AI 分析返回 `entry/sl/tp1/tp2/side` 时，结果区出现「填入下单表单」按钮；
  点击后写入价格/止损/两档止盈、按多空切换分段并跳到下单页，同时派发
  `input` 事件刷新名义价值/手续费/止损风险/盈亏比。**不会自动提交**，数量仍需
  用户确认（本地模拟盘）。浏览器实测：0.1 张、价 2500.5、SL 2450、TP1 2580、
  TP2 2650 → 名义 250.05 USDT、手续费 0.2501、风险 5.05、盈亏比 1.57。
  截图：`docs/screenshots/terminal-ai-fill-order.png`。
- 代码风格：仅对本轮改动的 `set-web` 执行 `cargo fmt`（lib.rs/live.rs 空白
  规范化）；全工作区另有约 73 个历史文件未格式化，为避免巨型评审 diff 暂不
  全量重排，也未把 `cargo fmt --check` 设为硬门禁（记为技术债）。
- CI：`ci.yml`/`tauri.yml` 触发分支补 `feature/**`（此前当前分支不触发）；
  新增非阻塞 `clippy` job（`continue-on-error`，仅报告 warning）。
- 新增 `.github/workflows/release.yml`：推送 `v*` 标签时在 Windows/Linux 构建
  `set-cli`，Windows 打包为 `SET.exe` 的 zip、Linux 打包 tar.gz，并用内置
  `GITHUB_TOKEN` 创建 GitHub Release（无需在仓库配置任何密钥）。
- 验证：`cargo test --workspace` 113 通过；`scripts/smoke.py` 全过；
  `node --check` 终端脚本通过；三个 workflow YAML 解析通过。

### 风控真正接入下单链路 + 回测绩效指标（2026-12-14，分支 feat/rust-full-rewrite）

- 风控此前只有独立单测，**web 下单与实时引擎均未调用**。本轮把 `RiskManager`
  接入 `/api/orders/manual`：下单前按 `qty*entry` 计算单笔名义、由交易日志估算
  持仓名义与 UTC 当日已实现盈亏（净 R × 初始风险还原），依次校验熔断/单笔/
  持仓/当日亏损；命中返回 403 与 `risk_blocked`。
- 新增 `GET/POST /api/risk`：查看/修改三项限额、开关、熔断；持久化到
  `risk.json`（`RiskConfig`），启动自动加载。图表终端下单区新增风控状态条与
  「一键熔断/解除熔断」按钮，下单后自动刷新。
- 回测指标扩充：`TradeJournal::performance()` 输出平均盈利/平均亏损、
  盈亏比（毛利/毛损，无亏损时为 `null` 不除零）、最大回撤（已实现 R 口径）、
  权益曲线；`BacktestResult.performance` 与 `/api/backtest` 返回，旧控制台
  回测结果展示这些字段。
- 测试：新增账户快照、绩效（回撤/盈亏比/无亏损除零）单测，全工作区 **115 通过**；
  冒烟新增 GET /api/risk、熔断 403、单笔限额 403、解除后恢复下单；浏览器实测
  熔断条与 toast。截图 `docs/screenshots/terminal-risk-kill-switch.png`。
- 当时仍未做（如实，后续提交已逐项推进）：① 实时引擎 `LiveEngine` 的自动下单接同一风控
  ——**已在「实时自动交易接入风控」一节解决**；② 真实账户余额/持仓/成交只读路由、实盘下单
  路由、密钥加密、tick/lot 精度——密钥加密与现货余额只读已完成（见「账户只读联调地基」），
  持仓/成交/实盘下单仍缺；③ 拖拽改单/平仓后端——**已完成**（见「拖拽改单/平仓闭环」）；
  ④ 回测仍是交易级 R 回撤，逐根盯市回撤、手续费/滑点敏感性与参数扫描待补。

### 模拟委托"拖拽改单/平仓"闭环（2026-12-14，分支 feat/rust-full-rewrite）

- 此前图表拖拽只改本地表单，松手还会再下一笔新单，没有改单/撤单后端。本轮补齐：
  - `TradeJournal::amend_levels`：仅允许修改**未平仓**订单的 SL/TP1/TP2（传 0 清除），
    已平仓返回 `AlreadyClosed`、负价 `InvalidPrice`、无此单 `NotFound`；入场价/数量不可改
    （已成交既成事实，改了会扭曲风险口径）。
  - `TradeJournal::close_manual`：手动平仓，按 `方向×(出场−入场)/|入场−SL|` 算净 R；
    未设止损（sl<=0）时净 R 记 `None`；重复平仓 409。
  - Web 新增 `POST /api/trades/{id}/amend`、`POST /api/trades/{id}/close`；平仓出场价
    缺省时取实时模拟最新价，仍无则 400。
  - 终端：下单成功/点委托行/「改单」进入改单态（绿色提示条 + 退出按钮），拖动图上
    止损/止盈线松手即调 amend（一键模式直接提交，否则确认）；拖入场线会提示不可改；
    委托表新增「改单/平仓」按钮，平仓可填出场价；改单/平仓后刷新委托、风控与持仓。
  - 顺手修复既有缺陷：做多/做空分段按钮此前**未绑定点击事件**，方向切换不生效，现已绑定。
- 测试：journal 新增改单、手动平仓（含无止损/重复/非法价）2 个单测，全工作区 **117 通过**；
  冒烟新增 amend 生效、400/404、平仓 +2R、重复 409、缺价 400 等用例；浏览器实测改单持久化
  （SL 59000→59500）、方向切换、委托表按钮。截图
  `docs/screenshots/terminal-drag-amend.png`、`terminal-orders-amend-close.png`。
- 仍未做（如实）：真实交易所的挂单撤单/改单（需要密钥加密、私有路由与交易所 amend 接口）；
  本地模型是"即时成交"，没有未成交限价单的挂单/撤单生命周期；手动平仓未扣手续费。

### 账户只读联调地基：凭据加密存储 + 余额路由（2026-12-14，分支 feat/rust-full-rewrite）

- 此前私有 HMAC 客户端（`set-exchange`）已能签名，但 web 层没有凭据存储与余额路由，
  密钥只能明文写在配置里。本轮补齐"只读账户"地基：
  - 新增 `set-web/src/credentials.rs`：`CredentialStore` 用 **AES-256-GCM** 加密，每条记录
    随机 12B nonce；主密钥优先取 machine-id 经 **PBKDF2-HMAC-SHA256（100000 次）** 派生，
    无 machine-id 时回退数据目录 `master.key`（0600）。密文落 `credentials.json`（文件 0600），
    接口只返回掩码（前 4 + … + 后 2）；`secret` 留空保存表示保留原值；损坏/解密失败按空库启动。
  - `set-exchange` 的 `Balance` 派生 `Serialize/Deserialize`。
  - Web 路由：`GET/POST /api/account/credentials`（列表掩码/保存）、
    `DELETE /api/account/credentials/{exchange}`、
    `GET /api/account/balances?exchange=`（**强制只读**，复用三家 `account_balances`；
    未配置 409 `configured:false`，鉴权失败 401、限频 429、其他上游错误 502）。
  - 终端新增「账户」tab：交易所选择、Key/Secret（留空不修改）、只读开关、保存/删除、
    掩码列表、余额查询表（可用/冻结）。
- 安全边界（如实）：加密防的是明文泄露与备份外泄；**不防**同时拿到数据目录与主密钥的本机攻击者。
  当前仅现货余额只读；`PrivateTrading` trait 尚无持仓/挂单/成交查询，真实下单/撤单路由、
  IP 白名单、tick/lot 精度、订单状态同步仍缺；Gate/HTX 余额路由已接但未用真实密钥联调（无网络/无 key）。
- 测试：凭据往返/掩码/磁盘无明文、更新保留 secret/删除、错误主密钥打开失败 3 个单测；
  全工作区 **120 通过**。端到端实测：保存→列表掩码、`credentials.json` 无明文且 0600、
  未配置交易所余额返回 409、空 secret 更新后 `has_secret` 仍为 true、删除后清空。

### 实时自动交易接入风控（2026-12-14，分支 feat/rust-full-rewrite）

- 此前风控只在 Web 手动下单（`POST /api/orders/manual`）生效，实时引擎的自动开仓
  （EMA/AI 信号 → 下一根开盘提交）直接 `broker.submit`，绕过熔断与限额。本轮补齐：
  - `LiveEngine` 新增可选开仓闸门 `set_risk_gate(Box<dyn FnMut(f64)->Result<(),RiskError>>)`，
    在 `process_bar` 真正提交订单前校验名义价值；被拦截则丢弃已消费的待成交信号、不挂单，
    累计 `risk_rejections` 并记录 `last_risk_block`（Debug 原因）。闸门为运行期注入，
    不进快照，恢复后由 Web 重新挂载；未注入时（回测/批量）行为与之前完全一致。
  - Web `run_loop` 启动时把共享 `RiskManager` 与 `TradeJournal` 包成闭包注入，账户快照与
    手动下单同一口径（含手动单与已同步自动单）；`LiveStatus` 新增 `risk_rejections`、
    `last_risk_block`，每轮随状态上报。
  - 终端「持仓」页顶部在有拦截时显示红色提示（中文原因 + 次数 + 解除入口），
    拦截次数增加时弹 toast；`/api/live/status` 同步返回。
- 口径与边界：熔断始终生效；单笔/持仓/当日亏损限额受风控开关控制（与手动一致）。
  同一轮轮询批量内刚成交、尚未同步进共享日志的持仓，持仓限额可能滞后至多一根 K 线
  （轮询 10s、周期通常 ≥1m，实际影响可忽略）；当日已实现盈亏在每轮成交同步后更新。
- 测试：引擎新增「闸门拦截不开仓」「闸门放行正常提交」2 个单测；全工作区 **122 通过**。
  实时循环依赖公共行情，沙箱无外网，未做真实联网端到端；闸门逻辑由单测覆盖，
  Web 注入与状态字段经编译/JS 校验。

### 回测逐根盯市（MTM）+ 成本参数暴露（2026-12-14，分支 feat/rust-full-rewrite）

- 此前绩效只有「已平仓交易级」R 回撤与权益曲线，持仓浮动盈亏不计入，且滑点/佣金/
  点差成本在 Web 回测中无法配置（`ExecutionCosts` 默认全 0）。本轮补齐：
  - `Performance` 新增 `mtm_equity_curve: Vec<EquityPoint>`、`max_drawdown_mtm_r: f64`、
    `sharpe_annualized: Option<f64>`；`performance()` 初始化为空/0/None。
  - `LiveEngine` 新增 `closed_running`（每次平仓累加 `ExitRecord.net_r`，覆盖正常止盈止损、
    超时强平、`finalize` 末尾强平三条路径）与 `record_mtm` 开关；每根收盘用
    「已实现累计 + 持仓浮动（`broker.net_r(close)`，含估算成本）」记一个点，按 time upsert，
    末尾强平覆盖当根浮动点；`restore()` 从已平仓日志还原 `closed_running`、默认不记录。
  - `run()` 开启 MTM 记录并计算逐根回撤与年化夏普：逐根收益样本标准差 × √(年化 K 线数)，
    周期解析失败或样本不足返回 `None`；新增 `max_drawdown_r`、`sharpe_annualized_r`、
    `interval_seconds`（支持 m/h/d/w）自由函数。
  - Web `BacktestReq` 新增 `spread_bps/slippage_bps/commission_bps`（可选，默认 0），
    构造 `ExecutionCosts` 写入 `EngineConfig.costs`；前端回测表单加三个 bps 输入，
    结果区分「交易级最大回撤（仅已平仓）」与「逐根盯市最大回撤/年化夏普」，
    并用内联 SVG 绘制 MTM 权益迷你曲线（含 0 轴）。
- 口径：MTM 权益 = 累计已平仓净 R（已扣成本）+ 当前持仓按当根收盘价的浮动 R（含估算成本）；
  夏普基于逐根权益差分（非成交笔），年化系数按 K 线周期换算，仅作参考。
- 验证：新增 `mtm_curve_tracks_equity_and_final_matches`（曲线末值=最终净 R）、
  `higher_costs_do_not_increase_net_r`（成本越高净 R 不增）2 个单测；全工作区 **124 通过**。
  合成 300 根 15m CSV 端到端：300 个盯市点、末值 0.303R 与累计净 R 一致、
  MTM 回撤 1.559R、年化夏普约 0.95；`node --check` 通过。

### 币安合约只读账户/持仓/挂单与撤单（2026-12-14，分支 feat/rust-full-rewrite）

- 本轮接入 Binance USD-M 永续合约的只读查询与撤单路径，**不开放下单路由、不加下单按钮、
  不接入实时引擎与风控**；现货接口、页面与行为保持不变。
  - `set-exchange` 新增 `src/futures.rs`：`BinanceFutures`（默认 base `https://fapi.binance.com`，
    HMAC-SHA256 签名、`timestamp/recvWindow`、`X-MBX-APIKEY` 与现货同一口径；签名与错误
    映射复用 `private.rs` 的 crate 内辅助）；归一化 `FuturesAccount` / `PositionRisk` /
    `FuturesOrder` / `FuturesOrderReceipt`；trait `FuturesTrading`（账户、持仓、挂单、撤单）。
    数值字段兼容交易所返回字符串数字，`reduceOnly` 兼容布尔与 `"true"/"false"` 字符串。
  - 预留底层 `place_futures_order(...)`（`POST /fapi/v1/order`）：仅做参数构造与校验
    （数量/价格为正、side ∈ BUY/SELL、position_side ∈ BOTH/LONG/SHORT、双向持仓下
    reduce-only 方向与持仓方向相反）；本层不做杠杆、保证金模式、名义价值风控判断。
  - Web 新增 `GET /api/account/futures?exchange=`（只读聚合 `{exchange, read_only, account,
    positions, open_orders}`；未配置 409；Auth 401 / 限流 429 / 其余 502；gate/huobi 合约
    暂不支持并返回中文提示）与 `POST /api/account/futures/cancel`（`{exchange, symbol,
    order_id}`；凭据 `allow_trading=false` 返回 409「未开启真实交易开关」；成功 `{ok:true}`）。
  - `terminal.html` 账户面板新增「现货 / 合约」切换；合约视图分账户权益网格、持仓表、当前
    挂单表三块渲染；撤单按钮 `confirm()` 二次确认后调撤单路由并刷新；只读时按钮禁用并提示
    需开启交易开关；盈亏按正负着色。
- 安全边界：默认只读，合约查询强制 `allow_trading=false`；撤单写操作必须凭据开启交易开关 +
  前端二次确认；下单仅为已校验的底层预留路径，Web 未注册任何下单路由；密钥不写入日志、
  响应或 git；本轮未提币、未改杠杆/保证金模式/持仓模式；未联网调用真实交易所（测试 base
  使用 `https://example.invalid`）。
- 测试（离线、无真实网络）：新增 7 个单测——账户字符串数字反序列化、持仓字符串数字反序列化、
  挂单 `reduceOnly` 字符串/布尔兼容、签名稳定小写 hex、交易关闭时撤单/下单被拒、下单参数
  校验通过 4 例、参数校验失败 6 例；全工作区 **131 通过、0 失败**；`cargo fmt --all`、
  `cargo build --offline -p set-cli` 通过；`terminal.html` 内联脚本 `node --check` 通过。
- 下一轮「合约下单」仍需用户确认：保证金模式（逐仓/全仓）、杠杆倍数、单向/双向持仓模式、
  reduce-only 平仓口径、下单类型（限价/止盈止损）与价格/数量精度及最小名义价值、二次确认
  文案与订单预览、风控限额（单笔/持仓/日亏）接入、API Key 权限范围与只读/交易权限核对。

### 合约限价下单（默认关闭 + 风控 + 二次确认）（2026-12-14，分支 feat/rust-full-rewrite）

- 本轮在只读/撤单切片之上开放 **Binance USD-M 永续合约限价单（LIMIT/GTC）**；现货接口、
  模拟盘交易日志、实时引擎与已有撤单逻辑保持不变。真实合约单**不写入**本地 `TradeJournal`，
  响应仅返回交易所回执并注明「真实订单未计入本地模拟交易日志」。
- 保守默认与边界：
  - 仅限价 `LIMIT` + `timeInForce=GTC`；`positionSide` 缺省 `BOTH`（单向持仓），前端可选
    `LONG/SHORT`（双向），但后端/前端均**不调用** `leverage` / `marginType` / 持仓模式切换
    接口；杠杆与保证金模式沿用交易所账户现有设置，前端表单明确提示。
  - reduce-only：仅单向持仓 `BOTH` 允许；`position_side` 为 `LONG/SHORT` 且 `reduce_only=true`
    时后端纯校验直接拒绝（中文说明，不发请求）；双向平仓请使用对应方向的普通平仓单。
  - 下单四道闸门：①凭据存在；②凭据 `allow_trading=true`（否则 409「未开启真实交易开关」）；
    ③请求体 `confirm=true`（否则 400，要求二次确认）；④风控 `approve` 通过。
- 后端 `set-web/src/lib.rs`：
  - 新增 `FuturesOrderReq { exchange, symbol, side, qty, price, position_side, reduce_only,
    confirm, client_order_id(预留) }`；纯函数 `validate_futures_order_req` 归一化并校验
    （交易对非空、数量/价格为正、side ∈ BUY/SELL、position_side ∈ BOTH/LONG/SHORT、
    reduce-only 与持仓方向冲突拒绝、confirm 必须为 true），便于离线单测。
  - 新增 handler `account_futures_order`，路由 `POST /api/account/futures/order`。流程：
    exchange 默认 binance（gate/huobi 返回中文不支持）→ 凭据与交易开关 → 纯校验 →
    `order_notional = qty*price` → 只读 `BinanceFutures::positions()` 取真实持仓，
    `position_notional = Σ|position_amt|*mark_price`；`Account.realized_pnl_today` 本轮无成交
    历史接口，填 0 → `risk.approve(order_notional, &account)`；风控错误文案与 HTTP 状态与
    现货 `manual_order` 完全一致（KillSwitchActive / OrderNotionalTooLarge /
    PositionNotionalTooLarge / DailyLossExceeded → 403）。
  - 持仓读取失败降级规则：风控开启且配置了持仓限额（`max_position_notional > 0`）时，读不到
    持仓**保守阻止下单**（502「无法读取真实持仓以校验持仓名义价值，已阻止下单；请稍后重试」）；
    风控关闭持仓限额时降级为 `position_notional=0`，响应带 `risk.position_check_degraded=true`
    与中文警告，仍执行单笔名义与熔断校验。
  - 风控通过后以 `allow_trading=true` 配置调 `place_futures_order`；成功返回
    `{ok, receipt, order_notional, risk:{position_notional, realized_pnl_today:0,
    position_check_degraded}, note}`；交易所错误映射沿用 Auth 401 / 限流 429 / 其余 502，
    错误信息不含 key/secret。
  - `GET /api/account/futures` 响应新增 `trading_enabled: bool`（来自凭据 `allow_trading`），
    供前端禁用下单/撤单控件。
- 前端 `terminal.html` 合约面板新增「合约下单（限价 GTC）」区块：交易对（默认 BTCUSDT）、
  BUY/SELL、数量、限价、持仓方向下拉（BOTH/LONG/SHORT）、reduce-only 勾选；实时显示名义价值
  `qty*price`（USDT）；必须勾选的确认框（真实资金、限价 GTC、杠杆/保证金沿用账户设置、
  reduce-only 含义），未勾选或输入不合法时提交按钮禁用；`trading_enabled=false` 时整表禁用并
  提示去凭据区开启交易开关；提交中按钮 loading/禁用防重复点击；成功 toast 后刷新持仓与挂单；
  失败显示后端中文错误（含风控拦截原因）。保持深色终端风格与正负盈亏着色，不影响现货模式。
- 测试（离线、无真实网络）：新增 Web 纯校验单测 7 个（合法 BOTH 单、缺 confirm、数量非正、
  价格非正、side 非法/小写归一、position_side 非法/小写归一、双向 + reduce-only 拒绝 3 例与
  BOTH + reduce-only 通过）；`set-exchange` 校验用例按新口径调整（BOTH + reduceOnly 通过；
  LONG/SHORT + reduceOnly 拒绝）。全工作区 **136 通过、0 失败**；`cargo fmt --all -- --check`
  干净；`cargo build --offline -p set-cli` 通过；`terminal.html` 内联脚本 `node --check` 通过。
- 本轮未做（留待后续 / 需用户确认）：市价单、止盈止损条件单；成交历史接口与当日已实现盈亏
  真实回填；杠杆倍数、逐仓/全仓保证金模式、单向/双向持仓模式的切换；`newClientOrderId` 幂等
  （请求字段已预留，尚未发给交易所，未做长度/字符合法性校验）；订单价格/数量精度与最小名义
  价值校验；二次确认前的订单预览与持仓反向 side 自动建议；风控限额数值与 API Key 交易权限范围
  的上线前核对。

### 合约只读字段补全 + 历史委托/成交（2026-12-14，分支 feat/rust-full-rewrite）

- 本轮补齐 Binance USD-M 永续合约只读模型字段，并新增历史委托 / 历史成交只读查询；全部接口
  强制 `allow_trading = false`，未新增任何下单、撤单以外的写路径，不调用杠杆/保证金/持仓模式接口。
- `set-exchange/src/futures.rs` 模型扩展（新增字段一律 `#[serde(default)]`；数值继续走
  `de::f64_loose`、布尔走 `de::bool_loose`；可选数值新增 `de::f64_loose_opt`，缺失/`null` → `None`）：
  - `FuturesAccount`：`total_position_initial_margin`、`total_open_order_initial_margin`、
    `max_withdraw_amount`、`total_cross_wallet_margin`（可选）。
  - `PositionRisk`：`notional`、`isolated_margin`、`isolated_wallet`（可选）、`update_time`（可选）。
  - `FuturesOrder`（当前挂单与历史委托共用）：`client_order_id`、`avg_price`、`stop_price`、
    `close_position`、`update_time`。
  - 新增 `FuturesTrade`（`GET /fapi/v1/userTrades`）：`id`、`order_id`、`symbol`、`side`、`price`、
    `qty`、`realized_pnl`、`commission`、`commission_asset`、`time`、`position_side`（可选）。
  - trait `FuturesTrading` 新增 `order_history(symbol, limit)`（`GET /fapi/v1/allOrders`）与
    `trade_history(symbol, limit)`（`GET /fapi/v1/userTrades`），均走现有 `signed_request`；
    `clamp_limit(None)=100`，范围 1..=1000，超限截断。
- `set-web/src/lib.rs`：新增只读路由 `GET /api/account/futures/history?exchange=&kind=orders|trades
  &symbol=&limit=`。凭据未配置 409；exchange 仅 binance（gate/huobi 中文不支持）；`kind` 缺省
  `orders`，非法值 400；`symbol` 必填非空；`limit` 解析 u32 并截断到 1..=1000；错误映射沿用
  Auth 401 / 限流 429 / 其余 502。响应 `{exchange, kind, symbol, orders:[...]}` 或
  `{..., trades:[...]}`。现有 `GET /api/account/futures` 因结构扩展自动带出新增字段，handler 未改。
- `terminal.html` 合约面板：
  - 账户权益网格新增持仓初始保证金、挂单初始保证金、最大可转出（字段缺失显示 `—`）。
  - 持仓表新增名义价值（`notional`，缺失时按 `|position_amt*mark_price|` 兜底）、ROE
    （`un_realized_profit/isolated_margin*100`，逐仓保证金 ≤0 或缺失显示 `—`，正负着色）、
    逐仓保证金列；表头与空表 colspan 同步更新。
  - 当前挂单表新增下单时间（本地时区格式化）、reduceOnly 标签；均价与客户端单号放入行 title
    悬浮提示，避免表格过宽。
  - 新增「历史委托 / 成交记录」区块：交易对（默认 BTCUSDT）、limit（默认 100）、历史委托 /
    成交记录切换按钮与查询按钮；委托表列时间/交易对/方向/类型/价格/均价/数量/已成交/状态/
    reduceOnly；成交表列时间/交易对/方向/成交价/数量/已实现盈亏/手续费（含币种）；加载中、
    空数据、409/400 错误均有中文提示；时间复用新增的 `fmtTime(ms)` 本地格式化。现货模式、
    撤单与限价下单表单不受影响。
- 测试（离线，base `https://example.invalid`）：新增 7 个 exchange 单测——账户新字段与缺失默认、
  持仓新字段与缺失默认、订单新字段与缺失默认、成交记录反序列化（`commissionAsset`/
  `realizedPnl`、字符串数字）、`clamp_limit` 截断（None/0/50/5000）。全工作区 **143 通过、
  0 失败**（set-exchange 47、set-web 12，其余 84）；`cargo fmt --all -- --check` 干净；
  `cargo build --offline -p set-cli` 通过；`terminal.html` 内联脚本 `node --check` 通过。
- 本轮未做（留待后续）：杠杆倍数、逐仓/全仓保证金模式、单向/双向持仓模式切换；市价单、
  止盈止损条件单；用成交历史回填当日已实现盈亏（风控 `realized_pnl_today` 暂仍填 0）；
  Gate / HTX / OKX 合约适配；真实联网联调与字段口径核对（Binance 部分字段在跨仓/逐仓、
  零仓位或某些订单类型下可能缺失，前端已按默认 `—` 兜底，真实账户数值仍需联网确认）。

### 币安合约杠杆 / 保证金 / 持仓模式切换（2026-12-14，分支 feat/rust-full-rewrite）

- 账户级写操作，统一闸门：凭据存在（未配置 409）→ `allow_trading=true`（未开启 409）→
  前端二次确认 `confirm=true`（缺失/非 true 400）→ 参数纯校验（400）。设置变更不接入
  RiskManager 名义价值限额，但仍受交易开关与二次确认约束；默认关闭，不做任何自动切换。
- `set-exchange/src/futures.rs`（`BinanceFutures`，均走现有 `signed_request`）：
  - `position_mode()`：`GET /fapi/v1/positionSide/dual`，解析 `dualSidePosition`
    （Bool 或 `"true"` 字符串），`true` = 双向对冲，`false` = 单向。
  - `change_leverage(symbol, leverage)`：`POST /fapi/v1/leverage`；`validate_leverage`
    纯校验 1..=125（交易所还会按交易对/名义价值进一步限制，错误原样上抛）；回执结构
    `FuturesLeverageResult { symbol, leverage, max_notional_value }`。
  - `change_margin_type(symbol, margin_type)`：`POST /fapi/v1/marginType`；
    `validate_margin_type` 归一化 `ISOLATED` / `CROSSED`。
  - `change_position_mode(dual_side)`：`POST /fapi/v1/positionSide/dual`，
    `dualSidePosition` = `"true"` / `"false"`。
  - 有持仓或挂单时 Binance 返回错误码（如 -4046 / -4048），exchange 层不吞错。
- `set-web/src/lib.rs`：
  - `GET /api/account/futures/settings?exchange=binance`：只读，返回
    `{exchange, position_mode: Option<bool>}`；Gate 调用返回“Gate 合约设置暂未支持”。
  - `POST /api/account/futures/leverage`（symbol / leverage / confirm）、
    `POST /api/account/futures/margin`（symbol / margin_type / confirm）、
    `POST /api/account/futures/position-mode`（dual_side / confirm，无 symbol）。
  - 错误映射 Auth 401 / 限流 429 / 其余 502；`map_futures_err` 对 Api 错误码 -4046、
    -4048 翻译为“当前有持仓或挂单，无法切换保证金/持仓模式，请先平仓或撤单”，其余保留
    原始错误文本与 code。
- `terminal.html` 合约面板新增「账户设置」卡片（仅 Binance 且 `trading_enabled` 时按钮可
  操作，否则只读展示当前模式）：全局持仓模式展示（单向/双向）+ 切换按钮（confirm 明确
  提示“需先无持仓无挂单”）；按交易对的杠杆倍数输入（1–125）、保证金模式下拉（逐仓
  ISOLATED / 全仓 CROSSED）与“应用杠杆 / 切换保证金”按钮，各自 confirm；成功后刷新
  持仓与设置；失败展示后端中文原因。

### Gate USDT 永续只读 / 撤单 / 历史适配（订单号字符串化）（2026-12-14，分支 feat/rust-full-rewrite）

- 订单号统一为字符串：`FuturesOrder.order_id`、`FuturesTrade.id/order_id`、
  `FuturesOrderReceipt.order_id` 由 u64 改为 `String`（反序列化复用 `de::id_loose`，
  数字 → `to_string`，不做 `as_u64`）；trait `cancel_futures_order(symbol, order_id:&str)`、
  Web 撤单请求 `order_id:String`、前端撤单传字符串引号包裹，全链路编译点与测试同步。
- 新增 `set-exchange/src/gate_futures.rs`（`GateFutures`，基址复用现货
  `https://api.gateio.ws/api/v4`，路径前缀 `/futures/usdt`；HMAC-SHA512 签名口径与现货
  `gate.rs` 一致：`METHOD\nrequest_path?query\nsha512_hex(body)\ntimestamp`，头部
  `KEY/Timestamp/SIGN`；复用 `map_gate_error`）。实现 `FuturesTrading`：
  - `futures_account`：`GET /futures/usdt/accounts`，汇总 total / available /
    unrealised_pnl / position_margin / order_margin（缺失默认 0）。
  - `positions`：`GET /futures/usdt/positions`；`size` 带符号（正多负空），`position_side`
    由 size 符号推导；映射 entry/mark/unrealised_pnl/leverage/margin_mode/
    liquidation_price/margin；`notional = |size| * mark_price`。
  - `open_orders`：`GET /futures/usdt/orders?status=open`；side 由 size 正负推导；
    `orig_qty = |size|`，`executed = |size| - |left|`；`create_time` 秒 → 毫秒。
  - `order_history`：`GET /futures/usdt/orders?status=finished&contract=&limit=`（Gate
    历史必须带 contract）。
  - `trade_history`：`GET /futures/usdt/my_trades?contract=&limit=`，映射 id/order_id/
    contract/price/size/realised_pnl/fee/fee_currency/create_time。
  - `cancel_futures_order`：`DELETE /futures/usdt/orders/{order_id}?contract={symbol}`；
    `allow_trading=false` 拒绝（与 Binance 一致）。**Gate 合约下单本轮不实现。**
- `set-web/src/lib.rs`：合约客户端改为 `enum FutClient { Binance, Gate }` 工厂分发，
  凭据复用；`account_futures` / `history` / `cancel` 按 exchange 分发；非 binance/gate
  返回中文“合约暂不支持”。阶段 A 的杠杆/保证金/持仓模式路由仍仅 Binance，Gate 返回
  “Gate 合约设置暂未支持（下一轮接入）”。
- `terminal.html`：交易所选择器选 Gate 时，账户/持仓/挂单/历史/撤单可用；限价下单表单与
  设置卡片隐藏并提示“Gate 合约下单与账户设置下一轮接入；当前仅支持账户/持仓/挂单/历史
  查询与撤单”；时间/数字格式化复用现有函数。
- 测试（离线，base `https://example.invalid`）：新增 8 个单测——Binance 杠杆边界
  （0/1/125/126）、保证金模式大小写归一与非法枚举、订单/成交订单号字符串化；Gate 账户
  字符串数字反序列化、订单符号方向与数量/已成交映射、成交 fee/realised_pnl 映射、签名
  稳定（128 位 hex 相同）、`allow_trading=false` 撤单被拒。全工作区 **151 通过、
  0 失败**（broker 36、core 11、data 5、decision 20、engine 12、exchange 55、web 12）；
  `cargo fmt --all -- --check` 干净；`cargo build --offline -p set-cli` 通过；
  `terminal.html` 内联脚本 `node --check` 通过。
- 本轮未做（留待后续）：Gate 合约下单（限价/市价/条件单）；OKX / HTX 合约适配；真实联网
  联调与分页 / 时间区间查询；用成交历史回填当日已实现盈亏。Gate 字段口径不确定点：历史
  订单 `left`（剩余数量）与成交数量字段、`fill_price` 平均成交价在不同订单类型下是否存在；
  账户条目在统一账户与多合约条目两种返回结构下的汇总口径；`margin` 字段在跨仓模式下的
  语义——离线无法核对，需真实账户联网确认。

### Gate 合约限价下单（合约乘数换算 + 风控 + 二次确认）（2026-12-14，分支 feat/rust-full-rewrite）

- 统一下单抽象：`FuturesTrading` trait 新增 `place_limit_order(symbol, side, qty, price,
  reduce_only, position_side: Option<&str>) -> FuturesOrderReceipt`。Binance 实现委托现有
  `place_futures_order`（`position_side` 缺省 BOTH；双向 + reduce-only 冲突仍按既有校验
  拒绝）；Web 层只走统一入口，不再持有 Binance 私有下单方法的第二套调用路径。
- Gate 合约规格与张数换算（`set-exchange/src/gate_futures.rs`）：
  - `GateContractSpec { name, quanto_multiplier, order_size_min, order_size_max,
    leverage_max: Option<f64> }`，字段宽松解析、缺失默认 0 / None。
  - `contract_spec(contract)`：`GET /futures/usdt/contracts/{contract}`；取不到规格（网络 /
    解析失败）即阻止下单，不猜测乘数。
  - 纯函数 `gate_size_from_qty(qty, multiplier, min, max) -> Result<i64, String>`：
    `size = qty / quanto_multiplier`，换算结果必须为整数（容差 1e-6 内），非整数倍返回中文
    错误“数量不是合约最小步长的整数倍（每张=quanto_multiplier 个币）”；随后校验最小 / 最大
    张数；不静默四舍五入改变用户数量。
  - `POST /futures/usdt/orders`，JSON body：`contract`、`size`（整数张数，BUY/做多为正、
    SELL/做空为负）、`price`（字符串）、`tif:"gtc"`、`reduce_only`（布尔）。Gate 单向持仓，
    不发送 positionSide；回执映射 `id`（字符串）、`contract`、`size`、`price`、`status`。
- Web `account_futures_order` 去掉“仅 Binance”硬编码：凭据 → `require_trading` →
  `require_confirm` → 参数校验 → 真实持仓名义（Gate `positions` 复用同一工厂）→
  `risk.approve` → `place_limit_order`。风控口径不变（order_notional = qty × price；
  持仓名义来自真实持仓；持仓读取失败且开启持仓限额则保守阻止）。Gate 交易对经
  `gate_pair` 归一化（BTCUSDT → BTC_USDT）；响应新增 `exchange`，Gate 额外返回
  `contract_multiplier`（每张标的币数量）与 `contract_size`（实际提交张数）；不写本地
  模拟 journal。
- 前端 `terminal.html`：Gate 时隐藏“持仓方向 BOTH/LONG/SHORT”下拉，展示张数换算提示
  （每张 = quanto_multiplier 个标的币，提交前校验最小 / 最大张数）；Binance 保持现有
  positionSide 与 reduceOnly 冲突提示。提交后回执展示订单号 / 状态 / 张数（或数量）；
  失败展示后端中文错误（数量步长、规格读取失败、风控拦截）。Gate 下单同样要求
  trading_enabled 与确认勾选，复用现有禁用与防重复提交逻辑。
- 测试（离线 example.invalid）：新增 4 个 exchange 单测——`gate_size_from_qty` 整除 / 非
  整除 / 低于 min / 高于 max / 乘数 0 或负 / 数量 0；下单 body（BUY 正 size、SELL 负
  size、reduce_only、price 字符串、tif gtc）；`allow_trading=false` 下单被拒。全工作区
  **155 通过、0 失败**（broker 36、core 11、data 5、decision 20、engine 12、
  exchange 59、web 12）；`cargo fmt --all -- --check` 干净；`cargo build --offline -p set-cli`
  通过；`terminal.html` 内联脚本 `node --check` 通过。
- 本轮未做（留待后续）：Gate 双向持仓（positionSide）下单；Gate 市价单、止盈止损条件单；
  OKX / HTX 合约适配；真实联网联调、分页与时间区间查询；成交历史回填当日已实现盈亏。
- Gate 字段 / 口径不确定点（离线无法核对，需真实账户联网确认）：合约规格接口实际返回的
  `quanto_multiplier`、`order_size_min/max` 字段名与单位（张数 vs 标的币）；`size` 精度
  （整数张数与标的币数量的换算容差）；reduce-only 平仓时 Gate 是否另有 `close` /
  `reduce_only` 字段组合要求；历史订单 `left` 与成交数量、`fill_price` 在不同订单类型下的
  存在性。

### 合约当日已实现盈亏接入日亏风控（Binance income / Gate account_book）（2026-12-14，分支 feat/rust-full-rewrite）

- 背景：`RiskManager::approve` 在 `account.realized_pnl_today <= -max_daily_loss` 时返回
  `DailyLossExceeded`；此前合约下单 handler 把 `realized_pnl_today` 写死为 0，合约日亏限额
  不生效。本轮把交易所合约口径的当日已实现盈亏接入下单前风控。
- Exchange 层（`set-exchange/src/futures.rs`、`gate_futures.rs`）：
  - `FuturesTrading` trait 新增只读方法 `realized_pnl_today(now_ms: u64) -> Result<f64,
    ExchangeError>`；交易开关关闭也可调用（不经过 `allow_trading` 闸门）。
  - 纯函数 `utc_day_start_ms(now_ms)`：`now_ms - now_ms % 86_400_000`，与本地 journal 的
    UTC 日界（`now_secs.rem_euclid(86_400)`）口径一致，仅单位换成毫秒。
  - 纯函数 `sum_realized_pnl(entries: &[(u64, f64)], start_ms, end_ms)`：只累加时间落在
    `[start_ms, end_ms)` 区间内的盈亏；区间外、时间缺失为 0 的条目不计入。
  - Binance：`GET /fapi/v1/income?incomeType=REALIZED_PNL&startTime=<ms>&endTime=<ms>`；
    条目 `time`(ms) 与 `income`（字符串数字）；解析后按当日窗口累加。查询参数已过滤
    REALIZED_PNL，代码内再防御性跳过 `COMMISSION` / `FUNDING_FEE` 等其它类型，手续费与
    资金费不计入已实现盈亏。
  - Gate：`GET /futures/usdt/account_book?type=realised_pnl&from=<sec>&to=<sec>`；Gate 时间
    为秒，统一换算成毫秒后走同一 `sum_realized_pnl`；`change` / `time` 缺失或非法时返回
    明确 `ExchangeError::Invalid`，不静默记 0 伪装成功。
- Web 风控接入（`set-web/src/lib.rs` `account_futures_order`）：
  - 先从 `st.risk` 读取 `is_enabled()`、`max_position_notional`、`max_daily_loss` 并释放锁，
    再发网络请求，避免持锁等待 IO；随后再次加锁调用 `approve`。
  - 只读客户端调用 `realized_pnl_today(now_ms)`（`now_secs()*1000`）：成功填入真实值；
    风控开启且 `max_daily_loss > 0` 时读取失败 → 502 中文错误“无法读取当日已实现盈亏以校验
    日亏限额，已阻止下单”，带 `realized_pnl_degraded: true`；日亏限额关闭则降级为 0 并打
    降级标记。风控错误映射保持现状（`DailyLossExceeded` → 403“当日已实现亏损达到上限，禁止
    新开仓”）；风控拦截响应与下单成功响应的 `risk` 块均带 `realized_pnl_today` 与
    `realized_pnl_degraded`。
  - `GET /api/account/futures` 聚合响应 best-effort 附带 `realized_pnl_today`（失败为 `null`
    且 `realized_pnl_degraded: true`）；本轮选择在概览接口也读取一次，便于前端展示当日盈亏，
    代价是每次刷新合约面板多一次签名只读请求。
- 前端 `terminal.html`：账户网格新增“今日已实现盈亏（合约）”一行，正绿负红、失败显示 `—`；
  降级时有 tooltip 说明口径降级。
- 测试（离线 example.invalid）：新增 7 个 exchange 单测——`utc_day_start_ms` 跨日边界；
  `sum_realized_pnl` 区间过滤 / 空数组 / 负盈亏；Binance income 字符串 income + time 反序列化
  并求和；Gate account_book `change` 字符串 + 秒级 time 反序列化并求和；Gate 缺 `change`
  返回错误；两个客户端 `allow_trading=false` 时盈亏查询仍走到网络层（不被交易开关拦截）。全
  工作区 **162 通过、0 失败**（broker 36、core 11、data 5、decision 20、engine 12、
  exchange 66、web 12）；`cargo fmt --all -- --check` 干净；`cargo build --offline -p set-cli`
  通过；`terminal.html` 内联脚本 `node --check` 通过。
- 口径限制（本轮未做）：合约下单的日亏限额只计交易所合约已实现盈亏，**不与现货本地 journal
  盈亏合并**；资金费、手续费未从已实现盈亏中拆分展示；未做跨交易所盈亏合并；income /
  account_book 未分页（当日窗口通常条目有限，历史区间分页留待后续）。
- 接口字段 / 口径不确定点（离线无法核对，需真实账户联网确认）：Binance `income` 条目在
  `REALIZED_PNL` 之外是否还会返回需过滤的类型；Gate `account_book` 的 `type` 取值集合、
  `change` 符号口径（正 = 盈利 / 负 = 亏损）、`time` 单位是否始终为秒；两接口当日窗口边界
  （含/不含结束时刻）与分页字段；逐仓 / 全仓账户下盈亏是否跨条目汇总。

### 合约下单幂等与精度/最小名义校验（2026-12-14，分支 feat/rust-full-rewrite）

- 背景：此前合约下单没有客户端订单号，双击或网络重试可能重复下单；下单前也未按交易所
  规则校验价格 tick、数量 step、数量上下限与最小名义价值，非法单只能提交后被交易所拒绝。
  本轮在调用交易所前补齐幂等去重与精度/名义拦截。
- 客户端订单号（幂等键）：
  - `FuturesTrading::place_limit_order` 签名追加 `client_order_id: Option<&str>`；
    Binance 映射 `newClientOrderId`，Gate 映射 `text`。
  - 纯函数 `validate_client_order_id(id, max_len)`：非空、长度 ≤ 上限、字符仅限 ASCII
    字母数字与 `-` `_`，否则返回中文错误。Binance 上限 36；Gate 上限 32 且必须以 `t-`
    开头（`validate_gate_client_order_id` 在通用校验之上补前缀要求）。
- Web 幂等表（`set-web/src/lib.rs`）：
  - 独立于现货 `ORDER_IDEM`，新增 `FUTURES_IDEM: HashMap<client_order_id, (写入秒级
    时间戳, 首次成功回执 JSON)>`；窗口 120 秒，仅缓存**成功**请求，失败不缓存以允许重试。
  - 请求未传单号时后端生成：Binance `set-<unix_secs>-<rand>`，Gate `t-set-<secs>-<rand>`；
    响应顶层回传 `client_order_id`，重复命中时标记 `duplicate: true` 并直接返回首笔回执，
    不再调用交易所。
  - 表仅驻留内存，重启清空，不落盘、不写密钥或订单敏感信息。
  - 前端 `terminal.html`：同一表单重试复用 `futPendingCid`，成功（含幂等命中）后清空；
    防重复点击标志 `futOrderBusy` 保持现状。
- Binance 精度 / 最小名义校验（`set-exchange/src/futures.rs`）：
  - `exchange_filters(symbol)` 走公共 `GET /fapi/v1/exchangeInfo`（无需签名），解析
    PRICE_FILTER `tickSize`、LOT_SIZE `stepSize/minQty/maxQty`、MIN_NOTIONAL `notional`
    （缺失时回退 `minNotional`）；结果带 10 分钟内存缓存，过期可重试拉取。
  - 纯函数 `validate_order_precision(price, qty, tick, step, min_qty, max_qty,
    min_notional)`：价格为 tickSize 整数倍（容差 1e-9），数量为 stepSize 整数倍，数量落在
    [minQty, maxQty]，`qty*price ≥ min_notional`；规则字段为 0 时跳过对应校验；不满足返回
    带规则数值的中文错误，不静默取整。
  - handler 在风控前调用；`exchangeInfo` 拉取失败保守阻止下单（502 中文“无法获取交易对
    精度规则，已阻止下单”），口径与持仓 / 盈亏读取失败的保守策略一致。
- Gate 口径限制：张数（整数、上下限）与乘数换算沿用既有 `contract_spec` /
  `gate_size_from_qty`；规格含可靠 `min_notional` 字段时在交易所层补名义价值校验；价格
  tick 与最小名义字段在离线环境无法核对，未编造规则。
- 测试（离线 example.invalid）：新增 12 个单测——
  exchange 9：Binance/Gate 单号字符与长度（36 / 32 + `t-` 前缀、非法字符、超长、缺前缀）；
  精度校验对齐通过、价格不对齐、数量不对齐、低于 minQty、低于 minNotional、超 maxQty；
  `exchangeInfo` 嵌套 filters 与字符串数字解析。web 3：生成单号符合两家规则；幂等窗口内
  命中、超 120 秒过期清理；失败请求不入表。
  全工作区 **174 通过、0 失败**（broker 36、core 11、data 5、decision 20、engine 12、
  exchange 75、web 15；基线 162，本轮 +12）；`cargo fmt --all -- --check` 干净；
  `cargo build --offline -p set-cli` 通过；`terminal.html` 内联脚本 `node --check` 通过。
- 本轮未做：真实联网核对交易所单号字符集与长度；幂等不跨重启持久化（重启后表清空）；
  价格滑点保护（限价单未做偏离最新价的拦截）；本地 client id 与交易所侧订单号的对账；
  Gate 价格 tick 与最小名义字段联网核对。
- 接口字段 / 口径不确定点（离线无法核对，需真实账户联网确认）：Binance
  `newClientOrderId` 官方允许字符集是否超出字母数字 / `-` `_`；exchangeInfo MIN_NOTIONAL
  字段实际名（`notional` vs `minNotional`）；Gate `text` 前缀与长度规则、合约规格中价格
  精度（如 `order_price_round`）与 `min_notional` 的实际字段名 / 计价单位。

### OKX 永续只读 / 撤单 / 历史 / 成交 + Passphrase 凭据（2026-12-14，分支 feat/rust-full-rewrite）

- 背景：在 Binance / Gate 合约只读 + 撤单 + 历史的地基上接入 OKX v5 USDT 永续（SWAP）。
  本轮与 Gate 第一阶段一致：**仅读取与撤单**；OKX 下单、杠杆、保证金模式、持仓模式切换
  留到下一轮，前端对 OKX 隐藏下单表单与账户设置卡片。
- 凭据体系新增 API Passphrase（`set-web/src/credentials.rs`、`lib.rs`、`terminal.html`）：
  - `StoredCred` 增加 `#[serde(default)] pub passphrase: String`：旧凭据文件缺字段反序列化
    为空串，向后兼容；密钥仍只 AES-256-GCM 加密落盘，不进日志 / 响应 / git。
  - `CredMask` 增加 `has_passphrase: bool`（只回传有无，不回传明文）；`upsert` 追加
    `passphrase` 入参：空串保留原值，非空覆盖；Web `CredSaveReq` 增加可选 `passphrase`。
  - 前端凭据下拉补 OKX；新增“OKX Passphrase（仅 OKX 需要）”密码框，切换到 okx 时显示，
    留空保存保留原值；凭据列表对已配置 Passphrase 的条目打 `Passphrase` 标签。
- OKX 合约客户端（`set-exchange/src/okx_futures.rs`，复用 `okx::DEFAULT_BASE`）：
  - 签名（v5）：预哈希串 = `timestamp + method + requestPath(含 query) + body`；GET 的
    body 为空串；HMAC-SHA256(secret, 串) → base64。请求头 `OK-ACCESS-KEY` /
    `OK-ACCESS-SIGN` / `OK-ACCESS-TIMESTAMP`（本地由 Unix 毫秒格式化为 ISO 8601 UTC，
    `yyyy-MM-ddTHH:mm:ss.SSSZ`，无 chrono 依赖）/ `OK-ACCESS-PASSPHRASE` /
    `Content-Type: application/json`。
  - 响应信封 `{code:"0", msg, data:[...]}`；`code != "0"` 时：鉴权码 `50111` / `50113`
    → `ExchangeError::Auth`；HTTP 429 → `RateLimited`；其余 → `Api{code, msg}`。
  - 已实现 `FuturesTrading`：
    - 账户 `GET /api/v5/account/balance?ccy=USDT`（data 为空时不带 ccy 重试一次）；
      `totalEq`→钱包余额，`availEq`→可用余额，`upl`→未实现盈亏，`totalMgn/posMgn/ordMgn`
      →初始/持仓/挂单保证金；`total_maint_margin` 暂无直接对应字段记 0。
    - 持仓 `GET /api/v5/account/positions?instType=SWAP`；`pos` 为带符号张数，`posSide`
      为 `net` 时按数量符号推导 LONG / SHORT / BOTH；`mgnMode` 原样保留 isolated / cross。
    - 当前挂单 `GET /api/v5/trade/orders-pending?instType=SWAP`；历史委托
      `GET /api/v5/trade/orders-history?instType=SWAP&instId=…&limit=…`；
      历史成交 `GET /api/v5/trade/fills?instType=SWAP&instId=…&limit=…`。
    - 撤单 `POST /api/v5/trade/cancel-order`，body `{instId, ordId}`；`allow_trading=false`
      时拒绝（与其它交易所一致）。
  - 符号归一纯函数：`okx_inst_id("BTCUSDT")="BTC-USDT"`（已含 `-` 原样返回、大写归一）；
    `okx_swap_inst_id` 在基础交易对上补 `-SWAP` 后缀，已带后缀不重复追加。
  - 所有数值宽松解析（字符串数字 / 数字），时间为毫秒字符串；`reduceOnly` 兼容布尔与
    字符串。`place_limit_order` 与 `realized_pnl_today` 返回 `Unsupported`，避免误接真实
    下单；`OkxFutures::new` 在 Passphrase 缺失时直接返回 `Auth`。
- Web 工厂分发（`set-web/src/lib.rs`）：`FutClient` 增加 `Okx` 变体；账户 / 持仓 / 挂单 /
  历史 / 成交 / 撤单 / 下单委托 / 当日盈亏全部按交易所分发。OKX 分支在 Passphrase 为空时
  返回 409 中文“OKX 需要配置 API Passphrase”；杠杆 / 保证金 / 持仓模式路由仍仅 Binance，
  对其它交易所返回中文暂未支持；`exchange_filters` 对 OKX 返回“本轮暂未开放”。
- 前端：OKX 选入合约视图后隐藏整部下订单单表单（`futOrderBox`）与其标题；账户设置卡片
  （杠杆 / 保证金 / 持仓模式）沿用既有非 Binance 隐藏逻辑；历史委托 / 成交 / 持仓 / 挂单 /
  撤单保持可用。
- 测试（离线 `https://example.invalid`，不联网）：新增 11 个单测——符号归一三种形态
  （扁平、已带连字符、已带 `-SWAP` 不重复追加）；签名固定时间戳 / 请求串两次一致且为
  base64（44 字符、结尾 `=`）；账户字符串数字与缺字段默认；持仓多空与逐仓 / 全仓映射、
  net 按符号推导；挂单 `reduceOnly` 布尔与字符串兼容、缺字段默认；成交手续费 / 费用币种 /
  毫秒时间映射；错误信封 50111 → Auth、未知码 → Api、HTTP 429 → RateLimited；空
  Passphrase 构造被拒；交易开关关闭拦截撤单；下单与当日盈亏返回 Unsupported；零纪元与
  已知时间戳 ISO8601 格式。凭据单测补 Passphrase 空串保留 / 非空覆盖 / 掩码 `has_passphrase`。
  全工作区 **185 通过、0 失败**（broker 36、core 11、data 5、decision 20、engine 12、
  exchange 86、web 15；基线 174，本轮 +11）；`cargo fmt --all -- --check` 干净；
  `cargo build --offline -p set-cli` 通过；`terminal.html` 内联脚本 `node --check` 通过。
- 本轮未做：OKX 限价 / 市价 / 条件下单；杠杆、逐仓 / 全仓保证金、单向 / 双向持仓模式
  切换；合约面值 `ctVal` 张数 ↔ 标的币数量换算与名义价值计算；历史 / 成交分页拉取；
  OKX 当日已实现盈亏聚合；真实账户联网核对字段名与口径。
- 接口字段 / 口径不确定点（离线无法核对，需真实账户联网确认）：
  - instId 的 `-SWAP` 后缀：历史委托 / 成交接口是否接受不带后缀的 `BTC-USDT`；当前实现
    内部统一补 `-SWAP`，若官方要求按 `instId` 精确匹配需联网复核。
  - OKX 账户初始 / 维持保证金字段与归一化结构体的一一对应（OKX 账户口径与 Binance 不同，
    `total_maint_margin` 暂记 0）；`posMgn / ordMgn / totalMgn` 实际字段名待核对。
  - 签名时间戳精确格式（毫秒位数、小数分隔、`Z` 后缀）与 OKX 服务端容忍窗口；限流业务
    错误码（当前仅按 HTTP 429 判定）；鉴权错误码完整集合（当前覆盖 50111 / 50113）。

### OKX 合约限价下单与规格 / 张数换算（2026-12-14，分支 feat/rust-full-rewrite）

- 背景：上一轮 OKX 仅只读 / 撤单 / 历史 / 成交，`place_limit_order` 与 `realized_pnl_today`
  返回 `Unsupported`；本轮补齐 **SWAP 限价单**，口径与 Binance / Gate 同一套保守策略：
  凭据 → 交易开关 `allow_trading` → 二次确认 `confirm` → 风控（持仓名义 / 当日盈亏 /
  `risk.approve`）→ 交易所下单；成功回执才写入幂等表，失败请求不入表。
- 合约规格（`set-exchange/src/okx_futures.rs`，`GET /api/v5/public/instruments?instType=SWAP&instId=<INST>`）：
  - 解析 `ctVal`（每张面值，标的币数量）、`ctValCcy`、`minSz`（最小张数）、`lotSz`（张数步长）、
    `tickSz`（价格步长）、`maxSz`（最大张数，缺失记 0 表示无上限）；最小名义字段
    `minNotional` / `minNominal` 仅在接口返回时解析，缺失记 `None`，不编造默认名义。
  - 规格拉取失败（网络 / 信封 / data 为空）在下单前保守阻止，不猜测乘数、步长或上下限；
    本轮未做内存缓存（与 Gate 一致，每次下单前取规格；后续可参照 Binance `FILTER_CACHE`
    加 10 分钟 TTL）。
- 张数换算纯函数 `okx_size_from_qty(qty, ct_val, lot_sz, min_sz, max_sz)`：
  - **口径固定为「用户输入 qty = 标的币数量」，OKX 下单 `sz` = 张数，`sz = qty / ctVal`**；
    前端文案已注明“标的币数量；OKX 自动换算张数”。若后续确认 OKX 表单应直接输入张数，
    需调整该换算与标签，不能混用口径。
  - 张数必须为 `lotSz` 整数倍（容差 1e-9），且落在 `[minSz, maxSz]`；不满足返回中文错误，
    不静默四舍五入。价格按 `tickSz` 校验、张数按 `lotSz` 校验，复用
    `futures::validate_order_precision`（此处 `qty` 参数语义为张数）。
- 下单请求 `POST /api/v5/trade/order`，body 字段：`instId`（`okx_swap_inst_id` 归一）、
  `tdMode`、`side`（buy / sell）、`ordType:"limit"`、`px`（字符串）、`sz`（字符串）、
  `reduceOnly`（布尔）、`clOrdId`；`posSide` 仅双向持仓方向时携带。
  - **tdMode 保守策略（不猜测、不自动切换）**：优先从既有持仓 `positions()` 的 `mgnMode`
    沿用为 `isolated` / `cross`；当前合约无持仓条目、无法判断账户保证金模式时，返回中文
    错误，要求用户先在交易所账户确认逐仓 / 全仓设置；本轮不默认填 `cross` 或 `isolated`，
    也不调用模式切换接口。
  - **posSide 映射**：`LONG` → `long`、`SHORT` → `short`；`BOTH`（净模式）不传 `posSide`。
    `reduceOnly` 与双向方向冲突由 Web `validate_futures_order_req` 既有规则拒绝（仅 BOTH
    允许 reduce-only）。
  - 客户端单号 `clOrdId` 规则与 Binance / Gate 分开：`validate_okx_client_order_id`
    要求仅字母数字、长度 ≤ 32、不能以 `-` 开头；Web 生成的 OKX 单号去掉连字符。
  - 响应解析 `data[0].ordId` / `clOrdId` / `sCode` / `sMsg`；`sCode != "0"` 视为失败，
    `50111` / `50113` → Auth，其余 → `Api{code, msg}`；成功条目映射 `FuturesOrderReceipt`
    （order_id、symbol、side、position_side、price、qty=张数×ctVal、status；缺 `state` 记
    `new`）。
- 当日已实现盈亏：本轮一并实现 `GET /api/v5/account/account-bills?instType=SWAP&limit=100`，
  按 UTC 日界过滤 `time`，汇总条目 `pnl`；风控开启且配置日亏限额时读取失败仍保守阻止下单，
  限额关闭则降级为 0 并打标记（沿用既有 Web 行为）。
- Web 接线（`set-web/src/lib.rs`）：
  - `FutClient::Okx` 的 `exchange_filters` 改为拉取合约规格生成 `OrderFilters`；下单前的
    精度 / 张数 / 上下限校验在交易所客户端层完成（与 Gate 同模式，不走 Binance 通用
    exchangeInfo 块）。
  - 下单成功回填 `contract_multiplier = ctVal`；OKX 张数可能为小数，不回填整数
    `contract_size`。幂等表 `FUTURES_IDEM`、四道闸门、风控与回执展示沿用既有逻辑。
- 前端（`terminal.html`）：解除上一轮对 OKX 下单表单与标题的隐藏；数量标签注明标的币数量
  自动换算张数；新增 OKX 换算提示行；持仓方向下拉保留可选，实际模式由后端按账户持仓校验；
  成功回执展示每张面值 `ctVal`。
- 测试（离线 `https://example.invalid`，不联网）：exchange 新增 8 个单测——规格字段宽松解析
  （含裸对象 `min_notional=None`）；qty→张数整除 / 非 lotSz 整数倍 / 低于最小 / 超上限 /
  ctVal 非法；价格 tick 与张数 lot 精度校验；`clOrdId` 合法 / 空 / 超长 / 前导 `-` / 下划线 /
  连字符；下单 body 字段名、字符串数值、reduceOnly、posSide long/short/省略、tdMode、cid；
  `sCode` 51008 → Api、50111 → Auth；回执字段映射（含缺 state → new、净模式 BOTH）；账单
  pnl 按 UTC 日界汇总；交易开关关闭拦截下单。Web 补 OKX 生成单号规则断言。
  全工作区 **193 通过、0 失败**（broker 36、core 11、data 5、decision 20、engine 12、
  exchange 94、web 15；上一轮 185，本轮 +8）；`cargo fmt --all -- --check` 干净；
  `cargo build --offline -p set-cli` 通过；`terminal.html` 内联脚本 `node --check` 通过。
- 本轮未做：市价单 / 条件单（止盈止损、跟踪等）；杠杆倍数、逐仓 / 全仓保证金模式、单向 /
  双向持仓模式切换；规格接口内存缓存；历史 / 成交 / 账单分页拉取；真实账户联网核对字段名
  与数值口径；统一回执结构体暂未携带 `client_order_id` 回显字段。
- 接口字段 / 口径不确定点（离线无法核对，需真实账户联网确认）：
  - `ctVal` 单位（标的币还是报价币）与 `ctValCcy` 口径；`minSz` / `lotSz` / `tickSz` 实际
    字段名与小数位；是否存在最小名义字段及其计价单位。
  - `account-bills` 条目类型与 `pnl` 字段：平仓已实现盈亏、资金费用、手续费条目如何区分；
    当前直接汇总日界内全部 `pnl`，可能混入非平仓条目。
  - `clOrdId` 官方字符集是否允许 `_`；本轮按任务书限定为字母数字，联网复核。
  - `tdMode` 可选值（`cross` / `isolated` / `cash`）与账户 / 持仓读取字段；双向持仓下
    `posSide` 是否必传；`sz` 张数是否允许小数；规格公共接口是否需要签名。

### 合约历史时间区间与分页（2026-12-14，分支 feat/rust-full-rewrite）

- 范围：Binance USD-M、Gate USDT、OKX SWAP 的历史委托 / 历史成交，统一支持按毫秒时间区间过滤与不透明游标分页；**只读**，历史接口不触发下单，风控 / 凭据 / 二次确认逻辑不作用于本链路。
- 统一模型（`crates/set-exchange/src/futures.rs`）：
  - `HistoryQuery { symbol: Option<String>, start_ms: Option<u64>, end_ms: Option<u64>, limit: usize, cursor: Option<String> }`；`HistoryPage<T> { items: Vec<T>, next_cursor: Option<String>, has_more: bool }`。
  - 旧 trait 方法 `order_history(symbol, limit)` / `trade_history(symbol, limit)` 保留为默认薄封装（内部构造无区间、无游标的 `HistoryQuery` 后调用 page 方法），既有调用与既有测试行为不变；trait 新增 `order_history_page` / `trade_history_page`。
  - 纯函数：
    - `in_time_window(time, start, end)`：**闭区间** `start <= time <= end`；缺省边界不限制。
    - `HistoryQuery::clamp_history_limit(Option<u32>)`：缺省 50，钳制 `1..=100`（区别于 Binance 旧 `clamp_limit` 的 `1..=1000`，旧函数保留未动）。
    - `parse_history_time_ms(raw)`：空串 → `None`；纯数字按 UTC 毫秒；否则解析 `YYYY-MM-DDTHH:MM[:SS]`（datetime-local，**浏览器未带时区，后端按 UTC 解释**）；非法格式报错。
    - `encode_cursor` / `decode_cursor`：不透明 URL-safe Base64（无 padding），内层 JSON；非法 Base64、损坏编码或 JSON 不匹配一律返回中文错误“分页游标无效或已过期，请重新查询”。cursor 只在确实还有下一页时返回。
  - cursor payload（前端不可伪造）：Binance `{"ex":"binance","anchor": orderId/tradeId}`；Gate `{"ex":"gate","offset": n}`；OKX `{"ex":"okx","anchor": ordId/tradeId}`。同一 cursor 仅在同一 kind（orders/trades）、同一 symbol 与同一时间区间下有效；前端切换条件时重置 cursor。
- 各家适配与降级：
  - **Binance**：委托 `GET /fapi/v1/allOrders`，成交 `GET /fapi/v1/userTrades`。参数 `symbol`、`limit`、`startTime`、`endTime`、`fromId`（cursor anchor）；时间为毫秒，服务端时间区间。`has_more = items.len() == limit`；next_cursor 取最后一条 `order_id`（成交取 `id`）。
  - **Gate**：委托 `GET /futures/usdt/orders?status=finished`，成交 `GET /futures/usdt/my_trades`。参数 `contract`、`limit`、`offset` 分页；**未使用可靠服务端时间参数**：拉取一页后按 `create_time`（Gate 秒级，`ms_of` 已 ×1000）走 `in_time_window` 客户端过滤。`has_more` 依据原始数组长度 `== limit`（过滤后为空不代表区间内无更多记录，属已知降级）；cursor 编码 `offset + limit`。响应带 `client_filtered: true`，前端提示“区间为客户端过滤，可能不全”。
  - **OKX**：委托 `GET /api/v5/trade/orders-history`，成交 `GET /api/v5/trade/fills`。参数 `instType=SWAP`、`instId`（`okx_swap_inst_id` 归一）、`limit`、`begin`、`end`（按毫秒）、`after=<anchor>`；`has_more = len == limit`；next_cursor 取最后一条 `order_id` / `id`。
  - 分页结束判定：返回条数 `< limit` 或无下一页锚点时 `has_more = false`，不返回 cursor。
- Web 路由（`crates/set-web/src/lib.rs`）：`GET /api/account/futures/history` 接收 `exchange`、`kind`（orders/trades）、`symbol`、`limit`、`start`、`end`、`cursor`；`start`/`end` 经 `parse_history_time_ms` 解析，错误以 400 返回；响应含 `orders` 或 `trades`、`next_cursor`、`has_more`、`client_filtered`。`FutClient::build(..., false)` 保持只读，不触发下单。
- 前端（`terminal.html`）：历史区块新增开始 / 结束 `datetime-local` 输入、“查询”与“加载更多”按钮；状态 `S.history = { kind, busy, cursor, hasMore, rows: [] }`；非追加查询重置 cursor 与 `rows`，追加请求携带上一次 cursor 并 `rows.concat(rows)`；切换交易所 / 交易对 / 时间区间时重置 cursor；时间显示沿用现有格式化；limit 上限 100、默认 50。
- 测试（离线，不联网）：新增 8 个单测——时间闭区间边界命中 / 越界与缺省边界；limit 钳制（缺省 50、0→1、超上限→100、正常值透传）；时间解析（空串 / 毫秒数字 / datetime-local / 非法格式报错）；cursor 往返一致与非法 / 损坏 cursor 报错；分页 `has_more` / `next_cursor` 判定；Binance 参数构造断言 `startTime` / `endTime` / `fromId`；Gate 查询串断言 `contract` / `limit` / `offset`（及委托 `status=finished`）；OKX 参数断言 `instType=SWAP` / `instId` / `begin` / `end` / `after`。
  - 全工作区 **201 通过、0 失败**（broker 36、core 11、data 5、decision 20、engine 12、exchange 102、web 15；上一轮 193，本轮 +8）；`cargo fmt --all -- --check` 干净；`cargo build --offline -p set-cli` 通过；`terminal.html` 内联脚本 `node --check` 通过。
- 本轮未做：跨交易所历史合并；按成交聚合（汇总手续费 / 已实现盈亏跨页累计）；OKX archive（归档）历史接口切换；跨页时间聚合；真实账户联网核对参数名、排序方向与分页边界。
- 接口字段 / 口径不确定点（离线无法核对，需真实账户联网确认）：
  - Binance `fromId` 的分页方向，以及与 `startTime` / `endTime` 同时使用时的服务端口径；`allOrders` 是否需要额外时间窗口限制。
  - OKX `after` / `before` 与返回降序排列的对应方向；`begin` / `end` 单位（当前按毫秒）；历史接口与 archive 接口各自覆盖的时间范围与切换条件。
  - Gate 合约历史订单 / 成交是否存在当前代码未使用的服务端时间查询参数；`offset` 上限与空页判定。
  - datetime-local 浏览器值不含时区，后端按 UTC 解释，是否与用户本地时间预期一致；Gate 秒级时间在边界秒内的毫秒截断口径。

### 合约下单幂等持久化与单号对账（2026-12-14，分支 feat/rust-full-rewrite）

- 背景：上一轮 `FUTURES_IDEM` 为内存 `HashMap`、120s 窗口、仅缓存成功回执；重启即丢，且“请求已到交易所但响应丢失”时无法按 `clientOrderId` 找回订单。本轮改为**磁盘权威持久层 + 内存热缓存**，并在下单前按客户端单号向交易所反查对账。历史接口只读语义不变；本链路仍是真实下单链路（受交易开关 / 风控 / 二次确认约束）。
- 存储文件：数据目录（`SET_DATA_DIR` > `~/.set` > `set_data`，与 `credentials.json` / `trades.jsonl` 同目录）下的 `futures_idem.json`（JSON 快照，先写 `futures_idem.json.tmp` 再删除目标 + rename 原子替换）。**只存**交易所、symbol、client_order_id、side/qty/price/positionSide/reduceOnly 摘要、状态、回执 JSON、创建 / 更新时间；**不保存 API Key / Secret / Passphrase**。损坏 JSON 备份为 `<file>.corrupt-<ts>` 后重建空表，不阻断启动；写盘失败只 `eprintln!` 降级，不阻断下单主流程。
- 状态机（`set-web/src/idem_store.rs`）：
  - `in_flight`：已发起请求、尚未拿到确定结果（响应丢失 / 超时 / 连接错误）。
  - `success`：已收到成功回执，回执 JSON 存于记录。
  - `failed`：交易所明确拒绝（`Api` 错误码）或本地校验明确失败（`Invalid`）；失败记录不阻塞同单号后续重试。
  - 保留时长（常量写在模块顶部）：`success` / `failed` 各 24h；`in_flight` 保留 7 天等待对账；启动加载后按状态裁剪过期记录。
- 下单流程（`account_futures_order`）：
  1. 生成 / 复用 `client_order_id` 并做字符与长度校验。
  2. 纯函数 `decide` 依据记录状态与年龄决策：`Cached`（成功回执，直接返回首笔回执 + `duplicate:true`，不再下单）；`Reconcile`（`in_flight` 且在安全窗口，先反查）；`Allow`（无记录、失败记录、或已过期的陈旧 `in_flight`）。
  3. `Reconcile`：调用 `FuturesTrading::find_order_by_client_id`；查到 → 回填 `success` 并返回交易所原订单（`duplicate:true`、`recovered:true`）；未查到且仍在窗口 → 保守阻止，中文提示“该单号订单状态未知，请先在交易所核对或稍后重试”；网络 / 鉴权 / 限流错误**不判定订单不存在**，同样保守阻止，等待下次对账。
  4. 允许下单时先持久化 `in_flight` 记录，再发请求；成功迁移 `success` 并存完整响应体；`Api` / `Invalid` 迁移 `failed`；其余（超时 / 连接 / 鉴权 / 限流 / 解析）保持 `in_flight`。
- 各家反查支持：
  - **Binance**：`GET /fapi/v1/order?symbol=&clientOrderId=`；`-2013` / “Order does not exist” → `Ok(None)`；其它错误上抛，不视为不存在。
  - **OKX**：`GET /api/v5/trade/order?clOrdId=`（`instId` 可选，本接口按单号查询）；`data` 空数组 → `Ok(None)`。
  - **Gate**：合约订单查询主要按 `order_id`；当前未实现按 `text`（客户端单号）过滤的列表查询，trait 默认返回 `Unsupported`。因此 Gate 只能“窗口内保守阻止 + 持久化 `in_flight`”，**无法自动对账找回订单**；需人工在交易所核对。
- 前端（`terminal.html`）：`recovered`（对账恢复原订单）与 `duplicate`（重复命中成功回执）分开提示；状态未知 / 被阻止时保留 `futPendingCid`，下次重试复用同一单号走对账；成功 / 重复 / 恢复后清空。
- 测试（离线 `example.invalid`，不联网）：存储往返保存 / 加载、按状态 TTL 裁剪、损坏文件备份重建、原子写无残留 tmp、决策映射（Cached / Reconcile / Allow / 失败可重试）；Binance `symbol` / `clientOrderId` 参数、OKX `clOrdId` 查询串纯函数断言；Web 层记录状态迁移与交易所 + 单号隔离。
  - 全工作区 **207 通过、0 失败**（broker 36、core 11、data 5、decision 20、engine 12、exchange 104、web 19；上一轮 201）；`cargo fmt --all -- --check` 干净；`cargo build --offline -p set-cli` 通过；`terminal.html` 内联脚本 `node --check` 通过。
- 本轮未做：跨重启的后台自动对账任务（当前仅在下次提交同单号时触发反查）；本地记录与交易所成交逐笔核对（仅反查到订单条目，不比对成交明细）；Gate 按 `text` 反查；多进程 / 多标签页并发下单的分布式锁；真实账户联网核对反查字段名、不存在错误码与排序口径。
- 接口字段 / 口径不确定点（离线无法核对，需真实账户联网确认）：
  - Binance `/fapi/v1/order` 是否必须传 `symbol`；仅给 `clientOrderId` 能否查询；不存在订单的确切错误码 / 文案。
  - OKX `/api/v5/trade/order` 按 `clOrdId` 查询是否要求 `instId`；空 `data` 与错误信封的区分；`clOrdId` 唯一性范围（账户内 / 合约内）。
  - Gate 合约订单列表是否支持 `text` 过滤参数；`text` 前缀规则与历史订单保留期。
  - `in_flight` 7 天保留期是否足够覆盖交易所订单历史可回溯窗口；陈旧 `in_flight` 允许重试时是否需要二次确认提示。

### 回测滑点/冲击/参与率与部分成交（2026-12-14，分支 feat/rust-full-rewrite）

- 背景与缺口：上一轮 `PaperBroker` 的滑点 / 佣金只经 `ExecutionCosts::rate()` 折算成手续费和 R，**不改变成交价**；挂单要么全成要么不成；`OrderStatus::PartiallyFilled` 已定义但未使用；无成交量参与率 / 冲击模型；无资金费 / 保证金 / 强平。本轮补齐成交价滑点模型、成交量参与率约束与部分成交，并把残留挂单 / 持仓显式纳入回测结果。
- 改动文件：
  - `crates/set-broker/src/paper.rs`：新增 `SlippageModel`（`Fixed { bps }` / `VolumeImpact { base_bps, impact_coef, max_bps }`）；`PaperBroker` 新增 `slippage`、`participation_rate`、`max_fill_qty`；入场挂单参与率约束与部分成交；订单状态 `Pending → PartiallyFilled → Filled`（`Canceled` 经 `cancel_pending`）；残留挂单笔数 / 剩余数量 / 持仓数量访问器。
  - `crates/set-broker/src/lib.rs`：再导出 `SlippageModel`。
  - `crates/set-engine/src/lib.rs`：`EngineConfig` 携带滑点模型 / 参与率 / 单笔上限；`BacktestResult` 新增 `unfilled_orders`、`open_qty_at_end`。
  - `crates/set-engine/src/live.rs`：引擎构造券商时透传上述参数；新增 `broker()` 访问器供结果统计与测试断言。
  - `crates/set-web/src/lib.rs`：`BacktestReq` 新增 `slip_mode` / `base_bps` / `impact_coef` / `max_bps` / `participation_rate` / `max_fill_qty`，缺省关闭 / 0，旧请求字段不变、保持兼容。
  - `crates/set-web/static/index.html`：回测表单新增滑点模式（固定 / 成交量冲击）、基础 bps、冲击系数、滑点上限、参与率、单笔上限数量；结果区显示未成交挂单笔数与残留持仓数量。
- 滑点口径（触发用原始 K 线、成交用滑点价）：
  - 止损 / 止盈是否触发仍按原始 OHLC 与原始价位判定（保守、不引入未来函数）；触发后成交价按方向加滑点。
  - 方向映射：买入方向（多头开仓、空头平仓）成交价上移；卖出方向（空头开仓、多头平仓）成交价下移。
  - `VolumeImpact`：`bps = base_bps + impact_coef × (order_qty / bar_volume)`，受 `max_bps` 封顶；`bar_volume <= 0` 时回退 `base_bps`（不除零、不 panic）。
  - 费用按成交名义金额（滑点后成交价 × 数量）计算；R 口径使用滑点后的 entry / exit：持仓 entry 为首笔滑点价，多次部分成交按数量加权平均；`cost_r(entry, avg_exit, risk)` 传入的即滑点后价格。
  - 局限：同一根 K 线内 tick 先后仍无法判定，止损优先的保守规则不变；滑点只作用于成交价，不模拟盘口排队与真实成交路径。
- 参与率与部分成交（入场侧）：
  - `participation_rate`：单笔最多吃掉当根成交量的比例；`0.0` 表示不限制（沿用全成旧语义）。`max_fill_qty` 为单笔数量硬上限；两者同时存在时取小。
  - `avail = min(order.qty − filled_qty, bar.volume × participation_rate, max_fill_qty)`（参与率为 0 时跳过成交量限制）。`avail >= 剩余数量` 全成；`0 < avail < 剩余数量` 部分成交：已成交部分按滑点价形成持仓并记 `Fill`，剩余数量保留为挂单（`PartiallyFilled`），后续 K 线继续并入同一持仓（加权平均 entry、累计数量）；`avail <= 0`（如 volume = 0 且参与率受限）本根不成交，挂单继续 `Pending`。
- 出场侧口径（本轮选定，已加测试）：**出场单不按参与率做部分平仓**；当根可成交量不足时整笔出场顺延到后续 K 线，保持 TP1 半仓、TP2、同根双触止损优先等既有规则自洽。即参与率 / `max_fill_qty` 仅约束入场挂单。
- 回测结束残留：末尾强平只处理持仓；未成交（含部分成交后剩余）的挂单保留在券商 `pending`，结果通过 `unfilled_orders`（笔数）与 `open_qty_at_end`（持仓数量）显式暴露，不静默丢弃；`cancel_pending` 可撤销挂单剩余数量。
- 默认值与兼容：`SlippageModel::default()` = `Fixed { bps: 0 }`；`participation_rate = 0.0`；`max_fill_qty = None`。滑点为 0 时成交价与旧实现完全一致，现有价格断言不变。
- 测试（离线）：固定滑点对多头 / 空头、开仓 / 平仓四方向的价格影响；冲击模型随 qty/volume 增大、`max_bps` 封顶、volume = 0 回退；部分成交后剩余量在后续 K 线成交与加权平均 entry；volume = 0 / 参与率 = 0 / 参与率 = 1.0 边界；同根 SL/TP 双触仍止损优先；残留挂单 / 持仓数量统计；撤单取消剩余数量；引擎参数透传到券商；默认运行无残留。
  - 全工作区 **215 通过、0 失败**（broker 43、core 11、data 5、decision 20、engine 13、exchange 104、web 19；上一轮 207，本轮 +8）；`cargo fmt --all -- --check` 干净；`cargo clippy --offline --workspace` 无新增 warning（历史基线约 73 条，本轮新增代码零 warning）；`index.html` / `terminal.html` 内联脚本 `node --check` 通过。
- 本轮未做：资金费（funding rate）；保证金 / 杠杆 / 强平；tick 级先后判定；真实成交量参与的市场冲击系数校准（当前 `impact_coef` 为经验参数，未接真实成交簿）；出场侧部分平仓（当前为整单顺延）；跨根挂单的超时 / 撤单规则扩展。

### 资金费计提与逐仓强平近似（2026-12-14，分支 feat/rust-full-rewrite）

- 背景与缺口：上一轮成交模型只含滑点 / 佣金，持仓存续期间不计资金费；无杠杆、保证金占用与强平判定。本轮补齐**资金费（funding fee）按周期计提**与**逐仓（isolated）保证金 / 强平一阶近似**；两者默认关闭，旧成交价、持仓、R 断言与旧请求字段不受影响。
- 时间单位口径（先核实后建模）：`Bar.time` 为**秒级 Unix 时间**（`set-core/src/model.rs` 注释与 Python `sim/data.py` 一致）；资金费配置字段为 `interval_ms`，内部先 `/1000` 换算成秒，再与持仓 `opened_time`、当前 `bar.time` 计算经过周期数。
- 改动文件：
  - `crates/set-broker/src/paper.rs`：新增 `FundingConfig { rate_per_interval, interval_ms }`、`MarginMode { Isolated, Cross }`、`MarginConfig { leverage, maintenance_rate, mode }`；`Position` 新增 `funding_cost`（计价币，正数支出）与 `funding_intervals`；`ExitReason::Liquidation`（中文「强制平仓」）；`PaperBroker` 新增 `funding`、`margin`、`funding_cost_total`、`liquidation_count` 及对应访问器；`charge_funding` 周期计提；`advance_position` 内强平判定与止损 / 强平优先级。
  - `crates/set-broker/src/lib.rs`：再导出 `FundingConfig`、`MarginConfig`、`MarginMode`。
  - `crates/set-engine/src/lib.rs`：`EngineConfig` 携带 `funding`、`margin`；`BacktestResult` 新增 `funding_cost`、`liquidation_count`、`margin_warning`；runner 从券商读取累计资金费、强平次数，并把 `margin.validate()` 的中文警告填入结果。
  - `crates/set-engine/src/live.rs`：引擎构造券商时透传 `funding`、`margin`。
  - `crates/set-web/src/lib.rs`：`BacktestReq` 新增 `funding_rate`、`funding_interval_ms`、`leverage`、`maintenance_rate`、`margin_mode`（均可选、缺省关闭）；结果 JSON 返回 `funding_cost`、`liquidation_count`、`margin_warning`。
  - `crates/set-web/static/index.html`：回测表单新增资金费率 / 周期、杠杆、维持保证金率、保证金模式；结果区展示资金费成本、强平次数与保证金参数警告；补充「默认关闭 / 近似口径」说明。
- 资金费口径：
  - `rate_per_interval` 为每周期小数费率（如 `0.0001` = 1bp）；**正费率 = 多头支付、空头收取**。`rate = 0` 或周期 `<= 0` 时不计提（纯函数测试覆盖关闭分支）。
  - 周期数：`elapsed = floor(max(now − opened_time, 0) / interval_sec)`，按**已完整经过**的周期计提；新周期对比 `pos.funding_intervals` 增量结算，避免重复计提。
  - 费用名义：当前持仓 `qty × 加权均价(avg_entry)`；TP1 减半后按剩余数量与加权均价计提。符号：多头（+1）支出为正成本，空头（−1）收取为负（冲减成本）。
  - 入账口径：资金费计入**计价币**累计成本（`funding_cost`），**不并入 net R**（旧 R 断言保持不变）；平仓 / 强平时把持仓累计资金费并入 `funding_cost_total`。
- 保证金 / 强平口径（isolated 一阶近似，保守、可关闭）：
  - `leverage <= 0` 或模式非 `Isolated`（`Cross` 预留枚举位、本轮不建模）时整个强平逻辑关闭，行为与旧实现一致。`initial_margin_rate = 1 / leverage`；`margin_used = qty × entry / leverage`。
  - 强平价（忽略手续费 / 资金费的一阶近似）：多头 `liq = entry × (1 − imr + mmr)`；空头 `liq = entry × (1 + imr − mmr)`。多头 `liq >= entry` 或空头 `liq <= entry`（杠杆过低 / 参数异常）视为无效，返回 `None`，不产生强平。
  - 每根 K 线按 high / low 判定：多头 `bar.low <= liq`、空头 `bar.high >= liq` 命中；触发后按强平价平仓，记 `ExitReason::Liquidation`。
  - 止损 / 强平同根优先级（保守：先触发更差价格）：止损价优于强平价时多头 `sl > liq`、空头 `sl < liq`，止损优先；否则强平优先。强平价为未滑点价，`finalize` 仍叠加出场滑点。
  - 保证金占用可由券商访问器暴露；强平后剩余保证金按近似返还，不做穿仓 / 负余额精细处理。
- 校验与警告：`MarginConfig::validate()` 在维持率为负或 `mmr >= imr` 等无效情形返回中文警告字符串，经 `margin_warning` 暴露到 Web 结果；不静默接受异常参数。
- 与既有风控关系：强平是**回测内的成交规则**，不替代上层 `RiskManager`；熔断 / 仓位限制等既有行为不变。
- 简化模型与未建模项（不代表交易所真实强平价）：全仓（cross）；阶梯维持保证金率；ADL；手续费 / 资金费对保证金的实时占用与扣减；真实结算时点与 tick 先后；穿仓损失与负余额；多仓位 / 跨币种组合保证金。
- 默认值与兼容：`FundingConfig::default()` rate = 0、interval = 8h；`MarginConfig::default()` leverage = 0。关闭状态下成交价、持仓数量、R 与第三轮完全一致；旧请求不传新字段即走默认。
- 测试（离线）：资金费周期 floor、多空符号、rate = 0 关闭、跨周期累计、部分数量计提；强平价公式（leverage 10、mmr 0.005、entry 100 → 多头 90.5 / 空头 109.5、margin_used 10.0）、关闭为 0、非法参数 `None` + `validate` 警告；多头 / 空头强平触发；止损优于强平时止损优先；引擎默认运行资金费为 0、强平 0 次、无警告。

### 合约挂单改价 / 改量：OKX 原生 amend 与 Binance/Gate 撤旧下新 saga（2026-12-14，分支 feat/rust-full-rewrite）

- 背景与缺口：`terminal.html` 拖拽改单只作用于本地模拟 journal；合约面板只有下单 / 撤单 / 查询，无改单入口。Binance USD-M 与 Gate 合约**没有原生改单接口**，只能「撤旧单 + 下新单」；OKX 提供 `POST /api/v5/trade/amend-order`（仅部分订单类型 / 状态支持，宽松处理）。本轮补齐统一 amend 接口、Web 幂等编排与前端闭环；交易开关 + 二次确认 + 风控沿用既有链路，默认关闭实盘。
- 改动文件：
  - `crates/set-exchange/src/futures.rs`：`FuturesTrading` 新增可选 `amend_limit_order(...)`，默认返回 `Unsupported`；Binance / Gate 不覆写，由 Web 编排撤 + 下。
  - `crates/set-exchange/src/okx_futures.rs`：实现原生 amend；纯函数 `okx_amend_body(inst, ord_id, new_price, new_size, new_clord_id)` 构造请求体（`newPx` / `newSz` 缺省省略、数量与价格字符串化、`newClOrdId` 可选）；响应解析 `ordId` / `clOrdId` / `sCode` / `sMsg`，错误码沿用 `map_order_error`。
  - `crates/set-web/src/idem_store.rs`：`IdemRecord` 新增 `old_order_id` / `new_order_id` / `degraded`（serde default，旧快照兼容）；`set_saga` 记录 saga 旧 / 新单号与降级标记。
  - `crates/set-web/src/lib.rs`：新增 `POST /api/account/futures/amend`；纯函数 `validate_futures_amend_req`、`amendable_order`、`amend_plan`；`FutClient::amend_limit_order` 透传；风控按改后名义校验；IdemStore 幂等；原生优先、`Unsupported` 降级 saga。
  - `crates/set-web/static/terminal.html`：挂单行新增「改价」按钮（仅未成交限价单可用）；弹窗展示当前价 / 量、新价（必填）、新量（可选）、改后名义预览与二次确认；saga 未完成时醒目告警，不显示改单成功；持仓 SL / TP 条件单提示本轮未开放。
- 支持范围与拒绝口径：
  - 仅支持**未成交**限价挂单；`executed_qty > 0`（部分成交）拒绝在线改量，提示先处理剩余量 / 手动撤单；已成交 / 已撤销 / 失效 / 触发单状态拒绝。
  - 改单计划沿用旧单 `side` / `position_side` / `reduce_only`；价格缺省沿用旧价，数量缺省沿用旧量；改量改变名义，走风控 `approve`；纯改价不改变数量风险，仍做正数与基本校验。
- Saga（Binance / Gate，以及 OKX 返回 Unsupported 时）：
  1. 先从当前挂单列表定位旧单；找不到 / 已成交 / 已撤销直接返回中文错误，不盲目下单。
  2. 撤销旧挂单；**撤单失败绝不继续下新单**，记录 `Failed`（明确拒绝）或 `InFlight`（结果未知）。
  3. 撤旧成功后，用独立新 `client_order_id` 下新单（旧方向 / 持仓方向 / reduce-only，新价新量）。
  4. **撤旧成功但下新失败**：记录保持 `InFlight`（需人工核对补单），响应 `saga_incomplete: true` + 旧单号 / 新 cid + 中文告警，**不返回成功**，避免重复自动撤下。
  5. 下新成功：记录旧 / 新订单号、`degraded: true`，响应 `old_order_id` / `new_order_id` / `client_order_id` / `duplicate` / `degraded`。
- 幂等：同一 amend cid 命中成功记录直接返回缓存（`duplicate: true`）；窗口内 `InFlight` 记录走 `Reconcile`，保守阻止重复 saga；明确失败后允许同单号重试。
- 未建模 / 不确定项：
  - 持仓止损 / 止盈属于条件触发单（trigger / stop order），本轮不实现在线修改，前端仅提示。
  - 撤旧与下新之间存在**成交空档**：旧单撤销后、新单成交前行情可能穿越；saga 不保证价格连续。
  - OKX 原生 amend 对订单类型 / 状态的限制由交易所返回错误；本轮未把所有「不支持」错误码自动降级为 saga，保守返回上游错误。
  - 真实联网下单 / 改单 / 撤单路径未在本轮离线环境验证；精度换算、张数口径沿用既有下单链路。
  - 部分成交订单的剩余量改量、批量改单、改单后保证金 / 名义实时重算未做。
- 测试（离线）：OKX amend body 字段省略 / 字符串化 / cid；改单请求二次确认、价格 / 数量正数、至少一项修改；旧单状态分类（NEW / LIVE 可改，FILLED / PARTIALLY_FILLED / CANCELED / 空状态拒绝）；改单计划保留旧方向与未改字段、名义计算；IdemRecord saga 旧 / 新单号与降级标记持久化，`InFlight` 再次提交走 `Reconcile`。
  - 全工作区 **226 通过、0 失败**（broker 49、core 11、data 5、decision 20、engine 13、exchange 105、web 23；上一轮 221，本轮 +5）；`cargo fmt --all -- --check` 干净；`cargo clippy --offline --workspace` 业务新增代码零 warning（基线 73；+1 为新 trait 方法沿用既有 `async fn in public trait` 结构性提示，与既有 trait 方法同类）；两个 HTML 内联脚本 `node --check` 通过；`cargo build -p set-cli` 通过。

### 合约条件单领域模型与 Binance 触发单骨架（2026-12-14，分支 feat/rust-full-rewrite）

- 背景与缺口：上一轮 amend 闭环中持仓止损 / 止盈仅提示、未开放。本轮落地条件触发单（trigger / stop order）的领域模型、纯函数校验、Web 路由与前端表单闭环；交易开关 + 二次确认 + 风控 + 精度校验沿用既有下单链路，实盘默认关闭。离线环境无法联网核对交易所字段，**宁可显式 Unsupported / 降级，也不编造字段并声称已支持**。
- 改动文件：
  - `crates/set-exchange/src/trigger.rs`（新建）：`TriggerKind`（`StopMarket` / `TakeProfitMarket` / `StopLimit` / `TakeProfitLimit`；后两类本轮仅枚举预留）、`TriggerOrderReq`（symbol、side、qty、trigger_price、kind、reduce_only、position_side、client_order_id、可选 limit_price、close_position）；纯函数 `validate_trigger_req(req, reference_price: Option<f64>)`。
  - `crates/set-exchange/src/futures.rs`：`FuturesTrading` trait 新增 `place_trigger_order(&self, req) -> Result<FuturesOrderReceipt, ExchangeError>`，默认返回 `Unsupported("该交易所条件单暂未适配（触发单字段需联网核对）")`；trait 加 `#[allow(async_fn_in_trait)]`（与既有异步方法一致，注释说明原因）。Binance 实现：先跑 `validate_trigger_req` → cid 长度校验（≤36）→ 纯函数 `binance_trigger_body` 构造表单字段 → 复用现有签名客户端 `POST /fapi/v1/order`；回执 `price` 回填触发价。Gate / OKX 不显式覆写，继承默认 Unsupported。
  - `crates/set-exchange/src/lib.rs`：`pub mod trigger;` 并 re-export `TriggerKind` / `TriggerOrderReq` / `validate_trigger_req`。
  - `crates/set-web/src/lib.rs`：`FuturesTriggerReq`、纯函数 `validate_futures_trigger_req`（产出 `TriggerInput { order, notional }`；reduce_only 默认 true；close_position 名义为 0，否则 qty × trigger_price）；账户只读响应新增 `supports_trigger`（Binance true，Gate / OKX false）；路由 `POST /api/account/futures/trigger`：凭据 → 交易开关 → 二次确认 → 校验 → 非 Binance 返回 501 `trigger_unsupported`（不产生任何下单请求）→ cid 规则 → IdemStore 幂等决策（Cached 重复返回；Reconcile 按 cid 反查；Allow 继续）→ Binance 规格精度校验 → 风控 `approve(notional, account)` → InFlight 记录 → 调用 `place_trigger_order`；`FutClient::place_trigger_order` 三 match 分发。
  - `crates/set-web/static/terminal.html`：持仓表新增「操作」列与止损 / 止盈按钮（按持仓方向推导平仓 side；不支持交易所时按钮 disabled + tooltip）；挂单表新增「触发价」列（`stop_price > 0` 时展示），撤单复用现有逻辑；`openTriggerOrder` 弹窗（类型、触发价、数量、closePosition 勾选后禁用数量框、名义预览、二次确认）；`submitTrigger` 复用 `futPendingCid` / `futOrderBusy` 幂等与忙状态；Unsupported / 错误统一 toast，不显示成功。
- 校验口径（纯函数，中文错误）：
  - 触发价方向：多头止损 trigger < 参考价、多头止盈 trigger > 参考价；空头相反；**参考价缺失时跳过方向校验，只做正数 / 精度校验，不臆造方向**。
  - qty > 0、触发价 > 0；精度复用既有 `validate_order_precision`（tickSize / stepSize / 最小数量 / 最小名义）；reduce_only 与双向 positionSide 冲突规则沿用普通下单。
  - `close_position`（closePosition=true）与 `quantity` 互斥，二选一；closePosition 时省略 reduceOnly / quantity；限价类型必须提供 > 0 的 limit_price，市价类型拒绝携带 limit_price。
- Binance body 口径（纯函数 + 单测断言序列化字段与字符串数值、cid）：`type=STOP_MARKET` / `TAKE_PROFIT_MARKET`（限价预留 `STOP` / `TAKE_PROFIT`）、`stopPrice`、`side`、`quantity`、`reduceOnly`、`positionSide`（双向持仓时）、`newClientOrderId`；closePosition=true 时只发 `closePosition=true`；限价类型附 `price`。
- 失败分类与幂等：Api / Invalid → `Failed`（明确拒绝，允许同单号重试）；其余网络未知错误保持 `InFlight`，不盲目重发；Unsupported → Failed + 501。重复 cid 命中成功记录返回 `duplicate: true`；窗口内 InFlight 走 Reconcile 保守阻止重复提交。
- 未建模 / 不确定项：
  - 仅 Binance **请求构造**已实现；真实联网字段、触发后成交行为、部分成交本轮未验证（离线无 mock 客户端，HTTP 调用顺序与参数未被单测执行，覆盖范围为纯计划 / 校验 / body 构造）。
  - Gate / OKX 触发单字段未联网核对，trait 显式 Unsupported；Web 501 + 前端 disabled / toast 降级，不写猜测性请求体。
  - 限价触发类型（StopLimit / TakeProfitLimit）枚举预留，前端表单未开放。
  - 条件单触发后的部分成交、条件单列表查询、条件单在线改单、批量条件单、全仓组合保证金未做。
  - 触发单用于开仓（非 reduce-only）需显式关闭 reduce_only 并走风控；本轮前端表单固定平仓口径。
- 测试（离线）：触发方向校验（多 / 空、止损 / 止盈、参考价缺失跳过方向）；数量 / 精度；closePosition 与 quantity 互斥；reduce_only / positionSide 冲突；Binance body 字段、字符串数值与 cid；Web validator（confirm + kind + 名义；close_position 零名义；方向校验仅在参考价存在；限价类型需 limit_price）；幂等重复、交易开关 / confirm / 风控拦截、网络未知保持 InFlight 的决策层口径沿用既有下单测试覆盖。
  - 全工作区 **240 通过、0 失败**（broker 49、core 11、data 5、decision 20、engine 13、exchange 115、web 27；上一轮 226，本轮 +14：exchange +10、web +4）；`cargo fmt --all -- --check` 干净；`cargo clippy --offline --workspace` 业务新增代码零 warning（基线 73；trait 异步结构性提示由 `#[allow]` 抑制，计数净下降；历史 warning 未大规模改动）；两个 HTML 内联脚本 `node --check` 通过；`cargo build -p set-cli` 通过。

### 条件单列表 / 状态机 / 成交对账（2026-12-15，分支 feat/rust-full-rewrite）

- 背景与缺口：上一轮条件单只有一次性提交表单，本地无独立列表、状态持久化与成交回报对账；触发后状态只能靠交易所查询，前端没有条件单表格、撤单 / 改单入口。本轮补齐本地状态机、磁盘持久化、列表 API、best-effort 对账与前端表格；交易开关 + 二次确认 + 风控 + 精度校验沿用既有链路，默认关闭实盘。
- 改动文件：
  - `crates/set-web/src/trigger_store.rs`（新建）：`CondStatus`（Pending / Triggered / PartiallyFilled / Filled / CancelPending / Canceled / CancelFailed / Rejected / Unknown）、`CondEvent`、纯函数 `transition(record, event)`；`ConditionalOrder` 全字段记录（id、exchange、symbol、side、kind、trigger_price、limit_price、qty、filled_qty、avg_fill_price、fee、realized_pnl、status、exchange_order_id、client_order_id、trigger_time、created_at、updated_at、failure_reason、idempotency_key、reduce_only、position_side、last_error）；`TriggerStore` 内存缓存 + `conditional_orders.json` 原子快照（临时文件 rename；损坏备份 `.corrupt-<ts>` 后重建空表；写盘失败降级不阻断）；按 exchange / symbol / status 过滤 + offset 游标分页；`reconcile_from_order` 依据交易所委托状态与成交数量更新记录；成交汇总 `apply_fill`（数量加权均价、累计手续费 / 已实现盈亏）。
  - `crates/set-web/src/lib.rs`：`AppState` 新增 `triggers: Arc<Mutex<TriggerStore>>`（启动加载）；trigger 路由提交成功落 Pending 记录，Unsupported / Api / Invalid → Rejected，其余网络未知 → Unknown（记 `last_error`，不臆造成交）；撤单路由按交易所订单号回写 CancelPending → Canceled；新增 `GET /api/account/futures/triggers`（exchange / symbol / status / limit / cursor / reconcile）；非 Binance 返回 `supports_trigger:false` 与空列表 + 中文提示，不产生下单 / 撤单请求。
  - `crates/set-web/static/terminal.html`：合约面板新增「条件单」表格（状态筛选、刷新 / 对账按钮、触发价 / 限价 / 数量 / 已成交 / 均价 / 手续费 / 已实现盈亏 / 状态 / 失败原因）；撤单复用既有 cancel 路由；改单按钮禁用并提示「撤旧单后重新提交」；Unknown 状态红色标注「需到交易所核对」；提交成功 / 撤单后刷新条件单列表。
- 状态口径（纯函数约束）：
  - **触发不等于成交**：`Triggered` 仅表示触发事件被观察到；只有交易所委托 / 成交回报确认后才进入 `PartiallyFilled` / `Filled`。事件迁移不允许 Triggered 直接进 Filled（必须先 PartialFill）；`Unknown` 只能被对账证据改变，不接受生命周期事件直接推进。
  - 终态（Filled / Canceled / Rejected）不被后续部分成交证据回退；对账查不到记录时保留原状态，不臆造成交；网络 / 鉴权失败保持原状态并写 `last_error`，不覆盖为成功。
  - 对账依据：`PARTIALLY_FILLED` → PartiallyFilled；`FILLED` → Filled；`CANCELED` / `EXPIRED` / `CLOSED` → Canceled；`REJECTED` → Rejected；`NEW` / `LIVE` / `UNTRIGGERED` 无成交或终态证据，保留当前本地状态。
- 持久化与幂等：同一客户端单号重放覆盖既有记录，不产生重复条目；快照缺省字段保证旧版本 JSON 可加载；记录不保存 API Key / Secret / Passphrase。
- 风控与策略：触发下单前仍走凭据 → 交易开关 → confirm → 精度 / 最小名义 → 持仓名义 → 当日盈亏 → `approve`；本轮未新增触发价偏离最新价的硬拦截（默认仅提示口径，未实现可配置滑点保护）；超时未成交只做状态标记与提示，**不自动撤单 / 补单**。
- 未建模 / 不确定项：
  - 实时成交回报馈送（WebSocket / 订单推送）未接入；`CondEvent` 的触发 / 成交 / 撤单结果变体当前由离线状态机单测驱动，留待事件馈送接入。
  - 条件单在线改单未开放；前端改单按钮禁用，调整需撤旧单后重新提交。
  - 成交明细（历史成交接口按订单号汇总手续费 / 已实现盈亏）本轮未在对账编排中聚合；记录的 fee / realized_pnl 字段预留，委托口径仅回填成交数量与均价。
  - Gate / OKX 触发单字段未联网核对，仍为 trait 默认 Unsupported；条件单真实联网字段、触发后部分成交行为未验证。
  - 自动撤单 / 补单、超时策略、条件单批量操作、全仓组合保证金未做。
- 测试（离线，纯函数 + 内存 store）：合法生命周期（Pending → Triggered → PartialFill → Filled）与非法迁移（Triggered 直跳 Filled、Unknown 拒绝推进）；撤单成功 / 失败 / 拒绝路径；超时 → Unknown；成交数量加权均价 / 手续费 / 盈亏汇总；持久化往返与同单号重放不重复；损坏文件备份重建；过滤与分页；交易所状态映射（无证据状态保留）；终态不回退。
  - 全工作区 **249 通过、0 失败**（broker 49、core 11、data 5、decision 20、engine 13、exchange 115、web 36；上一轮 240，本轮 +9：web +9，exchange 不变）；`cargo fmt --all -- --check` 干净；`cargo clippy --offline --workspace` 计数 62，与上一轮基线持平，新增业务代码零 warning；两个 HTML 内联脚本 `node --check` 通过；`cargo build -p set-cli` 通过。

### 通知桥接、托盘开关与 Windows CI 构建（2026-12-15，分支 feat/rust-full-rewrite）

- 背景：上一轮桌面壳只有单实例 + 托盘显示/退出；条件单/风控/撤单失败等关键事件没有统一通知出口。本轮在 set-web 定义通知抽象并注入桌面壳；`tauri-plugin-notification` 在离线 registry 无缓存、未引入，桌面通知先走「set-web `NotifySink` → Tauri 事件 `set-notification` → 前端 Notification / 页面 toast」的可离线链路；原生 OS 通知插件列为联网后跟进。
- 改动文件：
  - `crates/set-web/src/notify.rs`（新建）：`NotifyLevel`（Info / Warn / Error）、`NotifySink` trait（同步 fire-and-forget，best-effort，不阻塞 axum handler）、`NoopSink` 默认空实现、`RecordingSink`（离线测试断言）。
  - `crates/set-web/src/lib.rs`：`AppState` 新增 `notifier: Option<Arc<dyn NotifySink>>` 与 `notify_enabled: Arc<Mutex<bool>>`；开关持久化到 `settings.json`（字段 `notifications`，缺省开启）；`AppState::load_with` 注入出口；`start_ephemeral(data_dir, notifier)` 透传；新增 `GET /api/account/notifications` 与 `POST /api/account/notifications`。
  - 事件钩子（关闭开关或无 sink 时直接跳过，通知失败不影响交易主流程）：风控拦截（手动下单 / 合约下单 / 条件单三处 approve 拒绝）、一键熔断开启、撤单成功 / 失败、条件单提交成功 / 被拒 / 状态未知、对账后状态变为 Filled / PartiallyFilled / Canceled / CancelFailed / Unknown。
  - `crates/set-desktop/Cargo.toml`：desktop feature 增加 `serde` / `serde_json`；`crates/set-desktop/src/main.rs`：`TauriSink` 实现 `NotifySink`，经 `AppHandle::emit("set-notification", payload)` 转发（独立 tokio runtime 只发事件句柄，不直接操作窗口）；托盘新增「桌面通知」勾选项（CheckMenuItem），点击切换勾选并 `emit("set-notification-toggle", {enabled})`；单实例聚焦、关闭最小化到托盘、左键切换逻辑保持不变。
  - `crates/set-web/static/terminal.html`：通知开关复选框（`notifyToggle`）经 `/api/account/notifications` 读写；`setupTauriBridge()` 在检测到 `window.__TAURI__.event.listen` 时订阅 `set-notification` / `set-notification-toggle`，否则浏览器环境静默跳过；页面 `notify(title, body, kind)` 为统一呈现入口（浏览器 Notification 授权后再发系统通知，未授权仅 toast）。
- 持久化与运行口径：
  - 数据目录解析沿用 `default_data_dir()`：`SET_DATA_DIR` > Windows `%APPDATA%\SET` > `~/.set`；本轮未新增文件日志，运行日志仅进程标准错误（eprintln），未引入日志轮转依赖。
  - axum 服务运行在桌面壳独立 tokio runtime，不依赖窗口可见性；隐藏到托盘后轮询 / 会话继续运行。
  - 通知级别与前端 toast 样式映射：Info → ok、Warn → warn、Error → err。
- CI（`.github/workflows/`，既有工作流基础上补充）：
  - `ci.yml`：ubuntu/windows matrix 跑 `cargo test --workspace`；ubuntu 增加 `cargo fmt --all -- --check` 与内联脚本 `node --check`；clippy 为 advisory（`continue-on-error: true`，不带 `-D warnings`）——当前存在 62 条历史 warning，不能用严格告警阻断 CI。
  - `tauri.yml`：windows runner `cargo check --features desktop -p set-desktop` 后 `cargo tauri build`，上传 `target/release/bundle/nsis/*.exe` 与 `target/release/bundle/msi/*.msi`；前端为 rust-embed 静态文件，无 npm 构建步骤。
- 未建模 / 未验证项：
  - 原生 OS 通知插件（`tauri-plugin-notification`）、托盘图标状态变色、声音告警未接入；需联网补依赖并补各平台权限。
  - Tauri 前端 API（`@tauri-apps/api`）未打包进 webview；当前事件监听为特性探测的最小实现，外部 URL 注入受限环境下托盘/事件链路需真机复核。
  - 文件日志与按大小轮转（如 5MB 保留 1 份旧文件）未做；当前无文件 logger，日志位置/级别见本节上文。
  - Tauri 自动更新、崩溃后自动重启、开机自启未配置；安装包未做代码签名，Windows SmartScreen 会提示「未知发布者」，杀软可能误报（签名需购买证书并在 CI 配置，当前未配置）。
  - CI 桌面构建未在本机（Linux）实跑；Windows runner 上 WebView2 运行时一般预装，真机安装/托盘/通知行为仍需 Windows 验证。
- 测试（离线）：开关关闭后 sink 不收到记录；开关设置跨进程重载保持；no-op sink 正常丢弃通知。
  - 全工作区 **252 通过、0 失败**（broker 49、core 11、data 5、decision 20、engine 13、exchange 115、web 39；上一轮 249，本轮 +3：web +3，其余不变）；`cargo fmt --all -- --check` 干净；`cargo clippy --offline --workspace` 计数 62，与基线持平；两个 HTML 内联脚本 `node --check` 通过；`cargo check --offline -p set-desktop --features desktop` 通过。

### 条件单前端进度展示与撤单 / 改单状态门控（2026-12-15，分支 feat/rust-full-rewrite）

- 范围：仅前端纯展示与交互门控，不新增真实下单 / 改单网络行为；后端 `CondStatus` 九态（`pending / triggered / partially_filled / filled / cancel_pending / canceled / cancel_failed / rejected / unknown`，serde snake_case）字段与前端映射逐一对齐。
- 改动文件：
  - `crates/set-web/static/cond_orders_ui.js`（新建，UMD 纯函数，无 DOM / 网络依赖）：状态元数据（中文标签 / 颜色 / hint）、`fillProgress` / `fillPercent`（0..1 与 0..100 钳制，数量非正为 0，超填截断 1，负数截断 0）、`cancellable`、`amendable`、`cancelTitle`、`amendTitle`。浏览器挂 `window.CondOrdersUI`，Node 走 `module.exports` 供测试复用。
  - `crates/set-web/tests/cond_orders_ui.test.js`（新建，`node:test` + `assert/strict`，7 个断言）：部分成交 / 全成 / 零数量进度、超填与负数截断、Unknown hint 必须含「人工」与「不自动推进」、未知字符串回退、撤单门控矩阵、改单恒禁用、撤单 title 优先级（状态不可撤 > 无单号 > 只读 > 可撤）。
  - `crates/set-web/static/terminal.html`：引入 `cond_orders_ui.js`；`renderTriggers()` 改为 CondOrdersUI 驱动；`partially_filled` / `filled` 行渲染进度条、百分比与 `filled/qty`；`unknown / cancel_failed / rejected` 显示克制红色 / 提示文案；撤单仅 `pending / triggered / partially_filled` 且有交易所单号、开启交易开关时启用；改单按钮保持禁用（后端未开放条件单在线改单），title 提示撤旧单后重新提交，不伪造成功。
  - `.github/workflows/ci.yml`：`node --check` 覆盖外部 `static/*.js`；ubuntu 步骤新增 `node --test crates/set-web/tests/*.test.js`。
- 口径与未建模项：
  - 撤单门控不含 `unknown`（需人工核对，前端不自动推进）、`cancel_pending`（撤单已在途）及各终态；改单后端无 amend 路由，前端不调用任何改单接口。
  - 条件单在线改单、成交明细 fee / realized_pnl 聚合展示、超时自动撤单 / 补单、真实联网与交易所联调不在本轮范围；状态数值以交易所回报对账为准。
- 测试（离线）：`node --test crates/set-web/tests/*.test.js` 7 pass / 0 fail；Rust 测试总数保持 **252 通过、0 失败**（本轮未改 Rust 文件）；`cargo fmt --all -- --check` 干净；`cargo clippy --offline --workspace --all-targets` 历史 warning 计数与基线持平，本轮无新增。

### 改单 / 下单预览纯函数与响应反馈映射（2026-12-15，分支 feat/rust-full-rewrite）

- 范围：继续保持纯前端映射 + 保守门控，不新增真实下单 / 改单请求；本轮未修改任何 Rust 文件。
- 改动文件：
  - `crates/set-web/static/trade_feedback_ui.js`（新建，UMD 纯函数，无 DOM / 网络依赖）：`orderPreview`（名义价值、手续费、可选杠杆保证金；非法数量 / 价格返回无效且名义为 0）、`exceedsLimit`（单笔名义与风控上限对比；限额未知或输入非法不判超限）、`valuesUnchanged`（拖拽前后数值逐项相等判定，未变化不触发改单）、`classifyResponse`（成功 / 幂等冲突 / 对账恢复 / 降级 saga / saga 未完成 / 平台不支持 / 普通失败 → 级别、是否确认成功、是否受支持、中文标题与明细）。浏览器挂 `window.TradeFeedbackUI`，Node 走 `module.exports`。
  - `crates/set-web/tests/trade_feedback_ui.test.js`（新建，6 个 `node:test` 断言）：预览名义 / 手续费 / 保证金、缺杠杆保证金为 null、0 / 负 / NaN 无效、限额判定边界、拖拽未变化判定、saga 未完成必须 `confirmed=false`、降级 saga 为警告而非绿色成功、幂等 / 恢复 / 不支持 / 失败 / 成功分类。
  - `crates/set-web/static/terminal.html`：引入 `trade_feedback_ui.js`；改单弹窗预览改用 `orderPreview` 并提示是否超单笔风控限额；拖拽止损 / 止盈前后数值未变化时记录日志且不提交改单；`submitAmend` / `submitTrigger` 的响应提示统一走 `classifyResponse`：saga 未完成（502）显示「需人工核对委托」且不刷新列表，降级（撤旧 + 下新）以警告级别提示存在成交空档，平台不支持展示后端原因；仅 `confirmed=true` 后刷新合约 / 条件单列表。
  - `docs/PACKAGING_WINDOWS.md`：补前置依赖（Rust 工具链与离线 registry 缓存、Node 仅用于检查 / 测试而非构建链、WebView2 运行时）、`cargo run -p set-desktop --features desktop` 本地运行命令，以及端口占用、数据目录 `SET_DATA_DIR` / `%APPDATA%\SET`、无文件 logger、杀软 / SmartScreen、离线缺通知插件、交易所 / 订单类型不支持的排查说明；未真机验证项已标注「需真机确认」。
- 口径与未建模项：
  - 保证金预览依赖显式杠杆；本地模拟表单无杠杆字段时保证金返回 null，不臆造杠杆。风控单笔上限从 `/api/risk` 读取后存入前端状态，仅用于预览提示，不替代后端风控拦截。
  - 真实交易所联网回报、部分成交订单在线改量、条件单在线改单、原生 OS 通知插件接入仍不在本轮范围。
- 测试（离线）：`node --test crates/set-web/tests/*.test.js` 13 pass / 0 fail（上一轮 7 + 本轮 6）；Rust 测试 **252 通过、0 失败**；`cargo fmt --all -- --check` 干净；`cargo clippy --offline --workspace --all-targets` 计数 80，与基线持平，本轮零新增 warning。

### 后端边界补测：条件单状态机 / 改单 saga / 幂等重放 / 对账（2026-12-15，分支 feat/rust-full-rewrite）

- 范围：以新增离线单元测试为主，未改动生产代码、未引入依赖、未联网、未触发真实下单；本轮未发现需要修复的真实 bug。
- 改动文件（均为 `#[cfg(test)]` 测试模块内新增用例）：
  - `crates/set-web/src/trigger_store.rs`（4 个用例）：Pending→Triggered→PartiallyFilled→Filled 的成交数量 / 加权均价 / 剩余量递进；触发事件不产生成交；终态（Filled / Canceled / Rejected）与 Unknown 拒绝生命周期事件推进；成交数量 / 均价 / 手续费 / 已实现盈亏持久化重载一致；无成交证据时 Unknown 保留、不臆造成交，已有成交汇总不被缺均价回报覆盖。
  - `crates/set-web/src/idem_store.rs`（2 个用例）：saga 未完成记录保持 InFlight，旧 / 新订单号与 degraded 标记持久化重载后保留，窗口内重放走 Reconcile；成功回执重放不产生第二条记录、回执保留、决策为 Cached。
  - `crates/set-web/src/lib.rs`（1 个用例）：被拒绝 / 已失效（REJECTED / EXPIRED）订单拒绝在线改单。
- 口径与离线未覆盖项：
  - 改单 saga 的「撤旧成功但下新失败 → 502 / InFlight / 人工补单」「撤旧失败不继续下新」分支位于 axum 路由内，当前 `FutClient` 由凭据构建、无 trait mock 注入；本轮通过幂等存储状态与 `amendable_order` 前置校验覆盖可离线部分，路由级编排与真实 HTTP 超时 / 重试时序需联网或补 mock client 后验证。
  - 成交明细 fee / realized_pnl 聚合沿用 `apply_fill` 既有加权口径；对账委托回报仅带 executed_qty / avg_price，不含逐笔成交明细，未硬造聚合字段。
- 测试（离线）：Rust 工作区 **259 通过、0 失败**（broker 49、core 11、data 5、decision 20、engine 13、exchange 115、web 46；web 较上轮 39 +7）；前端 `node --test` 13 pass / 0 fail；`cargo fmt --all -- --check` 干净；`cargo clippy --offline --workspace --all-targets` 计数 80，与基线持平，新增测试代码零 warning。

### 图表价格线几何与校验纯函数（2026-12-15，分支 feat/rust-full-rewrite）

- 范围：新增无 DOM / 网络依赖的 UMD 纯函数模块与 `node:test`；K 线坐标换算仍由 lightweight-charts 的 `priceToCoordinate` / `coordinateToPrice` 负责，未替换图表库缩放口径；未新增网络请求、未改下单 / 风控默认开关、未引入依赖。
- 改动文件：
  - `crates/set-web/static/chart_lines_ui.js`（新建，UMD：浏览器挂 `window.ChartLinesUI`，Node 走 `module.exports`）：`priceToY` / `yToPrice` 线性价格 ↔ 像素 y 换算（越界 clamp、NaN / 负高度 / 零或反向区间返回 null，二者互逆）；`hitLine` 按输入数组顺序返回首条命中线（优先级沿用现有 `hitOrderLine` 遍历顺序）；`decimalsForPrice` / `roundToDecimals` / `snapPrice`（tickSize 为正时吸附到 tick 整数倍，否则按价格量级小数位取整，口径沿用终端 `tickDec` / `roundTick`）；`validateLineOrder` 返回 `{ valid, reason }`（多头 SL<入场<TP1、空头 SL>入场>TP1，缺止损或 TP1 不约束）；`linesUnchanged` 逐项有限数相等判定（口径与 `TradeFeedbackUI.valuesUnchanged` 一致）。
  - `crates/set-web/tests/chart_lines_ui.test.js`（新建，6 个 `node:test` 断言）：换算中点 / 上下边界与互逆、越界 clamp 与边距、非法输入返回 null、命中优先级与半径外 / 非法输入、tick 吸附与量级小数位、多空线序校验与缺字段 / 非法入场价、未变化判定与快照缺失。
  - `crates/set-web/static/terminal.html`：引入 `chart_lines_ui.js`；`validateOrder` 的 SL / TP1 / 入场顺序校验委托给 `validateLineOrder`（提示文案与原内联实现逐字一致）。命中判定、坐标换算与 tick 取整热路径保持图表库调用与原内联实现，避免无头环境无法验证的渲染行为漂移。
- 未接入与待真机验证：
  - 模块内线性 `priceToY` / `yToPrice` 仅作可离线单测的独立辅助，未替换图表库坐标方法；拖拽手柄命中半径在不同 DPI / 缩放下的手感、线性映射与库实际 scale 的一致性、极小价格标的的 tick 精度、边界价相等时的提示，需真机或截图验证。
- 测试（离线）：Rust 工作区 **259 通过、0 失败**（本轮未改动 Rust）；前端 `node --test` **19 pass / 0 fail**（基线 13 + 本轮 6）；`node --check` 全部 `static/*.js` 通过；`cargo fmt --all -- --check` 干净；`cargo clippy --offline --workspace --all-targets` 计数 **80**，与基线持平，新增前端代码不参与 Rust lint。


### clippy 第一批安全清理 + WebView2 打包核对（2026-12-15，分支 feat/rust-full-rewrite）

- clippy：仅清理无行为变化项（`unused_mut`、`clone_on_copy`、`redundant_closure`、未用导入/冗余转换、可折叠 if、`io::Error::other`、`is_multiple_of`、未用生命周期、文档缩进、`sort_by_key`（降序用 `Reverse` 保序）、`div_ceil`（非负 usize）、可派生 `Default`）。`cargo clippy --workspace --all-targets` 计数 **80 → 51**，无新增；negated comparison、参数过多、async-in-trait、from_str 命名、Default 字段赋值等需设计判断的项留待后续分批。
- WebView2 / Windows 打包：`tauri.conf.json` 显式设置 `bundle.windows.webviewInstallMode = { type: "downloadBootstrapper", silent: true }`（Tauri 2 默认值，安装时联网引导 WebView2）；`PACKAGING_WINDOWS.md` 补全 `embedBootstrapper`/`offlineInstaller`/`fixedRuntime`/`skip` 的体积、联网与 Win7 差异，NSIS `currentUser` 与 MSI 区别，以及 `tauri.yml`（artifact `SET-tauri-windows`，路径过滤、`if-no-files-found: warn`）与 `ci.yml`（set-cli artifact `SET-windows-x86_64`）的分工。
- 验证（离线）：Rust **259 通过 / 0 失败**；前端 `node --test` **19 pass / 0 fail**；`cargo fmt --check` 干净；`cargo check --features desktop -p set-desktop` 通过（tauri-build 成功解析配置）。Windows 真机安装、WebView2 引导与托盘行为仍需在 Windows runner/真机确认。

### 提交状态机与幂等重试判定（2026-12-15，分支 feat/rust-full-rewrite）

- 范围：新增无 DOM / 网络依赖的 UMD 纯函数模块与 `node:test`；未新增网络请求、未改下单 / 风控默认开关、未引入依赖；请求参数与既有客户端单号（`pendingCid` / `futPendingCid`）逻辑保持不变。
- 改动文件：
  - `crates/set-web/static/submit_state_ui.js`（新建，UMD：浏览器挂 `window.SubmitStateUI`，Node 走 `module.exports`）：状态 `idle / submitting / succeeded / failed / timeout / duplicate`；`transition(state, event)` 返回 `{ state, ok, reason }`，非法迁移保持原状态且不抛异常；`canSubmit`（仅 idle / failed / timeout 可发起）；`retryDecision(state, { idempotent, sameKey })`（仅失败 / 超时且同一幂等键允许安全重试；duplicate 不自动重试，提示对账；succeeded 不重试）；`buttonDisabled` 与中文 `hint`。
  - `crates/set-web/tests/submit_state_ui.test.js`（新建，7 个 `node:test` 断言）：重复点击被拒、成功后不可再提交、超时同键可重试 / 换键不重试、duplicate 不自动重试、非法迁移不改变状态、reset 回 idle、提示与禁用口径一致。
  - `crates/set-web/static/terminal.html`：仅引入 `submit_state_ui.js` 供浏览器全局使用；既有 `S.submitting` / `S.futOrderBusy` 布尔防重复标志与 fetch 流程保持原样，未接入状态机。
- 未接入与待真机验证：
  - 现有 `api()` 不区分网络超时与普通错误，三条提交流程（现货下单、合约下单、改单 / 条件单）各自维护独立忙碌标志；把布尔标志替换为状态机、并按超时 / 失败 / 幂等冲突更新按钮禁用与提示，会牵动现有 fetch 路径，无头环境无法验证，本轮未做。模块纯函数已就绪，待真机 / 截图接入：提交期间禁用按钮、成功后锁定、超时同键重试、duplicate 引导对账。
  - 后端幂等语义（同 clientOrderId 重放返回同一回执、不重复记账）由 `idem_store` 既有测试覆盖；前端重试只复用既有单号，不生成新单。
- 测试（离线）：Rust 工作区 **259 通过、0 失败**（本轮未改动 Rust）；前端 `node --test` **26 pass / 0 fail**（基线 19 + 本轮 7）；`node --check` 全部 `static/*.js` 通过；`cargo fmt --all -- --check` 干净；`cargo clippy --offline --workspace --all-targets` 计数 **51**，与基线持平。

### 订单 / 持仓对账恢复纯逻辑与 mock 测试（2026-12-15，分支 feat/rust-full-rewrite）

- 范围：新增**不依赖网络、输入为本地状态 + 交易所拉取结果**的对账模块，只产出修正计划（`ReconcilePlan`），不发起请求、不自动下单 / 撤单 / 改单、不直接改写本地存储；未新增依赖、未改交易默认开关、前端本轮未改。
- 改动文件：
  - `crates/set-web/src/reconcile.rs`（新建，`pub mod reconcile`）：
    - 委托对账 `reconcile_orders(local, exchange, reachable)`：按 `clientOrderId` 匹配；`FILLED / PARTIALLY_FILLED / CANCELED / REJECTED / NEW` 分别映射成交、部分成交、已撤、拒绝、保持挂单；部分成交按 `executed_qty / avg_price` 记录证据并计算剩余量；`reachable=false`（查询不可达 / 超时未查到）保留未知状态（`QueryAgain`），`reachable=true` 仍未查到标记「需人工核对的确认缺失」，不臆造成交或撤单。
    - 撤单超时专项 `reconcile_cancel(local, exchange, cancel_timed_out)`：超时后交易所仍挂单 → 保持待确认；已撤 → 标记已撤；超时期间成交 → 以成交记录为准；未查到 → `QueryAgain`，不谎报已撤。
    - 幂等冲突 `detect_conflicts`：同一 `clientOrderId` 的方向 / 数量 / 价格 / 持仓方向与交易所记录不一致时输出 `ConflictRecord`，动作 `Conflict`，以交易所记录为准，不重复下单、不重复记账；本地成功（终态）记录只核对冲突，不产生状态推进动作。
    - 持仓对账 `reconcile_positions(local, exchange)`：按 `symbol + positionSide` 配对，输出数量差 / 均价差与缺失侧（本地缺 / 交易所缺）；交易所均价缺失而本地有均价时 `Skip` 保守跳过；只计算差异与建议，不输出杠杆 / 保证金调整。
    - 条件单联动 `reconcile_triggers(local, exchange)`：交易所成交 / 部分成交 / 已撤 / 拒绝时给出建议状态与剩余量；挂单状态保持本地状态；**触发 ≠ 成交**，无成交证据不推进成交类状态。
    - 汇总入口 `reconcile(...)` 合并委托、持仓、条件单计划与备注；`LocalOrder::from_idem` 从既有 `IdemRecord` 构造快照（不复制回执之外的敏感字段）。
  - `crates/set-web/src/lib.rs`：仅新增 `pub mod reconcile;`；未改动任何既有路由、`FutClient` 分发或请求参数。
- 对账规则与边界：
  - 终态（已成交 / 已撤 / 已拒绝）不回退；缺均价 / 缺字段不用空值覆盖本地已有成交汇总；`Unknown` 只能由对账证据改变。
  - 计划中的动作均为描述性枚举（`MarkFilled / MarkPartiallyFilled / MarkCanceled / MarkRejected / KeepPending / QueryAgain / ConfirmedAbsentManualCheck / Conflict`）；当前没有应用入口，模块只做纯计算与离线测试。
- 测试（`#[cfg(test)] mod tests`，构造数据、不联网，共 **11** 个用例）：全部成交证据、部分成交剩余量、终态与挂单保持、不可达未知 / 可达缺失人工核对、幂等冲突标记且不重复下单、成功记录仅核对冲突、撤单超时三种分支、持仓一致 / 数量缺失 / 本地缺失、均价缺失保守跳过、条件单仅在成交证据下推进、空交易所列表不 panic 且不覆盖已有成交汇总。
- 未接入与待后续：
  - **未接入路由 / 应用入口**：Web 层当前无独立本地持仓表，对账结果也没有对应展示位；本轮按约束只交付纯计算 + 测试。接入时需要先明确「计划 → 显式确认 → 应用到 `TriggerStore / IdemStore`」的入口与确认 UI。
  - 路由级 HTTP 时序（真实断线重连顺序、超时触发、分页历史补齐）离线无法覆盖，列为后续项；如需测路由编排，再评估最小 trait mock 实现（本轮未改 `FuturesTrading` trait 签名、未引入 mock 框架）。
  - 真实 API 的状态字符串、成交字段口径与持仓方向归一化需在联网环境回归核对。
- 测试（离线）：Rust 工作区 **270 通过 / 0 失败**（基线 259 + 本轮 11；set-web 57 = 基线 46 + 11）；前端 `node --test` **26 pass / 0 fail**（本轮未改前端）；`node --check` 全部 `static/*.js` 通过；`cargo fmt --all -- --check` 干净；`cargo clippy --offline --workspace --all-targets` 无 `reconcile.rs` 诊断，新增代码零告警，存量告警与基线持平。

### 对账报告 / 按需接口与前端展示（2026-12-15，分支 feat/rust-full-rewrite）

- 接入点：
  - 路由：`POST /api/account/reconcile?exchange=binance&apply=auto`（`apply` 缺省 `false`，只读生成报告，不写回本地存储）。
  - 服务：`lib.rs::account_reconcile` 通过既有 `FutClient`（`allow_trading=false`）拉取 `open_orders` 与 `positions`；本地输入为 `IdemStore::all_records()` 与 `TriggerStore::active_records()`；调用 `reconcile.rs` 纯逻辑生成 `ReconcilePlan`，再由 `build_report` 汇总为 `ReconcileReport`。
  - 持久化：`reconcile.rs::save_report` 原子写入数据目录 `reconcile_reports.json`（临时文件 rename，保留最近 20 份）；不保存密钥 / 回执之外的敏感字段。
  - 前端：`static/reconcile_ui.js`（UMD：`window.ReconcileUI` / `module.exports`，无 DOM / 网络依赖）+ `tests/reconcile_ui.test.js`；`terminal.html` 合约面板新增「对账」按钮、汇总（一致 / 差异 / 待确认 / 错误）与明细表（类型、单号、数量 / 价格 / 状态对比、原因、建议动作、处理提示）。
- 自动 vs 人工边界：
  - **可本地自动修正（`auto_applicable`，需 `apply=auto` 且有交易所明确证据）**：确认成交 → 幂等记录写成功回执；确认拒绝 → 幂等记录置 `Failed`；条件单按既有 `reconcile_from_order` 更新状态与成交汇总；幂等冲突条目标记 `degraded`。
  - **必须人工确认（`requires_manual`）**：撤单、改单、补单 / 重新下单、冲突复核、超时 / 未知 / 确认缺失条目；对账不调用下单 / 撤单 / 改单，前端不提供未经确认的一键补单。
  - 持仓对账只计算数量 / 均价差异与建议；当前 Web 层无独立本地持仓表，持仓差异条目均为人工复核，不调整杠杆 / 保证金。
  - 网络 / 鉴权 / 超时错误：拉取失败时本地订单与持仓状态保持不变，报告追加 `error` 明细与备注，不判定委托不存在。
- 测试（离线）：Rust **274 通过 / 0 失败**（基线 270 + 本轮 4：报告分类与自动 / 人工标志、冲突人工复核、拉取错误保留未知、报告历史原子保留）；前端 `node --test` **31 pass / 0 fail**（基线 26 + 本轮 5：汇总计数、桶筛选、分类标志、错误隔离、动作 / 处理文案）。
- 未接入与待后续：
  - **定时对账未接入**：本轮为按需触发；未引入调度框架 / 后台任务。若后续要启动定时只读对账，需单独评估间隔配置与默认开关（分叉项：是否默认开启定时对账）。
  - **HTTP handler 离线未覆盖**：`FutClient` 绑定真实交易所实现，本轮未改 trait 签名、未引入 mock 框架；路由层时序（真实断线重连顺序、超时触发、分页历史补齐）需联网 / 真机验证。服务层纯函数（计划生成、报告分类、自动 / 人工判定、报告持久化）已在 `reconcile.rs` 单测覆盖。
  - `apply=auto` 后端路径已就绪，前端本轮只做只读面板；自动修正的二次确认 UI 与「查看详情 / 跳转撤单 / 改单 / 条件单操作」接线留待后续。
  - 真实 API 状态字符串、成交字段口径、持仓方向归一化需联网回归核对。

### 定时只读对账、人工确认入口与服务层集成测试（2026-12-15，分支 feat/rust-full-rewrite）

- 接入点与设置项：
  - 设置：`Settings.reconcile_interval_secs: Option<u64>`（持久化到 `settings.json`）；`AppState.reconcile: Arc<Mutex<ReconcileRuntime>>` 记录 `interval_secs / last_at / last_status / last_error / applied_count`。**默认 `0` = 关闭**（保守，未默认开启定时）；仅在已配置凭据且间隔 > 0 时后台运行。
  - 路由：`GET /api/account/reconcile/settings` 查询间隔与最近运行状态；`POST /api/account/reconcile/settings` 提交 `{ interval_secs }`（`0` 关闭）。按需接口仍为 `POST /api/account/reconcile?exchange=...&apply=auto`。
  - 后台任务：`lib.rs::reconcile_background` 挂在既有 tokio runtime（`serve()` 与 `start_ephemeral()` 各 `tokio::spawn`，未引入调度框架 / 新依赖）；间隔为 0 时每 30 秒复查配置；开启后按间隔轮询。后台运行 **`apply` 恒为 `false`**，只做只读拉取 + 生成报告，不撤单 / 不改单 / 不补单，也不写本地状态；连续失败指数退避，封顶 `RECON_BACKOFF_CAP_SECS = 1800` 秒；网络 / 鉴权失败保留原状态并写入 error 状态，不刷屏。
  - 只读接缝：`ReconcileSource`（两个 `Arc<dyn Fn() -> Pin<Box<dyn Future<...>> + Send>>` 闭包：拉挂单、拉持仓）；生产构造在 `FutClient::reconcile_source`，复用既有 `open_orders` / `positions` 读取方法；**未改 `FuturesTrading` trait 签名**，无第三方 mock 框架；mock 仅存在于 `#[cfg(test)]` 模块。
  - 编排服务：`run_reconciliation(st, source, exchange, apply, now)` 集中「拉取 → 本地快照 → `run_reconcile` → `build_report` → 可选 `apply_reconcile_plan` + 持久化幂等 / 条件单记录 → `save_report` → 更新 runtime 状态」；`account_reconcile` handler 变薄为凭据校验 → 构造只读 client → 调服务。
- 前端变化（`reconcile_ui.js` 纯函数 + `terminal.html` 接线；DOM / 网络只在 HTML 层）：
  - 纯函数：`disposition`（auto / manual / wait）、`manualTarget`（orders / triggers / positions / none）、`applyConfirmText`（二次确认文案，明确仅更新本地状态 / 快照 / 幂等记录，不向交易所下单 / 撤单 / 改单）、`intervalEnabled`、`describeInterval`、`statusText`。
  - `auto_applicable` 条目：「本地修正」按钮 → 二次确认弹窗 → 调 `?apply=auto`；失败 / 超时保留旧报告与本地结论，错误态提示。
  - `requires_manual` 条目：「人工处理」入口；能复用既有挂单 / 条件单行的，按 `data-cid / data-oid / data-tid` 定位并滚动高亮；无法自动执行的（补单 / 冲突复核 / 超时未知）弹出原因与操作指引；**不提供一键撤单 / 一键补单**。
  - 面板新增间隔输入、保存按钮、最近运行时间 / 状态 / 错误展示；汇总与明细筛选、状态文案、确认流程均由 `reconcile_ui.js` 纯函数承载。
- 自动 vs 人工边界（与上轮一致，本轮补 UI 接线）：
  - 本地自动修正仅限：确认成交 → 幂等记录写成功回执；确认拒绝 → 置 `Failed`；条件单按既有 `reconcile_from_order` 更新；冲突条目标记 `degraded`。部分成交、已撤、待确认、超时 / 未知条目保持 `InFlight`，等待后续对账证据。
  - 人工处理覆盖：撤单 / 改单、补单 / 重新下单、冲突复核、超时 / 未知 / 确认缺失、持仓数量 / 均价差异；对账链路不发起任何交易所写操作。
- 测试（离线，不联网；mock 只进测试二进制）：
  - 服务层 `mod reconcile_service_tests`（6 个 `#[tokio::test]`）：部分成交（只读与 `apply=auto` 均不推进幂等记录）、可达但委托缺失（人工核对）/ 不可达（`query_again`，记录不变）、幂等冲突（人工，apply 后 `degraded=true`）、持仓差异（人工、不动保证金）、鉴权 / 网络错误（`reachable=false`、error 计数、runtime `last_status=="error"`、记录仍 `InFlight`）、空响应（可达、error=0、不 panic）。
  - 前端 `node --test`：3 个新用例（`disposition` / `manualTarget`、`applyConfirmText`、间隔与状态文案）。
- 门禁实测：Rust 工作区 **280 通过 / 0 失败**（基线 274 + 本轮 6 服务层用例；set-web 67）；前端 **34 pass / 0 fail**（基线 31 + 本轮 3）；`node --check` 全部 `static/*.js` 通过；`cargo fmt --all -- --check` 干净；`cargo clippy --offline --workspace --all-targets` 新增代码零告警，存量告警与基线持平。
- 未接入与待后续：
  - **HTTP handler 路由层离线未覆盖**：接缝覆盖到服务函数层；`FutClient` 仍绑定真实交易所实现，axum 路由 / 状态码 / 查询参数解析未写离线测试（原因：未引入 trait mock 与测试 AppState 装配；后续若补，需先评估最小 handler 测试装配）。
  - 定时为「按需 + 后台只读」；后台任务只取凭据列表第一个交易所；未提供前端「立即触发」按钮（内部服务函数可直接调用，HTTP 触发仍走按需接口）。
  - 分叉项（需用户拍板，本轮未擅自扩大）：定时对账是否默认开启（当前默认关闭）；前端是否保留 `apply=auto` 二次确认入口（本轮已实现本地修正按钮）；是否新增交易所；是否为测试改 `FuturesTrading` trait 签名（当前未改）。
  - 真实 API 状态字符串、成交字段口径、持仓方向归一化、后台退避在真实断网 / 鉴权失效下的表现需联网回归核对。

### 对账本地安全修正默认策略与审计日志（2026-12-15，分支 feat/rust-full-rewrite）

- 接入点 / API / 前端变化：
  - 模式参数：`ReconcileQ.apply` 由布尔改为字符串；内部枚举 `ApplyMode { None, Local }`。`apply=none` 纯只读；`apply=local` 仅本地安全修正；`apply=auto` 作为 `local` 兼容别名；缺省跟随设置 `auto_apply_local`（缺省 true → Local）。后台定时对账固定 `ApplyMode::None`、来源标签 `scheduled`，**恒只读、不写本地状态**。
  - 设置：`Settings.auto_apply_local: Option<bool>`，运行态 `ReconcileRuntime.auto_apply_local: bool`（缺省 true），经 `save_settings()` 持久化；`GET/POST /api/account/reconcile/settings` 往返该字段。
  - 审计落盘：数据目录 `reconcile_audit.jsonl`（追加写、行级 JSON、损坏行跳过；属运行时数据，已被 `.gitignore` 的 `*.jsonl` 覆盖，不入库、不提交）。新增 `GET /api/account/reconcile/audit?limit=`（默认 100、上限 500，新的在前）。
  - 服务编排：`run_reconciliation(..., mode: ApplyMode, source_tag: &str, now)`；仅 `Local` 分支调用 `apply_reconcile_plan`、写审计、保存幂等 / 条件单记录；`None` 分支只写只读备注。`apply_reconcile_plan` 返回 `(修正条数, Vec<ReconcileAuditEntry>)`。
  - 前端：`reconcile_ui.js` 新增 `resolveApplyMode / sourceLabel / auditText`；`terminal.html` 新增 `auto_apply_local` 复选框（默认勾选，文案明确「仅更新本地记录，不会向交易所下单 / 撤单 / 改单」）与审计条目表；按需对账请求不再携带 apply（后端按设置解析）；单条本地修正按钮改传 `apply=local`；对账完成后刷新审计列表。
- 自动 vs 人工边界（未新增任何交易所写动作，未改 `FuturesTrading` trait，未引新依赖）：
  - 可自动应用（仅本地、无资金风险）：已确认成交的幂等回执写入、确认拒绝置 `Failed`、条件单成交状态推进、冲突条目标记 `degraded`；逐条写审计。
  - 仍必须人工确认：交易所侧撤单 / 改单 / 补单 / 重新下单；前端不提供一键自动下单 / 撤单；部分成交、已撤、待确认、超时 / 未知条目保持 `InFlight`。持仓数量 / 均价差异只报告、不写本地记录、不记审计。
- 审计字段（`ReconcileAuditEntry`）：`ts`、`exchange`、`source`（`on_demand` / `scheduled` / `manual`）、`report_id`（可空，关联报告 `generated_at`）、`client_order_id`（可空）、`symbol`、`record_kind`（`idem_order` / `trigger`）、`field`（`status` / `degraded`）、`before`、`after`、`reason`、`action`。不含凭据 / 密钥。
- 测试（离线 mock，不联网）：Rust 服务层新增 4 例（Local 落审计且 before→after 字段正确；只读模式不写审计且记录不变；`resolve_apply` 参数与缺省规则；审计读取跳过坏行、新的在前、限量截断）；前端 node 新增 2 例（模式解析、来源标签与变更摘要）。
- 未接入 / 待后续：HTTP handler 路由层仍离线未覆盖；真实 API 状态字符串与成交口径需联网回归；`manual` 来源标签已预留，当前前端人工确认走 `on_demand` 批次；定时对账默认关闭的分叉项、是否保留 `auto` 别名兼容之外的旧入口，维持现状未擅自扩大。

### 图表拖拽改单预览与确认状态机（2026-12-15，分支 feat/rust-full-rewrite）

- 纯模块 `static/chart_drag_ui.js`（UMD + `module.exports`，无 DOM / 网络依赖）：
  - 换算：像素 ↔ 价格委托 `chart_lines_ui.js` 的 `yToPrice / priceToY`；数量 ↔ 名义价值按合约面值、数量 tick / 小数位取整；价格按 tick / 小数位取整。精度、最小变动、合约面值等参数均由调用方传入，不硬编码交易所规则。
  - 预览 `buildPreview`：复用 `TradeFeedbackUI.orderPreview`（名义 / 手续费 / 保证金）与 `exceedsLimit`（风控限额）、`ChartLinesUI.validateLineOrder`（线序）；输出 `valid, reason, price, qty, notional, fee, margin, riskAmount, rewardRiskRatio, withinLimits, precisionOk, lineOrder, clientOrderId`。风险金额 `|entry-sl|×qty×contractSize`；盈亏比 `|tp1-entry|×qty×contractSize / riskAmount`。校验顺序：基础数量 / 价格 → 精度取整 → 线序 → 限额。
  - 状态机 `draft → preview → confirmed / cancelled / failed`：`createDragState / transitionDrag / canConfirm / isTerminal`；非法迁移不抛异常、返回原状态；`fail` 保留原参数与 `client_order_id`（快照进 `retained`），`retry` 回 `draft` 并保留快照；状态机本身不自动重试下单。
- `terminal.html` 薄接线：pointerdown 进入 preview 态，pointermove 经 `buildPreview` 更新提示（数量 / 名义 / 手续费 / 风险金额 / 盈亏比 / 校验原因），pointerup 走既有 `commitDragAmend` 改单路径或既有 `confirmOrder` 下单确认与风控闸门；未复制既有 `validateOrder` / 提交状态 / 反馈模块逻辑。
- 测试（node:test，4 例）：换算边界（零 / 负数量、非法价格、tick 吸附、像素价格互逆）；风险金额与盈亏比（多 / 空对称、缺止损为空）；超限 / 线序错误 / 精度未取整；状态迁移与失败不丢单号、retry 回 draft。
- **需真机 / 浏览器人工验证**：无头环境无法验证真实鼠标拖拽命中与 lightweight-charts 坐标换算；指针事件绑定保持简单，真实拖拽体验、tip 定位、改单二次确认交互需在浏览器回归。请求失败的线上表现仍沿用既有反馈模块与表单还原逻辑。

### 条件单部分成交展示纯函数（2026-12-15，分支 feat/rust-full-rewrite）

- 接入点 / 前端变化：`cond_orders_ui.js` 新增纯函数 `fillInfo({qty, filledQty, avgPrice, status})`，复用既有 `fillProgress / fillPercent / normalizeStatus / statusMeta`；输出 `valid, executed, remaining, avgPrice, percent, progress, state(filled/partial/open/invalid), text, reason`。`terminal.html` 的 `renderTriggers` 用其结果渲染剩余量标签与状态 tooltip；未新增撤单 / 补单按钮，未引入网络请求。
- 边界：数量非正 → `invalid`，executed / remaining 归零；负成交截断为 0；超量成交剩余截断为 0、进度 100%；均价缺失或非正 → `null`；状态文案沿用状态元数据，未知状态不臆造成交。
- 测试：node:test 新增 5 例（全部成交、部分成交剩余与均价、尚未成交、数量非法防御、均价缺失 / 负成交 / 超量截断）；前端套件 45 pass / 0 fail。
- 门禁实测：Rust 284 pass / 0 fail（本轮无 Rust 改动，基线持平）；clippy 51 告警（基线持平，新增零告警）；fmt 干净；HTML 内联脚本 `node --check` 通过。
- 未接入：不做自动撤单 / 补单；部分成交均价与剩余量以交易所回报字段为准，离线不覆盖真实成交口径；浏览器真机展示未验证。

### 文档精简与 Release 工作流补强（2026-12-15，分支 feat/rust-full-rewrite）

- 旧 Python README 整体归档至 `docs/legacy-python/README.md`；根 README 重写为 Rust workspace + axum + rust-embed + Tauri 2 现状（能力、架构、命令、数据目录与密钥安全、交易所支持状态、测试打包与免责声明）；新增 issue / PR 模板；`docs/` 旧 Python 设计文档顶部加现状提示横幅，指向根 README，未大改内部描述。
- `release.yml` 新增 Tauri Windows 构建作业（NSIS `.exe` + MSI `.msi` artifact，`if-no-files-found: error`）；Release 创建步骤仅在 `refs/tags/v*` 执行，手动 `workflow_dispatch` 只产出 artifact、不建 Release；仅使用内置 `GITHUB_TOKEN`，未引入额外密钥步骤。
- 未实机验证：Windows Tauri 编译与打包在 Linux 环境无法运行；YAML 经 `python3 -c yaml.safe_load` 解析通过（本机无 actionlint）。

## 6. 提交与 CI

- 当前工作分支：`feature/chart-advanced-ui`（HEAD `4036c30`）。
- 远端现状（2026-12-14 fetch 核实）：`origin` = `https://github.com/034714/SET.git`；
  `origin/main` = `cdb2834`（旧 Python 版，无 `set-rs/`、无 `.github/workflows/`）；
  `origin/feat/rust-full-rewrite` = `dacaa91`（此前已推送的 Rust 进度，领先 main
  28 个提交）。本地 `feature/chart-advanced-ui` 相对该远端分支**领先 4 个提交、
  0 落后、可快进**（`3541ab1` 图表终端、`b74e05f` 文档、`91436d3` AI 持久化、
  `4036c30` 填单/CI）；相对 `main` 共领先 32 个提交。远端暂无 `feature/**`。
- 推送二选一（均为非强制、不改 `main`；凭据运行时注入，不写入 remote/文件/
  日志/提交信息）：

  ```bash
  # 方案 A（推荐，延续既有远端分支，快进）：把本地 HEAD 推到 feat/rust-full-rewrite
  git -c credential.helper='!f(){ echo username=oauth2; echo "password=$GITHUB_TOKEN"; };f' \
    push origin HEAD:feat/rust-full-rewrite

  # 方案 B（保留独立功能分支并开 PR）：
  git -c credential.helper='!f(){ echo username=oauth2; echo "password=$GITHUB_TOKEN"; };f' \
    push -u origin feature/chart-advanced-ui
  ```

  或先 `gh auth login` 再执行上述 `git push`。若对 `034714/SET` 无写权限，
  则推到个人 fork 并提供 PR 链接。**不要直接 push/合并到 `main`**（默认分支
  仍是旧 Python，且 Rust 重写体量很大，应先走 PR 评审）。
- 触发：push 到 `main`/`feat/**`/`feature/**`、PR、手动 `workflow_dispatch`；
  标签 `v*` 触发 Release 构建发布。
- 安全：对话中曾明文出现的 GitHub token 建议在项目结束后撤销并轮换；
  不要把 token 写进 remote URL、提交信息或仓库文件。
