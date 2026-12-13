fn main() {
    #[cfg(feature = "desktop")]
    tauri_build::build();

    #[cfg(not(feature = "desktop"))]
    println!("cargo:warning=set-desktop 未启用 desktop feature，仅生成占位二进制；使用 --features desktop 构建 Tauri 应用。");
}
