# set-rs — SET 的 Rust 重写（进行中）

本目录是 Self-Evolving Trader 的 **Rust 全量重写**工作区。旧 Python 架构脚本、旧静态页面与 Python 依赖清单已从当前工作区移除；Rust/Tauri 构建、测试与打包链路不读取、不复制、不依赖 Python 脚本、旧依赖或 PyInstaller 产物。

> 状态：核心地基 + 模拟撮合/风控/规则/标签/LLM 客户端 + 可替换策略源（EMA/AI 决策映射）
> + 回测自动沉淀经验卡 + 本地 Web 控制台 + 多交易所公共行情（币安/Bybit/OKX/Gate/火币HTX）
> + 实时模拟盘轮询会话（AI 逐根决策、EMA 回退、限频、持仓/挂单跨重启快照）已完成；
> + 合约私有接口：Binance USD-M、Gate 合约、OKX 合约的账户只读、限价下单/撤单等已接通，默认只读、显式开启交易；AI 信号与自动实盘下单未接通；
> Tauri 2 桌面壳已接入单实例、系统托盘（关闭最小化到托盘、菜单退出）与通知事件转发
> （后端 `NotifySink` → Tauri 事件 → 浏览器 Notification / 页面 toast；托盘可切换通知开关），
> 自动更新提供签名/更新源配置模板（`tauri.conf.updater.example.json`，需密钥后启用）；
> Windows CI 打包 NSIS/MSI；Bybit/OKX 私有签名仍在完善中；MT5 需本地终端桥接（见 `docs/MT5_BRIDGE.md`）。

## 快速开始（Windows 单 exe）

从 GitHub Actions 产物下载 `SET-windows-x86_64`（解压得到 `SET.exe`），双击运行，
或在命令行执行：

```powershell
SET.exe serve                 # 启动控制台并自动打开浏览器（默认 127.0.0.1:8777）
SET.exe serve --port 9000 --no-open
SET.exe backtest data.csv     # EMA 基线策略逐根回测，打印胜率/净R/最近交易
SET.exe fetch bybit BTC/USDT 15m 20   # 拉取 Bybit 公共行情（binance/okx 同理）
SET.exe data inspect sample.csv
```

控制台「实时模拟」页可选币安/Bybit/OKX、交易对与周期，启动后每 10 秒轮询，
仅对**已收盘** K 线逐根推进纸面成交（首次用约 200 根预热指标），
平仓并入交易日志并自动沉淀经验卡；停止时保留持仓、不自动平仓。
信号源可选 EMA 基线或 AI 决策：AI 模式每根新收盘 K 线结合最近 100 根与经验卡调用模型，
模型观望/缺 Key/异常时自动回退 EMA，状态区会显示最近信号理由与 AI 提示。

控制台「交易总览」可直接填写 CSV 路径运行回测，结果会并入交易日志并自动沉淀经验卡；
也可点「AI 分析当前数据」调用 OpenAI 兼容模型，返回完整价位，
确认后可一键填入手动下单表单（仅模拟记录，不自动下单）。

回测成本与成交模型：点差 / 滑点 / 佣金 bps 折算手续费与 R；成交价滑点可选固定 bps 或
成交量冲击（基础 bps + 系数 × 单笔数量/当根成交量，封顶 bps），买入方向成交价上移、卖出
方向下移；参与率限制单笔最多吃掉当根成交量的比例（0 = 不限制），不足时部分成交、剩余
数量后续 K 线续填。以上参数缺省为 0 / 关闭，与零成本旧口径一致。

资金费按固定周期（缺省 8 小时）与持仓名义（数量 × 加权均价）计提，计入计价币成本、不并入净 R；
杠杆 ≤ 0 时关闭保证金 / 强平模型。强平为逐仓（isolated）一阶近似：初始保证金率 = 1/杠杆，
多头强平价 = 入场 × (1 − 初始保证金率 + 维持保证金率)，空头反向；全仓、阶梯维持保证金、ADL、
手续费 / 资金费对保证金的实时影响、穿仓负余额与真实结算时点均未建模，不代表交易所真实强平价。

