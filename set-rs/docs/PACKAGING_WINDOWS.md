# Windows 打包与发布说明

当前发布实现是 **Rust workspace**，前端（含图表终端）通过 `rust-embed` 编译进二进制，
因此**不需要** PyInstaller/Nuitka 这类 Python 打包工具。仓库根目录保留的旧 Python 版
（`sim/`、`web/`、`microstructure/`、`tools/`、`viz/` 等）只是历史资料；Tauri/CLI 打包清单
不复制这些脚本、旧依赖或旧策略文件，运行时也不调用 Python。

## 前置依赖（Windows 本地构建 / 运行）

- **Rust 工具链**：通过 [rustup.rs](https://rustup.rs) 安装（`winget install Rustlang.Rustup`）。工作区离线测试依赖本机 Cargo registry 缓存；首次需联网拉取依赖，之后可 `--offline` 重复构建。仓库不随附第三方 crate 源码。
- **Node（仅检查 / 测试，非构建链）**：CI 用 Node 对 `crates/set-web/static/*.js` 与 HTML 内联脚本做 `node --check`，并运行 `node --test crates/set-web/tests/*.test.js`；桌面壳与 Web 服务二进制运行时**不调用 Node**，也没有 `npm install` / 前端打包步骤。CI 提取 HTML 内联脚本时使用的 `python3` 只是流水线胶水脚本；安装包和运行时不依赖 Python。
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

### Windows 用户安装 / 解压说明

- **Tauri NSIS/MSI**：运行 `SET_*_x64-setup.exe` 或 MSI；NSIS 当前为 `currentUser` 安装。安装完成后从开始菜单或桌面快捷方式启动「SET」。首次启动若系统缺少 WebView2，安装程序会按 `downloadBootstrapper` 策略联网引导安装；企业环境也可先预装 Evergreen Runtime。
- **CLI zip 产物**：解压 `SET-windows-x86_64.zip` 后运行 `SET.exe serve`；该产物启动本地浏览器控制台，不是 Tauri 窗口安装包。
- **配置与数据**：默认写入 `%APPDATA%\SET`，可用 `SET_DATA_DIR` 覆盖；凭据、风控、幂等记录、条件单和 AI 历史都保存在该目录，不要把目录内文件提交到仓库。
- **日志口径**：服务启动/退出、配置加载、API 请求、账户状态、订单与条件单状态、拒绝原因、错误和降级信息写入数据目录 `logs/set.log`；当前文件默认 1 MiB，超限轮转并保留 5 份备份。结构化字段中的密钥类名称统一脱敏，明文 `api_key`、`api_secret`、`passphrase`、token、password、私钥或签名不写入日志；日志写入失败只走 stderr 兜底，不阻断主交易流程，托盘后台运行时的日志收集可见性需 Windows 实机确认。
- **模拟盘 / 实盘边界**：默认无交易所凭据、交易开关关闭；本地手动单和实时模拟只写本地记录，不向交易所发单。接入真实 Key 后仍需显式开启交易开关、二次确认，并核对只读/禁提币权限、IP 白名单、风控限额和熔断。
- **免责声明**：本软件仅用于行情分析、回测与纸面模拟，不构成投资建议；加密资产波动极大，实盘风险由使用者自行承担，使用者需确认所在地区法规。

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

## 4. 旧 Python 文件的打包排除

根目录旧 Python 文件仅作为历史资料保留，不属于当前 Rust/Tauri 发布链路：

- 不执行 `pip install`、`PyInstaller` 或 Nuitka 打包；
- 不把 `sim/`、`web/`、`microstructure/`、`tools/`、`viz/`、旧 `tests/` 目录复制进 Tauri bundle、CLI zip 或 Release 资产；
- Tauri 配置未声明 `bundle.resources` 或 `externalBin`，只嵌入 `crates/set-web/static/` 前端资源和桌面图标；CLI 只发布 Rust 二进制、内嵌资源、README 与可选环境模板；
- `set-rs/scripts/smoke.py` 是可选的本地开发冒烟脚本，不属于 CI 门禁，也不进入 Tauri bundle、CLI zip 或 Release 资产。

## 5. 常见问题排查（本地构建 / 运行）

- **端口被占用**：`set-cli serve` 可用 `--port` 指定端口（如 `set-cli.exe serve --port 9000 --no-open`）；桌面壳端口由本地服务分配，若启动失败先结束残留 SET 进程后重试。桌面壳如何固定端口当前未配置，需真机确认。
- **数据 / 配置目录**：解析顺序为 `SET_DATA_DIR` 环境变量 > Windows `%APPDATA%\SET` > `~/.set`。凭据 `credentials.json`、`master.key`、持仓 / 成交 / 风控 / 设置与幂等记录均在此目录；**不要**把该目录、`.env`、日志或 token 提交进仓库。
- **日志位置**：运行日志在数据目录 `logs/set.log`，默认按 1 MiB 轮转、保留 5 份备份；日志字段中的密钥与签名类名称脱敏，不记录明文凭据。stderr 只承担日志写入/轮转异常兜底；托盘后台运行时文件日志的收集/查看方式仍需真机确认。
- **杀软误报 / SmartScreen**：安装包与 exe 当前未做代码签名，首次运行可能出现「未知发布者」提示或被杀软拦截；正式分发前需代码签名（见 §3）。
- **离线 registry 缺插件**：`tauri-plugin-notification` 在离线 registry 无缓存、未引入；原生 OS 通知暂走前端页面 Notification / toast 链路（见 `BACKGROUND_TRAY.md`），需联网补依赖后再接入。
- **交易所 / 订单类型不支持**：后端返回降级或不支持原因（如条件单仅 Binance、部分成交订单不支持在线改量），前端按后端提示展示并禁用对应操作，不会伪造请求成功。

## 6. 合并与新版本发布前检查

### 合并 `main` 前置条件

- `cargo fmt --all -- --check`、`cargo test --workspace`、Node 前端测试、Clippy 和 Tauri `cargo check --features desktop` 均通过；GitHub Actions Rust CI 与 Tauri Desktop 全绿。
- 与目标基线合并后无文本冲突；冲突解决只保留 Rust/Tauri 行为，不恢复旧 Python 兼容层。
- 变更清单、生产源码文件、测试文件、文档和打包边界已复核；未提交凭据、`.env`、本地数据目录或签名私钥。

### 新版本打包前置条件

- Windows CI 产出 NSIS `.exe`、MSI 与 CLI zip 产物；Linux 产物仅作辅助，不能替代 Windows 实机安装验证。
- `set-rs/Cargo.toml` workspace 版本与 `set-desktop/tauri.conf.json` 版本号一致；Release Notes 列明功能、降级边界、已知缺口和风险提示。
- Windows 实机验证：WebView2 安装/启动、窗口与托盘、单实例、本地数据目录、只读/模拟提示、公共行情与离线模拟回退。
- 正式分发前完成代码签名；未签名安装包会出现 SmartScreen「未知发布者」提示，杀软误报需另行验证。
- 仅在用户再次确认后打 `v*` tag、构建 Release 或上传 exe/MSI；当前 feat 分支不合并 `main`、不打 tag、不发布新安装包。
- 所有写入仅限 fork（origin `034714/SET`）的 `feat/rust-full-rewrite`；父仓库 upstream（`rosemarycox5334-debug/Self-Evolving_Trader`）保持只读：不 push、不开 PR、不评论、不发布；`main` 与上游分叉时不强推，先汇报差异等待确认。
