# 行情源与本地桥接边界

本轮目标是让合约 PaperBroker 在**离线本机环境**完成 K 线回放、挂单、持仓、成交、平仓与净 R 统计。外部行情源只做最小评估和占位，未接入非官方抓取，也未新增必须联网的 SDK。

## 1. 离线模拟 K 线（当前默认链路）

- 实现位置：`crates/set-web/src/sim.rs`。
- 形态：后端按交易对、周期生成确定性 OHLCV；同一输入可复现，不依赖网络、交易所账号或第三方包。
- 使用链路：
  - `GET /api/market/klines?exchange=local` 返回 `source: "sim"` 的离线 K 线；
  - `POST /api/live/start` 使用 `exchange=local` 时，`LiveManager` 启动 `LiveMarket::Sim`，后台逐根喂给 `LiveEngine` 与 `PaperBroker`。
- 限制：模拟价格用于策略撮合、风控和界面闭环验证，不代表真实合约流动性、盘口、资金费率或滑点。

## 2. CoinGlass

### 可行性

- REST 可作为合约辅助行情/指标源：K 线、资金费率、持仓量、多空比、爆仓等公开页面或端点。
- 鉴权：可选 API Key，请求头为 `CG-API-KEY`；Key 绑定套餐。WebSocket 通常需要较高套餐，当前 workspace 未引入 WS crate。
- 本轮未接入：避免硬编码绕过付费接口；只保留后续接入位置和限制说明。

### 参考文档

- Overview: <https://docs.coinglass.com/reference/getting-started-with-your-api>
- Authentication: <https://docs.coinglass.com/reference/authentication>
- Endpoint Overview: <https://docs.coinglass.com/reference/endpoint-overview>
- Pair Price OHLC History: <https://docs.coinglass.com/reference/price-ohlc-history>
- Funding Rate History: <https://docs.coinglass.com/v4.0-zh/reference/fr-ohlc-histroy>

### 依赖与离线限制

- REST 可复用 workspace 已有 `reqwest` / `serde_json`，无需新增 HTTP SDK。
- 若后续使用 WebSocket，需单独评估 WS crate、重连、限流和套餐授权。
- 离线环境不可用；无 Key 时只能接入公开端点，付费指标不得绕过鉴权。

## 3. TradingView

### 可行性

- 官方 Advanced Charts 组件本身不提供市场数据；需要自行实现 Datafeed API 或 UDF 适配器。
- 当前前端是自定义 Canvas / lightweight-charts 渲染，保留 `Bar` 到 datafeed 的映射抽象即可。
- 非官方 Rust/Python WebSocket 库依赖 guest token、session cookie 或私有协议，协议不稳定且存在 ToS 风险，不作为核心交易链路。

### 参考文档

- Connecting Data: <http://www.shturl.cc/c8acb9440bd5d3830c8fffe2369d7d52>
- Datafeed API: <http://www.shturl.cc/570b52fd00d35001d367838611efd421>
- UDF Adapter: <http://www.shturl.cc/947a9ad963aa999ef3abfd23ceb4e0e2>

### 依赖与离线限制

- 不新增 TradingView 私有协议依赖；离线图表只使用本地 `Bar`。
- 后续若接入官方 Datafeed，行情数据仍需来自已授权的本地后端或公开源。

## 4. MT5 本地桥接

### 可行性

- Rust 侧不能直连经纪商服务器；MT5 只能通过本机 Windows 终端和本地桥接访问。
- 可选桥接：
  1. 官方 Windows Python `MetaTrader5` 包；
  2. MQL5 EA + 本地 socket / 命名管道；
  3. 第三方本地桥接封装。
- 当前后端状态路由 `GET /api/sources/mt5/status` 固定返回 `connected: false`；前端未接通前不显示“已连接”或“可下单”。

### 参考文档

- MT5 Python 集成说明: <https://www.metatrader5.com/zh/releasenotes/terminal/2085>
- 第三方 Python 封装: <https://pypi.org/project/mt5py/>
- 第三方 Rust 桥接: <https://crates.io/crates/mt5-bridge/0.4.0>
- 本地契约与待实现清单: `docs/MT5_BRIDGE.md`

### 安全、许可证与离线限制

- 账号、服务器、密码只在本机桥接进程内加密保存；Web 日志不写明文凭据。
- 桥接进程只监听本机回环地址，不暴露公网。
- 打包前必须核对 Python 包、MQL5 代码或第三方 Rust crate 的许可证；当前 workspace 未随程序打包 MT5 桥接。
- MT5 终端、桥接进程和 SET 必须运行在同一台 Windows 机器；离线时无法连接远端经纪商账户。

## 5. 交易所公共行情与合约私有接口

- 现货业务页面、路由与旧现货私有交易客户端已移除；前端账户面板只保留合约视图。
- 公共行情客户端（Binance / Bybit / OKX / Gate / HTX）仍保留只读 K 线与最新价能力；`PrivateConfig`、编码与错误映射被合约适配器复用。
- 合约私有链路使用 Binance / Gate / OKX 合约客户端；Bybit、HTX 尚无合约私有实现。
- 公共行情失败必须归因到网络超时、符号不存在、权限不足或客户端未适配；前端显示后端错误，不静默渲染空表。离线模拟回退会明确标注为模拟数据。
