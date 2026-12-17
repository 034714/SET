# Self-Evolving Trader（SET）

专业交易终端的 Rust 重写版本。默认只读 / 模拟运行；真实下单需要在凭据中显式开启交易开关并通过风控确认。项目仅用于学习与研究，不构成投资建议。

## 当前能力

- 合约账户只读：余额、持仓、挂单、成交记录查询。
- 限价下单与撤单；条件单（止损 / 止盈触发）与改单 saga；对账恢复与本地修正审计。
- 本地模拟撮合：手续费、滑点、点差与资金费配置；风控限额（单笔 / 单日 / 持仓敞口）。
- Web 控制台（axum + rust-embed 静态前端）；Tauri 2 原生桌面壳（Windows WebView2）。
- 回测 CLI：CSV K 线逐根回测与行情抓取。

## 架构

Rust workspace 位于 `set-rs/`，各 crate 职责：

| crate | 职责 |
|---|---|
| `set-core` | 领域模型、配置、精度与常量（仅标准库） |
| `set-data` | K 线数据源、CSV 读取与指标 |
| `set-exchange` | 交易所行情与合约交易适配（Binance / Gate / OKX / Bybit 等） |
| `set-broker` | 模拟券商、订单状态机、成本与风控记账 |
| `set-engine` | 回测引擎与策略执行 |
| `set-decision` | 决策 / 提示词相关抽象 |
| `set-web` | axum Web API、内嵌静态前端、对账与持久化 |
| `set-cli` | 命令行入口（serve / backtest / fetch / data） |
| `set-desktop` | Tauri 2 桌面壳：后台拉起本地 axum 服务，原生窗口加载 |

前端为原生 HTML / CSS / JavaScript（无框架）；桌面壳是 Tauri 2 + WebView2，**不使用 egui / iced / slint**。`set-desktop` 默认不启用 Tauri feature，需 `--features desktop` 构建。

## 快速开始

前置：Rust 工具链（stable）、Node.js 22（前端测试用）；桌面打包另需 Tauri CLI 与平台 WebView2 依赖。

```bash
cd set-rs

# 运行全部 Rust 测试（离线）
cargo test --offline --workspace

# 启动本地 Web 控制台（默认 127.0.0.1:8777）
cargo run -p set-cli -- serve
# 可选参数：--port 8777 --data-dir DIR --no-open

# 回测（CSV K 线）
cargo run -p set-cli -- backtest <csv> [--qty 0.1] [--fast 9] [--slow 21]

# 桌面壳开发（需先安装 tauri-cli：cargo install tauri-cli --version "^2.0" --locked）
cargo check --features desktop -p set-desktop
cd crates/set-desktop && cargo tauri dev
```

前端纯函数测试与语法检查：

```bash
node --check crates/set-web/static/*.js
node --test crates/set-web/tests/*.test.js
```

## 配置与密钥安全

数据目录优先级：`SET_DATA_DIR` 环境变量 > Windows `%APPDATA%/SET` > `~/.set` > 本地 `set_data`（CLI 兜底；Web 库兜底为 `.set`）。

- 交易所凭据以 `credentials.json` 加密存储，主密钥为 `master.key`；接口只返回掩码，不明文回显。
- `settings.json`、各类 `*.jsonl` 运行记录、`.env*`、`*.key` 均已被 `.gitignore` 忽略。
- 运行日志、决策记录（`ai_decisions.jsonl`、`trades.jsonl`）与对账审计（`reconcile_audit.jsonl`）同样写入上述数据目录，不进入版本库。
- **不要提交 API Key、密钥或本机运行日志**；凭据只授予「读取 + 交易」权限，关闭提币。

## 交易所支持状态

| 交易所 | 行情 | 合约交易 | 备注 |
|---|---|---|---|
| Binance USD-M 永续 | 已接入 | 账户 / 持仓 / 挂单 / 成交 / 限价下单 / 撤单 / 条件单 | 主适配对象 |
| Gate 合约 | 部分 | 账户与下单等部分接口；条件单字段待联网核对 | 以 `set-exchange` 实现为准 |
| OKX 合约 | 部分 | 部分交易接口；原生改单已适配；条件单字段待联网核对 | 以 `set-exchange` 实现为准 |
| Bybit / 其他现货 | 公开行情只读 | 未接入合约交易 | 扩展以代码与路由为准 |

未联网核对的接口一律视为部分支持；本地离线测试不覆盖真实交易所签名、限速与业务报错口径。

## 测试、打包与 CI

- 门禁：`cargo fmt --all -- --check`、`cargo test --offline --workspace`、`cargo clippy --offline --workspace --all-targets`、前端 `node --check` 与 `node --test`。
- `.github/workflows/ci.yml`：测试、Clippy（告警不阻断）与 Windows / Linux CLI 构建 artifact。
- `.github/workflows/tauri.yml`：Tauri Windows NSIS `.exe` 与 MSI `.msi`，作为 Actions artifact 上传。
- `.github/workflows/release.yml`：仅 `v*` tag 推送时创建 GitHub Release 并附带 CLI 与桌面安装包；手动 `workflow_dispatch` 只产出 artifact，不创建 Release。
- **Python 历史文件边界**：根目录 `sim/`、`web/`、`microstructure/`、`tools/`、`viz/`、旧 `tests/`、`pyproject.toml` 与 `requirements*.txt` 仅供追溯；Tauri/CLI bundle 不复制这些脚本、旧依赖或旧策略文件，运行时也不调用 Python。
- **Artifact 与 Release 的区别**：artifact 是工作流临时产物，供下载调试；Release 是 tag 对应的正式版本页面。

## 下载与安装

正式版本在 [GitHub Releases](https://github.com/034714/SET/releases) 发布：

- Windows 桌面安装包：`SET_<版本>_x64-setup.exe`（NSIS，当前用户安装）与 `SET_<版本>_x64_en-US.msi`；首次运行需 WebView2（安装器可自动引导下载）。
- Windows 免安装 CLI：`SET-windows-x86_64.zip`（解压后运行 `SET.exe`）。
- Linux CLI：`SET-linux-x86_64.tar.gz`。

未发布 tag 时，可在 [Actions](https://github.com/034714/SET/actions) 对应工作流的 artifact 中下载构建产物（非正式 Release）。桌面端首次启动会在数据目录生成配置；凭据加密存储，请勿提交。

## 免责声明

本项目仅用于编程学习、策略研究与模拟交易，不提供任何收益承诺，不构成投资建议、经纪服务或交易指令。加密货币及衍生品交易风险极高，可能导致本金全部损失；真实交易的盈亏与后果由使用者自行承担。默认 `allow_trading = false`（只读），开启真实交易前请确认合规性与自身风险承受能力。许可证见 [LICENSE](LICENSE)。

## 历史版本

旧 Python 模拟器（`sim/`、`microstructure/`、`web/`、`viz/`、`knowledge/`、`episodes/` 等）的说明归档于 [docs/legacy-python/README.md](docs/legacy-python/README.md)，仅供追溯，不再代表当前实现。
