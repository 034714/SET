//! SET 原生桌面壳（Tauri 2）。
//!
//! 启动时在后台 tokio runtime 中拉起 `set-web` 的 axum 服务（随机本地端口），
//! 然后用 Tauri 窗口加载该地址。所有业务逻辑仍在 `set-web`/各 crate 中，
//! 本文件只负责"本地服务 + 原生窗口 + 单实例 + 系统托盘 + 通知事件转发"。
//!
//! 构建：`cargo build --release --features desktop -p set-desktop`
//! 打包：`cargo tauri build`（需安装 tauri-cli 与平台依赖）。
//!
//! 通知：set-web 定义 `NotifySink` 抽象；桌面壳实现为 Tauri 事件 `set-notification`
//! 转发给前端，由前端浏览器 Notification 或页面内 toast 呈现。原生 OS 通知插件
//! （`tauri-plugin-notification`）离线 registry 不可用，留待联网后接入。
//!
//! 自动更新（可选，未默认启用）：
//! 1. `cargo tauri signer generate -w ~/.tauri/set.key` 生成密钥；
//! 2. 在 `tauri.conf.json` 的 `plugins.updater` 填入公钥与更新清单地址
//!    （可参考 `tauri.conf.updater.example.json`）；
//! 3. 引入 `tauri-plugin-updater` 并在 setup 中注册，发布时用私钥签名安装包。
//!    未配置签名密钥与更新源时，更新功能不会生效，也不影响启动。

#[cfg(feature = "desktop")]
use std::sync::Arc;

#[cfg(feature = "desktop")]
use serde::Serialize;

#[cfg(feature = "desktop")]
use tauri::{Emitter, Manager};

#[cfg(feature = "desktop")]
use set_web::notify::{NotifyLevel, NotifySink};

/// 转发给前端 `set-notification` 事件的载荷（与 terminal.html 的 notify(level, title, body) 对齐）。
#[cfg(feature = "desktop")]
#[derive(Clone, Serialize)]
struct NotifyPayload {
    level: String,
    kind: String,
    title: String,
    body: String,
}

/// Tauri 通知出口：把 set-web 的通知通过应用事件发到前端 webview。
///
/// `AppHandle` 为线程安全句柄；axum 在独立 runtime 上调用，不直接操作窗口。
#[cfg(feature = "desktop")]
struct TauriSink {
    app: tauri::AppHandle,
}

#[cfg(feature = "desktop")]
impl NotifySink for TauriSink {
    fn notify(&self, level: NotifyLevel, title: &str, body: &str) {
        let _ = self.app.emit(
            "set-notification",
            NotifyPayload {
                level: format!("{level:?}"),
                kind: level.kind().to_string(),
                title: title.to_string(),
                body: body.to_string(),
            },
        );
    }
}

#[cfg(feature = "desktop")]
fn main() {
    let data_dir = set_web::default_data_dir();

    // 独立 runtime 承载 axum；泄漏以保证其在整个进程生命周期内不被 drop。
    let rt = Box::leak(Box::new(
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("创建 tokio runtime 失败"),
    ));

    // 单实例：再次启动时聚焦已有窗口，而不是新开一个进程/端口。
    let builder =
        tauri::Builder::default().plugin(tauri_plugin_single_instance::init(|app, _argv, _cwd| {
            if let Some(window) = app.get_webview_window("main") {
                let _ = window.show();
                let _ = window.unminimize();
                let _ = window.set_focus();
            }
        }));

    let app = builder
        .build(tauri::generate_context!())
        .expect("Tauri 应用构建失败");
    let handle = app.handle().clone();

    // 注入通知出口后启动本地 Web 服务；None 才使用 no-op sink（桌面壳恒为 Some）。
    let sink = Arc::new(TauriSink {
        app: handle.clone(),
    });
    let port = rt
        .block_on(set_web::start_ephemeral(data_dir, Some(sink)))
        .expect("启动本地 Web 服务失败");
    let url = format!("http://127.0.0.1:{port}");
    eprintln!("SET 桌面壳加载: {url}");

    let parsed: url::Url = url.parse().expect("合法的本地 URL");
    let window =
        tauri::WebviewWindowBuilder::new(&handle, "main", tauri::WebviewUrl::External(parsed))
            .title("SET 控制台")
            .inner_size(1280.0, 860.0)
            .min_inner_size(960.0, 640.0)
            .build()
            .expect("主窗口创建失败");

    // 托盘可用时：点关闭按钮改为隐藏到托盘，由托盘菜单"退出"真正结束进程。
    if build_tray(&handle).is_ok() {
        let win = window.clone();
        window.on_window_event(move |event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                let _ = win.hide();
            }
        });
    }

    app.run(|_app, _event| {});
}

/// 构建系统托盘（显示/隐藏、通知开关、退出）。托盘图标缺失时返回错误，调用方据此
/// 保留"关闭即退出"的默认行为。
#[cfg(feature = "desktop")]
fn build_tray(app: &tauri::AppHandle) -> Result<(), Box<dyn std::error::Error>> {
    use tauri::menu::{CheckMenuItemBuilder, Menu, MenuItemBuilder};
    use tauri::tray::{MouseButton, TrayIconBuilder, TrayIconEvent};

    let show = MenuItemBuilder::with_id("show", "显示窗口").build(app)?;
    let notify = CheckMenuItemBuilder::with_id("toggle-notify", "桌面通知")
        .checked(true)
        .build(app)?;
    let quit = MenuItemBuilder::with_id("quit", "退出 SET").build(app)?;
    let menu = Menu::with_items(app, &[&show, &notify, &quit])?;

    let icon = app
        .default_window_icon()
        .cloned()
        .ok_or("缺少默认窗口图标")?;

    TrayIconBuilder::with_id("set-main-tray")
        .icon(icon)
        .tooltip("SET 控制台")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(move |app, event| match event.id.as_ref() {
            "show" => {
                if let Some(window) = app.get_webview_window("main") {
                    let _ = window.show();
                    let _ = window.unminimize();
                    let _ = window.set_focus();
                }
            }
            "toggle-notify" => {
                // 托盘勾选状态先切换，再把结果转发给前端；前端回写后端通知开关（settings.json）。
                let next = !notify.is_checked().unwrap_or(false);
                notify.set_checked(next).ok();
                let _ = app.emit(
                    "set-notification-toggle",
                    serde_json::json!({ "enabled": next }),
                );
            }
            "quit" => app.exit(0),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            // 左键单击托盘图标：在显示/隐藏之间切换。
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                ..
            } = event
            {
                let app = tray.app_handle();
                if let Some(window) = app.get_webview_window("main") {
                    let visible = window.is_visible().unwrap_or(false);
                    if visible {
                        let _ = window.hide();
                    } else {
                        let _ = window.show();
                        let _ = window.unminimize();
                        let _ = window.set_focus();
                    }
                }
            }
        })
        .build(app)?;

    Ok(())
}

#[cfg(not(feature = "desktop"))]
fn main() {
    eprintln!("set-desktop 默认未启用 Tauri。");
    eprintln!("请使用 --features desktop 构建，或改用 `set-cli serve` 打开浏览器版控制台。");
}
