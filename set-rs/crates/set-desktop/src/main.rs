//! SET 原生桌面壳（Tauri 2）。
//!
//! 启动时在后台 tokio runtime 中拉起 `set-web` 的 axum 服务（随机本地端口），
//! 然后用 Tauri 窗口加载该地址。所有业务逻辑仍在 `set-web`/各 crate 中，
//! 本文件只负责"本地服务 + 原生窗口"。
//!
//! 构建：`cargo build --release --features desktop -p set-desktop`
//! 打包：`cargo tauri build`（需安装 tauri-cli 与平台依赖）。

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

    let port = rt
        .block_on(set_web::start_ephemeral(data_dir))
        .expect("启动本地 Web 服务失败");
    let url = format!("http://127.0.0.1:{port}");
    eprintln!("SET 桌面壳加载: {url}");

    tauri::Builder::default()
        .setup(move |app| {
            let parsed: url::Url = url.parse().expect("合法的本地 URL");
            tauri::WebviewWindowBuilder::new(
                app,
                "main",
                tauri::WebviewUrl::External(parsed),
            )
            .title("SET 控制台")
            .inner_size(1280.0, 860.0)
            .min_inner_size(960.0, 640.0)
            .build()?;
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("Tauri 应用运行失败");
}

#[cfg(not(feature = "desktop"))]
fn main() {
    eprintln!("set-desktop 默认未启用 Tauri。");
    eprintln!("请使用 --features desktop 构建，或改用 `set-cli serve` 打开浏览器版控制台。");
}