合约挂单改价 / 改量：OKX 走原生 `amend-order`；Binance / Gate 无原生改单，由后端编排「撤旧单 + 下新单」，
仅支持未成交限价单，部分成交订单不在线改量；撤旧成功而新单失败时标记为需人工核对补单，不返回成功。
合约条件触发单（止损 / 止盈市价单）：仅 Binance USD-M 请求构造与下单骨架落地（离线环境未联网验证字段与成交行为）；
Gate / OKX 触发单字段需联网核对，trait 显式返回 `Unsupported`，Web 返回 501、前端禁用按钮并提示改用限价 / 市价手动平仓，不产生下单请求。
触发单默认 reduce-only（平仓用途）；限价触发类型（StopLimit / TakeProfitLimit）仅枚举预留、前端表单未开放。
条件单本地状态机 + `conditional_orders.json` 持久化：待触发 / 已触发 / 部分成交 / 已成交 / 撤单中 / 已撤 / 撤单失败 / 已拒绝 / 状态未知，触发不等于成交；列表接口支持按交易所 / 交易对 / 状态过滤与分页，`reconcile` 只读反查交易所委托做 best-effort 对账，查不到或网络失败保持原状态、不臆造成交。
条件单在线改单、成交明细手续费 / 盈亏聚合、实时成交回报推送、超时自动撤单 / 补单、OKX/Gate 触发单字段适配、全仓组合保证金未建模。

图表终端右侧「AI」页可保存模型 Base URL / 模型名 / API Key（写入本机 `ai_config.json`，
密钥脱敏回显、不入库），并查看每次 AI 决策历史（`ai_decisions.jsonl`，最近 500 条）；
配置保存后图表分析、CSV 分析与实时 AI 决策都会复用，详见 [`docs/AI_CONFIG.md`](docs/AI_CONFIG.md)。

数据默认存于 `%APPDATA%\SET`（`cards/` 经验卡、`trades.jsonl` 交易日志、
`settings.json` 模式 / 确认级别 / 通知开关、`conditional_orders.json` 条件单记录、
`futures_idem.json` 幂等记录、`risk.json` 风控配置、`credentials.json` 加密凭据、
`logs/set.log` 滚动运行日志与 `ai_config.json` / `ai_decisions.jsonl` AI 配置与记录）；
也可用 `--data-dir` 或环境变量 `SET_DATA_DIR` 指定。前端资源已内嵌进单个 exe，
无需 Node/Python 或额外配置文件。
控制台提供：交易总览（胜率/累计 R/逐笔平仓）、经验卡增删改备注/归档/清空、
手动下单记录、模式与实盘确认级别设置。

### 桌面即用性与打包边界

- **前端资源**：Web 控制台静态文件由 `rust-embed` 编译进 Rust 二进制；Tauri 配置的
  `frontendDist` 指向 `../set-web/static`。运行时不需要 `npm install`、打包器或单独拷贝 HTML/JS/CSS；
  Node 仅用于本地 `node --check` 与 `node --test` 门禁，不参与桌面程序运行。
- **窗口与单实例**：Tauri 主窗口标题为「SET 控制台」，启动后在本地 `127.0.0.1` 拉起 axum 服务；
  `tauri-plugin-single-instance` 保证重复启动时聚焦已有窗口，不新开进程或端口。
- **默认安全状态**：仓库和安装包不内置任何交易所 API Key / Secret / Passphrase。
  首次启动凭据库为空，交易开关默认关闭；未配置密钥时行情与本地模拟可使用，账户私有查询、撤单、
  改单和条件单交易保持只读或禁用，并在界面给出明确提示。
- **降级与失败反馈**：未支持的交易所、订单类型、网络错误、鉴权失败或交易拒绝由后端返回明确状态；
  前端只展示后端原因并禁用对应操作，不会把未确认请求标记为成交或成功。
