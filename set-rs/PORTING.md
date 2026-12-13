# Rust 迁移映射与顺序

## 迁移顺序（绞杀者模式）

1. **set-core**：配置、周期、指标、领域模型（本次提交）。
2. **set-data**：parquet/tick 读取、回放、SQLite；用 Python `sim.data` 输出做 golden 对比。
3. **set-exchange**：先定义 `MarketDataProvider` trait，再实现币安现货；ccxt-Rust 成熟度不足时可先用 reqwest 直连公开接口。
4. **set-broker**：PaperBroker（K 线/tick 撮合、手续费/滑点/资金费、订单状态机）、账户与风控。
5. **set-decision**：LLM 客户端（reqwest + serde_json）、prompt、经验卡、labels、EpisodeRunner；与 Python 逐局对比 R 值与动作序列。
6. **set-gui / set-cli**：最后做界面与打包；GUI 框架在核心稳定后选型。

## 关键口径（容易踩坑）

- **EMA/ATR 是 pandas `ewm(adjust=False, min_periods=n)`**：首个有效值在下标 `n-1`，EMA 该值等于序列首值；ATR 的 TR 首根为 `high-low`。不是经典 SMA 种子的 Wilder 平滑。
- **周期标签**：初始默认 `M15/H1`；`set_timeframe` 之后变为区间 ID（`15m`/`1h`）。Rust 用 `Timeframe` 值对象替代模块级可变全局。
- **防未来函数**：H1 只取 `close_time <= 当前 M15 收盘时间` 的已收盘 K 线。
- **成本单位**：`SPREAD_BPS/SLIPPAGE_BPS/COMMISSION_BPS` 为 bp（1bp=0.01%），默认 0。
- **同根 K 线同时触止损止盈**：用 tick 判定先后（`USE_TICK_FOR_SAME_BAR`）；无 tick 时回退 K 线规则。
- **经验卡**：按五周期分文件、盈利/亏损两侧各最多 30 张、45 张触发压缩；时间重叠排除逻辑需保持一致。

## 计划引入的依赖（按模块，按需开启）

- 序列化：`serde`、`serde_json`
- 异步/网络：`tokio`、`reqwest`（rustls，避免 OpenSSL 依赖）
- 数据：`polars` 或 `arrow`+`parquet`、`rusqlite`（bundled）
- 交易所：`ccxt`（REST）/ `ccxt-pro`（WebSocket）；注意默认全交易所编译很重，需用 feature 裁剪；社区 `ccxt-rust` 覆盖有限。
- GUI：`egui`/`iced`/`slint`，或 `tauri`（Rust 后端 + 复用现有 Web 图表）。
- 打包：`cargo build --release` 生成单 exe；数据/配置目录放在 exe 同级或 `%APPDATA%`。

## 风险与对策

- **ccxt-Rust 较新、编译重、交易所覆盖不全**：现货公开行情可先用 reqwest 直连；私有交易与多交易所统一层待 ccxt-Rust 稳定或评估其他方案。
- **原生 GUI 图表成本高**：K 线/订单流/热力图可能需要自绘或嵌入 WebView；若追求美观与迭代速度，Tauri（Rust 后端 + 现有前端）是备选。
- **无法在当前云主机编译**：开发环境无 Rust 工具链且 crates.io 受限；提交的代码以标准库为主，需在 Windows 本地 `cargo test` 验证，报错按编译器信息修复。
- **实盘合规与安全**：仅在模拟盘与风控、对账、熔断、密钥加密齐备后，才考虑真实下单；默认关闭、显式开启、二次确认。
