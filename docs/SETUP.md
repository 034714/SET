# 环境搭建与运行

> **现状提示**：以下 Python 环境、`python -m web.server` 与 `pytest` 步骤对应旧 Python 版，仅供追溯。当前 Rust 版本的构建命令、数据目录与测试门禁见根目录 [README.md](../README.md)。

本项目当前是「行情 + AI 决策 + 模拟成交 + 看盘」系统，**不会真实下单**。

## 1. 环境要求

- Python 3.10+（开发与验证使用 Python 3.12）
- Windows / macOS / Linux 均可运行 Web 看盘与回测；MT5 数据源仅支持 Windows 且需本机登录 MT5 终端。

## 2. 创建虚拟环境并安装依赖

```bash
# 进入项目根目录（含 requirements.txt 的目录）
python -m venv .venv

# Windows
.venv\Scripts\activate
# macOS / Linux
source .venv/bin/activate

python -m pip install -U pip
python -m pip install -r requirements.txt
```

如需使用 MT5、TradingView、ccxt 或打包，按需安装 `requirements-optional.txt` 中的可选项（默认注释，不会自动安装）。

> 想要可复现的精确版本，安装后执行 `python -m pip freeze > requirements-lock.txt`，并把锁文件纳入版本管理。

## 3. 配置环境变量（可选）

复制 `.env.example` 为 `.env` 并按需填写。`.env` 已被 `.gitignore` 忽略，**不要提交密钥**。

- `AI_API_KEY` / `CC_KEY`：OpenAI 兼容模型密钥；也可在网页「设置」中填写（写入 `web/.model_cfg.json`，同样不提交）。
- `BINANCE_API_BASE`：币安现货备用域名，默认使用官方公开数据域名，一般无需设置。
- `SET_M15_PATH` / `SET_H1_PATH` / `SET_TICK_DIR`：本地行情数据路径；不设置时使用 `sim/config.py` 中的 Windows 默认路径。
- `TRADER_REPLAY_SOURCE` / `TRADER_REPLAY_SYMBOL`：历史回放数据源与品种。
- `TRADER_SNAPSHOT_DB`：特征快照数据库位置。

未安装 `python-dotenv` 时，`.env` 不会被自动加载，可直接使用系统环境变量。

## 4. 启动看盘服务

```bash
python -m web.server
```

打开 <http://127.0.0.1:8777/> 。服务只绑定本机回环地址 `127.0.0.1`。

Windows 也可直接双击 `start_trader.bat`（会检查 Python 环境并启动）。

## 5. 回测与基准

```bash
# 假 AI 基准：不调用模型，用于验证引擎/规则改动是否改变行为
python -m sim.dummy_decider

# 批量回测（示例：6 局，种子从 1000 起，并行）
python -m sim.runner 6 1000 --parallel
```

回测依赖本地 M15/H1 parquet 数据（或通过回放导入币安原始 K 线）。数据缺失时相关模块会报错，属正常现象。

## 6. 运行测试

```bash
python -m pytest
```

## 7. 常见问题

- **端口 8777 被占用**：结束占用进程，或修改 `web/server.py` 中的 `PORT`。
- **提示找不到 parquet**：在 `.env` 中设置 `SET_M15_PATH` / `SET_H1_PATH`，或使用回放导入。
- **模型调用失败**：检查 base URL、model、key；密钥仅保存在本机，勿提交。
- **币安行情不通**：可尝试设置 `BINANCE_API_BASE` 为可用的官方现货域名；合约接口与现货相互独立。
- **MT5 不可用**：仅 Windows，需安装 `MetaTrader5` 包、打开并登录终端；可随时切回币安数据源。