- **数据与日志目录**：配置、凭据、风控、幂等和历史记录写入上述数据目录；结构化运行日志写入
  数据目录 `logs/set.log`，按 1 MiB 当前文件轮转并保留 5 份备份。日志记录启动/退出、配置加载、
  API 请求、账户状态、订单与条件单状态、风控拒绝原因、错误与降级；`api_key`、`api_secret`、
  `passphrase`、token、password、私钥、签名等字段统一脱敏，明文密钥不写入日志。日志写入失败只走
  stderr 兜底，不阻断主交易流程；托盘后台运行时的日志收集可见性需 Windows 实机确认。
- **打包范围**：Tauri/CLI 发布产物只包含 Rust 二进制、内嵌前端资源、图标、README 与环境模板；
  `set-rs/scripts/smoke.py` 只是可选本地开发冒烟脚本，不进入安装包，也不作为运行依赖。

> 本地 Paper 手动单只写入模拟日志，**不会真实下单**；合约真实限价单属于手动提交，需凭据交易开关、二次确认与风控同时通过。AI 决策不自动调用交易所私有下单接口。

### 统一信号、Paper 闭环与真实订单边界

- **统一信号契约**：`set-engine/src/signal.rs` 的 `Signal` 汇总 EMA / 规则脚本 / AI 三类来源，字段含交易所短码、交易对、方向、入场/止损/止盈、数量建议、置信度、生成时间、有效期、来源、模型与理由；与旧 `StrategySignal` 双向转换，既有策略 trait 与回测口径不变。
- **风控复用**：信号自身的有效期、重复、数量 / 价位合法性在引擎层拒绝；限额、熔断、持仓 / 日亏、价格偏离、快照可用性等业务风控全部复用 `set-broker` 的 `RiskManager` / `RiskGate` / `RiskReason`，不另起一套限额逻辑。拒绝携带结构化类别与可读消息，写入引擎状态并经 `/api/live/status` 返回前端；快照不可用时保守拒绝，不按零敞口放行。
- **Paper 自动闭环**：信号 → 风控闸 → PaperBroker 挂单 → K 线撮合 → 持仓 → 平仓 → 净 R / 盈亏统计，全部在本地模拟完成；真实订单不写入本地 journal / PaperBroker。
- **真实合约仅草稿映射**：`set-exchange/src/draft.rs` 的 `OrderDraft` 把信号映射为**不触网**的订单草稿（方向、数量、价格、减仓标记、客户端单号、信号元数据）；能力枚举按 Binance / Gate / OKX 标注下单、撤单、改单（原生 / 撤旧 + 下新 / 不支持）、触发单与单号反查；未适配交易所后端一律返回不可交易。真实下单仍必须走 Web 手动 handler 的凭据开关、二次确认、风控与幂等路径，信号层不能绕过签名、风控、二次确认、撤单 / 提币 / 高频刷单限制。
- **AI 边界**：AI 信号只注入本地引擎 PaperBroker；实时会话代码不持有、也不调用真实交易客户端。AI 输入仅使用历史 K 线与经验卡，不含真实账户权益 / 持仓；模型调用是可插拔来源，不硬编码进撮合层。

### 风控配置（Rust 后端强制）

风控判断在 Rust `set-broker` 内完成；前端只展示限额、熔断状态和下单预览提示，不替代后端放行决策。
配置通过 `GET /api/risk` 读取、`POST /api/risk` 更新，并持久化到数据目录的 `risk.json`；文件缺失时使用保守默认值。

