# MT5（MetaTrader 5）接入方案

## 结论：不能像币安/Gate/火币那样直连

MetaTrader 5 **没有公开的 REST/HMAC 行情与下单接口**。它是 MetaQuotes 的封闭交易终端：

- 行情、账户、下单都必须通过正在运行并已登录的 **MT5 终端**获取；
- 官方自动化通道是 Windows 上的 **Python `MetaTrader5` 包**（仅 Windows，依赖本地终端），
  或在终端内运行的 **MQL5 EA / 脚本**；
- 交易对、合约规格、点值、最小手数、保证金、滑点与隔夜利息都由**具体券商**决定，
  与加密交易所的现货模型差异很大（MT5 多为 CFD/外汇/期货，含杠杆、保证金、库存费）。

因此 SET 不提供"填 API Key 直连 MT5"的假实现，而是通过一个**本地桥接进程**接入，
复用现有 `MarketData` / `PrivateTrading` trait 与风控、二次确认、快照持久化。

## 当前 Web 占位状态

`/api/sources/mt5/status` 在本机终端与桥接进程未接通前固定返回：`connected=false`、
`trading_enabled=false`、`reason=missing_local_terminal_or_bridge`。前端只能显示未连接与缺少终端/桥接，
不得展示"已连接"或"可下单"。

## 推荐架构

```
SET (Rust / Web / Tauri)
   │  HTTP (仅 127.0.0.1，本地随机端口 + 共享令牌)
   ▼
MT5 Bridge（Windows 上的 Python 进程，或 MQL5 EA + 本地 HTTP）
   │  MetaTrader5 Python API / MQL5
   ▼
MT5 终端（已登录、允许算法交易）→ 券商服务器
```

桥接进程与 SET 同机运行，**不暴露到公网**；SET 侧新增 `Mt5Market` / `Mt5Private`，
把桥接的 JSON 归一化为 `Bar`、`Balance`、`OrderReceipt`，即可接入实时模拟/回测与（显式开启的）手动下单。

## 建议的本地 HTTP 契约

所有接口只监听 `127.0.0.1`，请求头 `X-Bridge-Token: <随机令牌>`；
错误统一返回 `{"ok":false,"error":"..."}`。

| 方法 | 路径 | 说明 | 对应 trait |
|------|------|------|-----------|
| GET | `/v1/klines?symbol=BTCUSD&interval=5m&limit=200` | K 线，升序，`time` 为秒 | `MarketData::klines` |
| GET | `/v1/price?symbol=BTCUSD` | 最新价 | `MarketData::last_price` |
| GET | `/v1/account` | 余额/净值/保证金 | `PrivateTrading::account_balances` |
| POST | `/v1/order` | 限价/市价下单（`symbol,side,type,volume,price`） | `place_limit_order` |
| POST | `/v1/order/cancel` | 撤单（`order_id`） | `cancel_order` |

下单请求示例：

```json
{ "symbol": "BTCUSD", "side": "BUY", "type": "LIMIT", "volume": 0.01, "price": 60000.0 }
```

> MT5 的 `volume` 是**手数（lot）**，不是加密交易所的币数量；SET 上层需要按
> `symbol_info` 的 `volume_min/volume_step/contract_size` 做换算与校验，不能直接套用现货数量。

## 参考桥接（Python，Windows）

依赖：`pip install MetaTrader5 flask`（需先安装并登录 MT5 终端）。

```python
import os, secrets, flask, MetaTrader5 as mt5

app = flask.Flask(__name__)
TOKEN = os.environ.get("MT5_BRIDGE_TOKEN", secrets.token_hex(16))

def auth():
    return flask.request.headers.get("X-Bridge-Token") == TOKEN

@app.get("/v1/klines")
def klines():
    if not auth(): return flask.jsonify(ok=False, error="unauthorized"), 401
    sym = flask.request.args["symbol"]
    tf = {"1m": mt5.TIMEFRAME_M1, "5m": mt5.TIMEFRAME_M5, "15m": mt5.TIMEFRAME_M15,
          "30m": mt5.TIMEFRAME_M30, "1h": mt5.TIMEFRAME_H1, "4h": mt5.TIMEFRAME_H4,
          "1d": mt5.TIMEFRAME_D1}.get(flask.request.args.get("interval", "5m"))
    rates = mt5.copy_rates_from_pos(sym, tf, 0, int(flask.request.args.get("limit", 200)))
    # 每行: time, open, high, low, close, tick_volume, ...
    rows = [{"time": int(r[0]), "open": r[1], "high": r[2], "low": r[3],
              "close": r[4], "volume": r[5]} for r in rates]
    return flask.jsonify(ok=True, data=rows)

@app.post("/v1/order")
def place():
    if not auth(): return flask.jsonify(ok=False, error="unauthorized"), 401
    b = flask.request.get_json(force=True)
    req = {"action": mt5.TRADE_ACTION_PENDING, "symbol": b["symbol"],
           "volume": float(b["volume"]), "type": mt5.ORDER_TYPE_BUY_LIMIT
           if b["side"] == "BUY" else mt5.ORDER_TYPE_SELL_LIMIT,
           "price": float(b["price"]), "deviation": 20,
           "type_time": mt5.ORDER_TIME_GTC, "type_filling": mt5.ORDER_FILLING_RETURN}
    r = mt5.order_send(req)
    return flask.jsonify(ok=(r.retcode == mt5.TRADE_RETCODE_DONE),
                         order_id=r.order, retcode=r.retcode, comment=r.comment)

if __name__ == "__main__":
    assert mt5.initialize(), "无法连接 MT5 终端"
    app.run(host="127.0.0.1", port=8791)
```

## 安全与落地顺序

1. **先模拟盘**：MT5 终端登录券商模拟账户，桥接只开放行情与查询，不下单。
2. 下单必须沿用 SET 的 `allow_trading` 显式开关、风控限额、二次确认与订单快照；
   桥接令牌仅存本机，不写入日志/仓库。
3. 处理 MT5 特有语义：手数步进、合约规模、点值、保证金、滑点、持仓/挂单类型、
   隔夜费、交易时段与停牌；这些与加密现货的撮合假设不同，回测口径需单独校准。
4. 真实账户前做小额、限频、熔断与人工复核；不提供任何提币/转账能力。

## SET 侧待实现（下一步）

- `set-exchange/src/mt5.rs`：`Mt5Market`/`Mt5Private`，通过 `MT5_BRIDGE_URL`
  （默认 `http://127.0.0.1:8791`）与 `MT5_BRIDGE_TOKEN` 访问上述契约；
- `ExchangeId::Mt5` 与 `MarketSource` 工厂分支；
- 前端交易所下拉增加 `MT5（本地桥接）`，并在未检测到桥接时给出明确提示。

在桥接契约与券商规格确认前，不把 MT5 标记为"已支持真实交易"。
