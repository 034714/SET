# Windows 打包与发布说明

当前主实现是 **Rust workspace**，前端（含图表终端）通过 `rust-embed` 编译进二进制，
因此**不需要** PyInstaller/Nuitka 这类 Python 打包工具。PyInstaller/Nuitka 仅适用于
仓库根目录保留的旧 Python 版（`sim/`、`web/`），不是当前发布路径。

## 1. 命令行单 exe（set-cli）

在 Windows（或交叉编译环境）上：

```powershell
cd set-rs
cargo build --release
# 产物：target\release\set-cli.exe
```

- 静态资源（`static/`，含 `terminal.html` 与 vendored `lightweight-charts.js`）已内嵌，
  拷贝单个 `set-cli.exe` 即可运行，无需附带前端文件。
- 数据默认目录：`%APPDATA%\SET`（持仓/成交/经验卡/设置）；可用
  `SET_DATA_DIR=D:\set-data` 或 `--data-dir` 覆盖。
- 运行：

```powershell
set-cli.exe serve                 # 启动并自动打开浏览器（127.0.0.1:8777）
set-cli.exe serve --port 9000 --no-open
```

验证清单：

1. `set-cli.exe --help` 正常；
2. 启动后访问 `/` 与 `/terminal`，图表库离线可加载（无外网也能出图）；
3. 关闭控制台后数据仍在 `%APPDATA%\SET`；
4. 断网时图表回退明确标注的模拟数据，不崩溃。

## 2. 桌面壳（Tauri 2：窗口 + 托盘 + 单实例）

```powershell
# 一次性安装 Tauri CLI（cargo 安装；前端为 rust-embed 静态文件，无需 npm / 前端构建链；
# Windows 10/11 一般预装 WebView2 运行时）
cargo install --locked tauri-cli --version "^2"

# 构建 NSIS 安装包与 MSI
cargo tauri build
```

产物通常在：

- `target\release\bundle\nsis\SET_*_x64-setup.exe`
- `target\release\bundle\msi\SET_*_x64_en-US.msi`

桌面壳在后台运行 axum 服务，关闭窗口最小化到托盘（见 `BACKGROUND_TRAY.md`）。
GitHub Actions（`.github/workflows/`）已在 Windows runner 上执行 Tauri 构建并上传产物。

> 本阶段在 Linux 云环境无法产出/验证 Windows exe；上述命令需在 Windows 或
> 配置好的交叉编译环境执行。CI 成功可作为编译与打包链路的参考，但不能替代
> 真机安装、WebView2 与托盘行为验证。

## 3. 代码签名（发布前建议）

未签名的 exe/安装包会触发 SmartScreen 警告。正式分发前应：

- 购买代码签名证书（EV/标准），在 CI 中用密钥签名 NSIS/MSI 与 exe；
- Tauri 自动更新需要签名密钥（`cargo tauri signer generate`）与更新清单，
  参考 `tauri.conf.updater.example.json`；**私钥不得提交到仓库**。

## 4. 旧 Python 版（仅维护参考，非当前发布）

若仍需打包根目录 Python 版，可使用：

```powershell
pip install pyinstaller
pyinstaller --onefile --add-data "web;web" -n SET web\server.py
```

Nuitka 同理（`python -m nuitka --standalone --include-data-dir=web=web web/server.py`）。
但该路径不包含 Rust 重写的引擎、交易所与图表终端，**不建议作为发布版本**。

## 5. 发布前检查

- `cargo test --workspace` 全绿；`python3 scripts/smoke.py` 通过；
- `cargo build --release` 无错误；
- 确认 `.env`、密钥、`*.jsonl`、`settings.json`、`set_data/` 未被打入或提交
  （`set-rs/.gitignore` 与根 `.gitignore` 已覆盖）；
- 版本号、README、`PROGRESS.md`、变更日志同步；
- 仅在确认仓库地址与分支后 push；**不向 `034714/SET` 上游 push，除非明确授权**。