| 配置项 | 口径 | 默认值 |
|---|---|---|
| `max_order_notional` | 单笔订单名义价值上限（数量 × 价格） | 10,000 |
| `max_position_notional` | 累计持仓名义价值上限；当前按现有持仓名义 + 本笔新增名义的毛额口径，未做净持仓 / 对冲轧差 | 50,000 |
| `max_daily_loss` | 当日最大已实现亏损；当日已实现盈亏达到或低于该亏损阈值时禁止新开仓（正数阈值） | 1,000 |
| `max_leverage` | 杠杆上限；`<= 0` 表示不校验杠杆 | 0（关闭） |
| `max_price_deviation_bps` | 委托价相对参考价的最大偏离 bps；`<= 0` 表示不校验 | 0（关闭） |
| `max_slippage_bps` | 请求滑点上限 bps；`<= 0` 表示不校验 | 0（关闭） |

精度、最小名义与重复委托窗口不属于 `RiskLimits` 持久化字段：

- **输入合法性 / 最小名义**：broker 校验数量与价位有限、为正；`min_notional > 0` 时，`数量 × 价格` 不得低于最小名义。交易所粒度的 `tickSize`、`stepSize`、最小 / 最大数量和交易所最小名义，由交易所适配层按联网规则校验。
- **重复下单保护**：每笔提交生成或复用 `client_order_id`；后端幂等记录对成功 / 失败委托保留 24 小时，`InFlight` 未知回执保留 7 天。窗口内的 `InFlight` 记录先按单号反查对账，不盲目重发；前端提交锁用于防止双击或并发重复点击。
- **价格偏离**：仅在委托价与参考价均为有限正数时计算；超过 `max_price_deviation_bps` 才拒绝。滑点请求值为非有限数时直接视为非法，超过 `max_slippage_bps` 才拒绝。

默认安全策略：

- 数值限额默认开启；一键熔断默认关闭。杠杆、价格偏离和滑点校验默认关闭，属于可选收紧项；实盘前应结合账户规模、品种波动率和交易所规则校准。
- 持仓或当日盈亏快照因网络、鉴权或读取失败不可用时，若对应限额已开启，后端保守阻止下单；未知状态不得按零持仓、零亏损放行。
- 风控配置通过应用界面、`GET /api/risk` / `POST /api/risk` 或数据目录 `risk.json` 管理；这些限额不从 `.env` 环境变量读取。

其他运行口径：

- `kill_switch`：一键熔断，开启后拦截所有新开仓；限额开关关闭时数值限额可跳过，但熔断始终生效。
- `/api/risk` 当前表单 / 请求暴露单笔名义、持仓名义、日亏限额、限额开关和熔断；杠杆、价格偏离、滑点上限属于 Rust 统一风控模型字段，可在后端配置模型中扩展。
- 重复委托单号的幂等记录与反查属于订单状态 / 对账职责；纯下单前限额、输入合法性和快照可用性由风控层输出允许、拒绝或警告决策。

### 环境变量与配置模板

`.env.example` 仅记录可选环境变量；交易所凭据优先在应用界面保存到本机加密凭据库，
`.env` 已被忽略，不会入库。常用变量：

- `SET_DATA_DIR`：运行期数据目录（持仓/委托/成交/经验卡/设置/风控/幂等记录/AI 配置与历史）。
- `SET_LLM_BASE` / `SET_LLM_MODEL` / `AI_API_KEY`（或 `CC_KEY`）：OpenAI 兼容 LLM。
- 各交易所 `*_API_KEY` / `*_API_SECRET` / `*_API_BASE`：可选环境变量；真实私有查询或下单仍需在界面
  保存凭据并显式开启交易开关，建议使用最小权限、禁止提币的 Key。当前合约私有链路覆盖 Binance、Gate、OKX。

### 专业图表终端 `/terminal`

