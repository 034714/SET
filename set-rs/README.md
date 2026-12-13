# set-rs — SET 的 Rust 重写（进行中）

本目录是 Self-Evolving Trader 的 **Rust 全量重写**工作区。Python 版（仓库根目录的 `sim/`、`web/`、`microstructure/`）保留为**行为基准与参考实现**，在 Rust 各模块通过一致性测试前不删除。

> 状态：早期地基。当前仅 `set-core`（配置、周期、EMA/ATR、数据模型），**尚未接入行情、交易、AI 与界面**。本目录代码在无第三方依赖下编写；由于开发环境未安装 Rust 工具链，尚未在此编译，请以本地 `cargo test` 结果为准。

## 构建与测试（Windows）

```powershell
# 安装 Rust（如未安装）：https://rustup.rs ，或
winget install Rustlang.Rustup

cd set-rs
cargo test --workspace
cargo build --release
```

## 工作区结构（规划）

| Crate | 对应 Python | 职责 |
|---|---|---|
| `set-core` | `sim/config.py`、`sim/data.py` 指标、领域模型 | 配置、周期、EMA/ATR、K 线/周期类型 |
| `set-data` | `sim/data.py`、`microstructure/` | parquet/tick 回放、SQLite 存储、行情归一化 |
| `set-exchange` | `web/binance_*.py`、`mt5_feed.py` 等 | `MarketDataProvider`/交易所 trait、ccxt-Rust 适配 |
| `set-broker` | （新增，原项目无真实下单） | PaperBroker、订单状态机、账户、风控、对账 |
| `set-decision` | `sim/engine.py`、`ai_decider.py`、`prompt.py`、`llm.py`、`cards.py`、`labels.py` | 决策引擎、LLM 客户端、经验卡、标签 |
| `set-gui` | `web/static/` | 原生界面（框架待定：egui/iced/Slint/Tauri） |
| `set-cli` | `python -m web.server`、`sim.runner` | 命令行/服务入口 |

## 一致性原则

- 指标、周期、成本、阈值等默认值与 Python 一一对应；改动需同步更新两边并在 `PORTING.md` 记录。
- 每个模块迁移时，用相同输入对比 Python 输出（K 线、ATR/EMA、订单、R 值、标签、经验卡），通过后再切换。
- 实盘/下单能力为新增，默认关闭；密钥本地加密、禁提币、IP 白名单、限额与熔断为强制项。

详见 [PORTING.md](./PORTING.md)。
