# AI 模型配置与决策记录持久化

Rust 版（`set-rs`）的模型配置与每次 AI 决策都保存在**本机数据目录**，重启后自动复用，
不需要每次重新填写，也不依赖当前工作目录或外部配置文件。

## 1. 数据位置

数据目录解析顺序（见 `set-cli/src/main.rs::default_data_dir`）：

1. 环境变量 `SET_DATA_DIR`；
2. Windows：`%APPDATA%\SET`；
3. Linux/macOS：`~/.set`；
4. 兜底：当前目录下的 `set_data/`（仅在没有 `HOME`/`APPDATA` 时）。

AI 相关文件：

| 文件 | 内容 | 是否入库 |
|---|---|---|
| `ai_config.json` | `base_url`、`model`、`api_key`、`updated_at` | 否（`.gitignore` 已忽略） |
| `ai_decisions.jsonl` | 每行一条 AI 决策/分析记录（最近 500 条） | 否（`.gitignore` 已忽略） |

此外 `settings.json`（交易模式/确认级别）、`rules.json`、`trades.jsonl`、
`cards/`、`live/` 快照也都在同一数据目录。

> 单 exe 运行时，前端静态资源（含图表库、终端页面）通过 `rust-embed` 编译进二进制，
> 无需额外的 HTML/JS/Node/Python 环境；唯一的可写位置是上面的数据目录。

## 2. 配置模型（用过一次即保存）

在图表终端右侧 **「AI」标签页**填写：

- **接口地址 Base URL**：OpenAI 兼容服务，例如 `https://api.openai.com/v1`；
- **模型名 Model**：例如 `gpt-4o-mini`；
- **API Key**：密码框输入。留空保存时**不会覆盖**已有密钥。

保存后写入 `ai_config.json`。之后：

- 图表「用当前图表 K 线分析」；
- 旧控制台的 CSV「AI 分析」；
- 实时模拟会话的逐根 AI 决策；

都会优先使用这份本地配置；若未配置，则回退环境变量 `SET_LLM_BASE` /
`SET_LLM_MODEL` / `AI_API_KEY`（兼容 `CC_KEY`）。

读取配置的接口只返回**脱敏密钥**（如 `sk-****7890`），不返回明文。

## 3. 决策记录

每次成功解析的 AI 结果都会追加一条记录，字段包括：

- `ts` 时间戳、`source`（`chart` / `manual` / `live`）；
- `symbol`、`interval`、`model`；
- `action`、`side`、`entry`、`sl`、`tp1`、`tp2`、`reason`；
- `raw_excerpt`：原始返回的前 500 字符摘要。

终端「AI」页按时间倒序展示，可刷新、可清空（清空只删历史，不影响模型配置）。
历史在内存中保留最近 500 条，并以追加方式写入 `ai_decisions.jsonl`；
重启时从文件重新加载。

## 4. HTTP 接口

| 方法 | 路径 | 说明 |
|---|---|---|
| GET | `/api/ai/config` | 返回 base/model、是否有 key、脱敏 key、来源（`saved`/`env`/`none`） |
| POST | `/api/ai/config` | 保存配置；`api_key` 留空表示不修改 |
| GET | `/api/ai/history?limit=100` | 决策历史（最新在前，`limit` 1–500） |
| POST | `/api/ai/history/clear` | 清空历史文件 |
| POST | `/api/ai/analyze` | 提交当前图表 K 线（`bars` 数组）做分析并记录 |
| POST | `/api/ai/decide` | 旧控制台 CSV 路径分析（同样记录） |

## 5. 安全边界（重要）

- `ai_config.json` 目前是**明文存储**在本机用户目录，文件权限依赖操作系统用户目录保护；
  它已被 `.gitignore` 忽略，不会被提交到仓库。
- 后续可选项：使用操作系统密钥环（Windows Credential Manager / macOS Keychain /
  Linux Secret Service）或本机主密钥加密后再落盘。
- AI 仅产出分析与价位建议，**不会自动下单**；实时会话中的 AI 信号也只进入本地模拟撮合。
- 不要把包含密钥的 `ai_config.json` 复制到截图、日志、Issue 或聊天中。