控制台顶栏「图表终端」进入（或直接访问 `/terminal`）。基于本地 vendored 的
TradingView lightweight-charts，提供 K 线/成交量、MA/EMA/BOLL 与 MACD/RSI/KDJ 副图、
多周期与十字光标、画线工具（水平线/趋势线/矩形/斐波那契/文字，本地持久化）、
入场/止损/止盈订单线拖拽改价与实时风险估算、下单确认弹窗（一键下单默认关闭）。
行情优先走公共接口 `GET /api/market/klines`，失败时回退明确标注的本地模拟数据；
持仓/委托/成交读实时会话状态；断线指数退避重连；风控拦截、撤单成败、条件单成交/撤单失败/状态未知等
后端事件经通知出口推送 toast，授权后再发浏览器系统通知；手动下单带前端提交锁与 `client_order_id` 幂等去重。截图见 `docs/screenshots/terminal-*.png`。
信号口径（仅收盘 K 线触发、下根开盘成交、同根双触保守按止损）见
[`docs/SIGNAL_SEMANTICS.md`](docs/SIGNAL_SEMANTICS.md)；
交易所私有能力与离线缺口见 [`docs/EXCHANGE_GAP.md`](docs/EXCHANGE_GAP.md)；
托盘后台/重连/告警与可靠性边界见 [`docs/BACKGROUND_TRAY.md`](docs/BACKGROUND_TRAY.md)；
Windows 打包（cargo/Tauri，非 PyInstaller）见 [`docs/PACKAGING_WINDOWS.md`](docs/PACKAGING_WINDOWS.md)。
公共行情与本地模拟为默认演示；合约账户查询、手动限价下单/撤单依赖已配置凭据、交易开关与风控放行。真实成交回填、私有实时成交流、AI 自动下单和 MT5 桥接仍未实现。

本地门禁：`cargo fmt --check`、`cargo test --workspace`、`node --test crates/set-web/tests/*.test.js`、
`cargo clippy --workspace --all-targets`；Tauri 桌面壳另用 `cargo check --features desktop -p set-desktop`
校验编译与静态资源嵌入。

## 构建与测试（Windows）

```powershell
# 安装 Rust（如未安装）：https://rustup.rs ，或
winget install Rustlang.Rustup

cd set-rs
cargo test --workspace
cargo build --release
```

### 桌面壳（Tauri 2，可选 feature）

前端为 rust-embed 内嵌静态文件，**无需 npm / 前端构建链**；Windows 10/11 一般预装
WebView2 运行时。

```powershell
cd set-rs
cargo check --features desktop -p set-desktop
cargo build --release -p set-desktop --features desktop
# 安装包（NSIS / MSI）：target\release\bundle\nsis\*.exe、target\release\bundle\msi\*.msi
```

安装包当前**未做代码签名**，首次运行 Windows SmartScreen 会提示「未知发布者」，杀软也可能误报；
正式分发需购买代码签名证书并在 CI 配置签名（见 `docs/PACKAGING_WINDOWS.md`）。托盘后台、
通知与可靠性边界见 `docs/BACKGROUND_TRAY.md`。

## 工作区结构

| Crate | 职责 |
|---|---|
| `set-core` | 配置、周期、EMA/ATR、K 线与领域模型 |
| `set-broker` | PaperBroker、订单状态机、账户、风控、对账 |
| `set-data` | CSV/K 线数据读取、行情归一化与数据模型 |
| `set-exchange` | 公共行情与私有签名适配、交易所 trait、信号订单草稿与能力枚举 |
| `set-decision` | 决策引擎、LLM 客户端、经验卡、标签 |
| `set-engine` | 回测与实时模拟盘会话、指标推进、持仓快照与统一信号契约 |
| `set-web` | 本地 axum 服务、API、内嵌静态前端与持久化状态 |
| `set-cli` | 命令行/服务入口与自检 |
| `set-desktop` | Tauri 2 桌面壳、单实例、托盘与本地窗口集成 |

## Rust-only 原则

- 当前发布链路只维护上述 Rust workspace；旧 Python 架构目录与依赖清单已从工作区移除，不参与构建、测试、依赖安装或打包。
- 行为校验以 Rust 单测、Node 前端纯函数测试、`cargo check --features desktop` 和 CI 产物为准。
- 实盘/下单能力默认关闭；密钥本地加密、禁提币、IP 白名单、限额与熔断为实盘前必须核对的安全项。
