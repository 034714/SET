# Windows 打包与发布说明

当前主实现是 **Rust workspace**，前端（含图表终端）通过 `rust-embed` 编译进二进制，
因此**不需要** PyInstaller/Nuitka 这类 Python 打包工具。PyInstaller/Nuitka 仅适用于
仓库根目录保留的旧 Python 版（`sim/`、`web/`），不是当前发布路径。

## 前置依赖（Windows 本地构建 / 运行）

- **Rust 工具链**：通过 [rustup.rs](https://rustup.rs) 安装（`winget install Rustlang.Rustup`）。工作区离线测试依赖本机 Cargo registry 缓存；首次需联网拉取依赖，之后可 `--offline` 重复构建。仓库不随附第三方 crate 源码。
- **Node（仅检查 / 测试，非构建链）**：CI 用 Node 对 `crates/set-web/static/*.js` 与 HTML 内联脚本做 `node --check`，并运行 `node --test crates/set-web/tests/*.test.js`；桌面壳与 Web 服务二进制运行时**不调用 Node**，也没有 `npm install` / 前端打包步骤。
- **WebView2 运行时**：Tauri 桌面壳的界面由系统 WebView2（Chromium 内核）渲染，**它不是 Rust 编译产物的一部分**；Windows 10/11 一般预装 Evergreen Runtime。当前 `tauri.conf.json` 显式配置 `bundle.windows.webviewInstallMode = { type: "downloadBootstrapper", silent: true }`（即 Tauri 2 默认值）：安装时若检测不到 WebView2，会联网下载并静默运行微软引导程序，安装包体积小，但**安装过程需要联网**，Windows 7 支持不佳。可选模式（改 `webviewInstallMode.type`，需在 Windows 真机验证）：
  - `embedBootstrapper`：内嵌引导程序（约 +1.8 MB），仍需联网下载运行时，对 Win7 更友好；
  - `offlineInstaller`：内嵌完整离线安装器（约 +127 MB），安装无需联网；
  - `fixedRuntime`：内嵌固定版本运行时（约 +180 MB），需提供解压后的运行时目录 `path`；
  - `skip`：安装包不处理 WebView2，由用户/企业镜像自行预装。
  企业环境可通过组策略/统一镜像预装 WebView2；若窗口白屏或提示缺少运行时，先安装 [WebView2 Evergreen Runtime](https://developer.microsoft.com/en-us/microsoft-edge/webview2/)。具体版本与企业分发策略需真机确认。
- 前端静态资源（`static/`，含 `terminal.html`、`cond_orders_ui.js`、`trade_feedback_ui.js` 与 vendored 图表库）通过 `rust-embed` 编译进二进制，无需单独拷贝。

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

# 本地开发运行（调试用，产出未优化二进制；窗口内嵌本地 axum 服务）
cargo run -p set-desktop --features desktop

# 构建 NSIS 安装包与 MSI
cargo tauri build
```

- 桌面壳启动时在本地 `127.0.0.1` 拉起 axum 服务，实际端口由服务分配，启动 URL 打印到标准错误输出。
- `cargo check --features desktop -p set-desktop` 可先做编译校验，不必完整打包。

产物通常在：

- `target\release\bundle\nsis\SET_*_x64-setup.exe`（NSIS 安装包；当前配置 `installMode: "currentUser"`，按当前用户安装，通常无需管理员权限）
- `target\release\bundle\msi\SET_*_x64_en-US.msi`（MSI 安装包；默认按机器/系统策略安装，企业批量部署更常用）

> 安装包内**不含** WebView2 运行时本体（除非选择 `offlineInstaller`/`fixedRuntime`）；首次安装若缺运行时，按上面的 `downloadBootstrapper` 策略联网引导安装。

桌面壳在后台运行 axum 服务，关闭窗口最小化到托盘（见 `BACKGROUND_TRAY.md`）。

GitHub Actions（`.github/workflows/`）：

- `tauri.yml`：仅当 `set-desktop/`、`set-web/` 或该 workflow 本身变更，且 push 到 `main`/`feat/**`/`feature/**` 时，在 `windows-latest` 执行 `cargo check --features desktop` → `cargo tauri build`，上传 artifact **`SET-tauri-windows`**（NSIS `.exe` + MSI；`if-no-files-found: warn`，即没产出时只告警不失败）。
- `ci.yml`：ubuntu+windows 跑测试/格式/前端检查；其 `build-windows` 任务只构建 **set-cli**（`cargo build --release --workspace`），上传 artifact **`SET-windows-x86_64`**（`SET.exe` + README + `.env.example`），**不是** Tauri 安装包。
- `release.yml`：仅在推送 `v*` tag 时构建 set-cli 并发布 GitHub Release；普通 push 不会发布。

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

## 5. 常见问题排查（本地构建 / 运行）

- **端口被占用**：`set-cli serve` 可用 `--port` 指定端口（如 `set-cli.exe serve --port 9000 --no-open`）；桌面壳端口由本地服务分配，若启动失败先结束残留 SET 进程后重试。桌面壳如何固定端口当前未配置，需真机确认。
- **数据 / 配置目录**：解析顺序为 `SET_DATA_DIR` 环境变量 > Windows `%APPDATA%\SET` > `~/.set`。凭据 `credentials.json`、`master.key`、持仓 / 成交 / 风控 / 设置与幂等记录均在此目录；**不要**把该目录、`.env`、日志或 token 提交进仓库。
- **日志位置**：当前没有文件 logger，运行日志只输出到进程标准错误（stderr）；托盘后台运行时 stderr 的捕获方式受限，具体可见性需真机确认。
- **杀软误报 / SmartScreen**：安装包与 exe 当前未做代码签名，首次运行可能出现「未知发布者」提示或被杀软拦截；正式分发前需代码签名（见 §3）。
- **离线 registry 缺插件**：`tauri-plugin-notification` 在离线 registry 无缓存、未引入；原生 OS 通知暂走前端页面 Notification / toast 链路（见 `BACKGROUND_TRAY.md`），需联网补依赖后再接入。
- **交易所 / 订单类型不支持**：后端返回降级或不支持原因（如条件单仅 Binance、部分成交订单不支持在线改量），前端按后端提示展示并禁用对应操作，不会伪造请求成功。

## 6. 发布前检查

- `cargo test --workspace` 全绿；`python3 scripts/smoke.py` 通过；
- `cargo build --release` 无错误；
- 确认 `.env`、密钥、`*.jsonl`、`settings.json`、`set_data/` 未被打入或提交
  （`set-rs/.gitignore` 与根 `.gitignore` 已覆盖）；
- 版本号、README、`PROGRESS.md`、变更日志同步；
- 仅在确认仓库地址与分支后 push；**所有写入仅限 fork（origin `034714/SET`）的 `feat/rust-full-rewrite`**。父仓库 upstream（`rosemarycox5334-debug/Self-Evolving_Trader`）保持只读：不 push、不开 PR、不评论、不发布；`main` 与上游分叉时不强推，先汇报差异等待确认。
