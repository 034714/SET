# 架构说明

> **现状提示**：本文描述旧 Python 版（`sim/`、`web/`、`microstructure/` 等）的分层与决策流程，作为历史设计保留。当前 Rust 重写的分层与 crate 职责以根目录 [README.md](../README.md) 为准；旧版代码与本文件一并追溯，未随 Rust 迁移。

## 1. 分层总览

```
┌──────────────────────────────────────────────────────────────┐
│ 前端 web/static（原生 HTML/CSS/JS + lightweight-charts）       │
├──────────────────────────────────────────────────────────────┤
│ Web 服务层 web/server.py（FastAPI，127.0.0.1:8777）             │
│   web/live.py        行情轮询 + AI 决策线程 + SSE + 配置/落盘    │
│   web/binance_feed.py / binance_spot.py  币安合约/现货行情       │
│   web/mt5_feed.py / tradingview_feed.py  MT5 / TradingView      │
│   web/orderflow.py / heat.py            订单流 / 热力图辅助      │
├──────────────────────────────────────────────────────────────┤
│ 决策与回测核心 sim/                                            │
│   engine.py        EpisodeRunner：开局/换区间/跳过/出场状态机   │
│   ai_decider.py    plan/decide 两阶段 + 重试打回 + 流式钩子     │
│   prompt.py        提示词拼装（最新行情放最后）                  │
│   llm.py           OpenAI 兼容调用、JSON 提取、密钥读取/脱敏      │
│   cards.py         经验卡抽取/检索/压缩/归档                     │
│   labels.py        三重障碍客观标签                             │
│   data.py          parquet/回放、ATR/EMA、防未来函数            │
│   config.py        全部默认参数与路径（改规则先看这里）           │
├──────────────────────────────────────────────────────────────┤
│ 市场微观结构 microstructure/（盘口、成交流、回放、存储、期权）    │
│ 回放器 viz/（serve.py + replay.html）                           │
│ 知识资产 knowledge/（seed 人设规则 + cards 经验卡）              │
└──────────────────────────────────────────────────────────────┘
```

## 2. 一局的生命周期（回测与实盘共用引擎）

1. **开局 plan**：AI 基于最近 200 根 M15 + 已收盘 H1，给出市场周期、支撑/阻力、可选 skip。
2. 程序按 `ATR_MULT` 画上下区间带。
3. 价格触带后，**每根 K 线收盘** AI 选择 hold/place_stop/place_limit/cancel/modify/close；每根收盘只调用一次（含重试）。
4. 一局最多 `MAX_BARS=80` 根；价格远离区间且无单无仓时可换区间（最多 3 次）。
5. 结局：止盈/止损/超时/未成交/多次换区间或跳过；记录 R 值与客观标签。

关键规则：TP1 盈亏比锁定 1.0–1.5、TP1 最小点距、半仓止盈后剩余仓位扛原止损到 TP2、同根 K 线同时触止损止盈用 tick 判先后。详见 `sim/config.py` 与 `README.md`。

## 3. 数据流与防未来函数

- H1 只使用 `close_time <= 当前 M15 收盘时间` 的已收盘 K 线；实盘通过 `sim.data.H1_PROVIDER` 钩子取实时数据。
- 经验卡按周期分文件存储，决策时排除与当前局时间重叠的卡；回测与实盘共用同一卡库。
- 行情辅助（订单流、期权、热力图）只提供数字与中性描述，取不到自动跳过，不阻断主决策。

## 4. 当前能力边界（重要）

- **没有真实下单/撤单/持仓/余额接口**：全仓无 HMAC 签名与私有交易端点；成交按收盘 K 线（可选 tick）模拟。
- 行情源为币安现货/合约公开接口、MT5、TradingView，各自实现，**没有统一交易所抽象层，也未使用 ccxt**。
- 配置中仍有 Windows 本地数据路径默认值；`sim/config.py` 存在模块级可变全局（`set_timeframe`），并发回测/实盘时需注意隔离。
- 密钥通过环境变量或网页设置保存为本地 JSON（`.model_cfg.json`），当前为明文存储，后续应做本地加密。

## 5. 计划中的扩展点（P1/P2）

为支持多交易所与自动化交易，建议新增独立的 `broker/`（或 `execution/`）包，与现有行情/决策解耦：

- `MarketDataProvider`：统一 K 线、深度、成交、资金费率、合约规格；各交易所适配器实现。
- `Broker` / `ExecutionBroker`：下单、撤单、改单、持仓、余额、成交回报；先实现 `PaperBroker`（本地撮合记账），再实现 `CcxtBroker`。
- `Portfolio`：账户、持仓、盈亏、手续费/滑点/资金费记账，重启恢复。
- `RiskManager`：单笔/单日限额、最大持仓、止损、熔断与一键 Kill Switch。
- `ExchangeRegistry`：交易所清单、符号映射、精度/最小下单量、限速与错误重试。

> 设计原则：**回测、模拟盘、实盘共用同一套决策与风控接口**；实盘默认关闭、需显式开启并二次确认。
