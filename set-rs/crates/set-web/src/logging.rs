//! 本地滚动文件日志（离线可测，不引入第三方日志框架）。
//!
//! 日志写入数据目录下的 `logs/set.log`，按字节轮转并保留少量备份。结构化行为 JSONL：
//! 每行包含时间、级别、事件与上下文字段。凭据、密钥、passphrase、token 等字段在写入前
//! 统一脱敏；业务代码只应把非敏感的交易所、交易对、订单号、状态和拒绝原因传入日志。

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde_json::json;

const DEFAULT_MAX_BYTES: u64 = 1 << 20;
const DEFAULT_BACKUPS: usize = 5;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LogLevel {
    Info,
    Warn,
    Error,
}

impl LogLevel {
    fn as_str(self) -> &'static str {
        match self {
            Self::Info => "info",
            Self::Warn => "warn",
            Self::Error => "error",
        }
    }
}

struct LogInner {
    dir: PathBuf,
    current: PathBuf,
    file: Option<File>,
    size: u64,
    max_bytes: u64,
    max_backups: usize,
}

/// 线程安全的文件日志句柄；克隆后共享同一个内部写入锁。
#[derive(Clone)]
pub struct AppLogger {
    inner: std::sync::Arc<Mutex<LogInner>>,
}

impl AppLogger {
    /// 使用默认容量（1 MiB 当前文件，5 份备份）创建日志器。
    pub fn new(dir: &Path) -> Self {
        Self::with_rotation(dir, DEFAULT_MAX_BYTES, DEFAULT_BACKUPS)
    }

    /// 测试可显式指定轮转阈值与备份数量。
    pub fn with_rotation(dir: &Path, max_bytes: u64, max_backups: usize) -> Self {
        let log_dir = dir.join("logs");
        let _ = std::fs::create_dir_all(&log_dir);
        let current = log_dir.join("set.log");
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&current)
            .ok();
        let size = file
            .as_ref()
            .and_then(|f| f.metadata().ok())
            .map(|m| m.len())
            .unwrap_or(0);
        Self {
            inner: std::sync::Arc::new(Mutex::new(LogInner {
                dir: log_dir,
                current,
                file,
                size,
                max_bytes,
                max_backups,
            })),
        }
    }

    pub fn startup(&self) {
        self.log(LogLevel::Info, "startup", &[]);
    }

    pub fn shutdown(&self) {
        self.log(LogLevel::Info, "shutdown", &[]);
    }

    pub fn trigger_status(&self, trigger_id: &str, status: &str, symbol: &str, exchange: &str) {
        self.log(
            LogLevel::Info,
            "trigger_status",
            &[
                ("trigger_id", trigger_id.to_string()),
                ("status", status.to_string()),
                ("symbol", symbol.to_string()),
                ("exchange", exchange.to_string()),
            ],
        );
    }

    pub fn account_status(&self, exchange: &str, status: &str) {
        self.log(
            LogLevel::Info,
            "account_status",
            &[
                ("exchange", exchange.to_string()),
                ("status", status.to_string()),
            ],
        );
    }

    pub fn config_loaded(&self, mode: &str, risk_enabled: bool, credential_count: usize) {
        self.log(
            LogLevel::Info,
            "config_loaded",
            &[
                ("mode", mode.to_string()),
                ("risk_enabled", risk_enabled.to_string()),
                ("credential_count", credential_count.to_string()),
            ],
        );
    }

    pub fn api_request(&self, method: &str, path: &str, exchange: Option<&str>) {
        let mut fields = vec![("method", method.to_string()), ("path", path.to_string())];
        if let Some(ex) = exchange {
            fields.push(("exchange", ex.to_string()));
        }
        self.log(LogLevel::Info, "api_request", &fields);
    }

    pub fn rejected(&self, reason: &str, fields: &[(&str, String)]) {
        let mut merged = vec![("reason", reason.to_string())];
        merged.extend(fields.iter().map(|(k, v)| (*k, v.clone())));
        self.log(LogLevel::Warn, "request_rejected", &merged);
    }

    pub fn order_status(&self, order_id: &str, status: &str, symbol: &str) {
        self.log(
            LogLevel::Info,
            "order_status",
            &[
                ("order_id", order_id.to_string()),
                ("status", status.to_string()),
                ("symbol", symbol.to_string()),
            ],
        );
    }

    pub fn error(&self, context: &str, message: &str) {
        self.log(
            LogLevel::Error,
            "error",
            &[
                ("context", context.to_string()),
                ("message", message.to_string()),
            ],
        );
    }

    pub fn degraded(&self, context: &str, note: &str) {
        self.log(
            LogLevel::Warn,
            "degraded",
            &[("context", context.to_string()), ("note", note.to_string())],
        );
    }

    pub fn log(&self, level: LogLevel, event: &str, fields: &[(&str, String)]) {
        let Ok(mut inner) = self.inner.lock() else {
            return;
        };
        let mut record = serde_json::Map::new();
        record.insert("ts".into(), json!(now_secs()));
        record.insert("level".into(), json!(level.as_str()));
        record.insert("event".into(), json!(event));
        for (key, value) in fields {
            record.insert((*key).into(), json!(redacted_value(key, value)));
        }
        let line = serde_json::to_string(&record).unwrap_or_default();
        if let Some(file) = inner.file.as_mut() {
            let _ = writeln!(file, "{line}");
            let _ = file.flush();
            inner.size += line.len() as u64 + 1;
        }
        if inner.max_backups > 0 && inner.size >= inner.max_bytes {
            if let Err(e) = rotate(&mut inner) {
                let _ = writeln!(std::io::stderr(), "日志轮转失败: {e}");
            }
        }
    }
}

fn rotate(inner: &mut LogInner) -> std::io::Result<()> {
    for backup in (1..inner.max_backups).rev() {
        let old = backup_path(&inner.dir, backup);
        let new = backup_path(&inner.dir, backup + 1);
        if old.exists() {
            std::fs::rename(old, new)?;
        }
    }
    if inner.current.exists() {
        std::fs::rename(&inner.current, backup_path(&inner.dir, 1))?;
    }
    let file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&inner.current)?;
    inner.file = Some(file);
    inner.size = 0;
    Ok(())
}

fn backup_path(dir: &Path, index: usize) -> PathBuf {
    dir.join(format!("set.log.{index}"))
}

fn sensitive_key(key: &str) -> bool {
    let k = key.to_ascii_lowercase();
    k.contains("secret")
        || k.contains("passphrase")
        || k.contains("api_key")
        || k.contains("token")
        || k.contains("password")
        || k.contains("private_key")
        || k.contains("master_key")
        || k.contains("signature")
        || k.contains("signed")
}

fn redacted_value(key: &str, value: &str) -> String {
    if sensitive_key(key) {
        "***".to_string()
    } else {
        value.to_string()
    }
}

fn now_secs() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static TEST_COUNTER: AtomicUsize = AtomicUsize::new(0);

    fn temp_dir(tag: &str) -> PathBuf {
        let n = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("set-log-{}-{}-{}", tag, std::process::id(), n));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn writes_startup_error_and_degraded_events() {
        let dir = temp_dir("events");
        let logger = AppLogger::new(&dir);
        logger.startup();
        logger.shutdown();
        logger.error("market_klines", "上游行情不可达");
        logger.degraded("account", "未配置凭据，账户面板保持只读");

        let text = fs::read_to_string(dir.join("logs/set.log")).unwrap();
        assert!(text.contains("\"event\":\"startup\""));
        assert!(text.contains("\"event\":\"shutdown\""));
        assert!(text.contains("\"event\":\"error\""));
        assert!(text.contains("\"event\":\"degraded\""));
        assert!(text.contains("上游行情不可达"));
        drop(logger);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn sensitive_fields_are_redacted_in_log_file() {
        let dir = temp_dir("redact");
        let logger = AppLogger::new(&dir);
        logger.log(
            LogLevel::Warn,
            "credentials_debug",
            &[
                ("api_key", "ak-raw-1234567890".to_string()),
                ("api_secret", "secret-raw-abcdef".to_string()),
                ("passphrase", "passphrase-raw-123".to_string()),
                ("token", "token-raw-xyz".to_string()),
                ("signature", "signature-raw-abcdef".to_string()),
                ("password", "password-raw-456".to_string()),
                ("private_key", "private-key-raw-789".to_string()),
                ("master_key", "master-key-raw-abc".to_string()),
                ("exchange", "binance".to_string()),
            ],
        );

        let text = fs::read_to_string(dir.join("logs/set.log")).unwrap();
        assert!(!text.contains("ak-raw-1234567890"));
        assert!(!text.contains("secret-raw-abcdef"));
        assert!(!text.contains("passphrase-raw-123"));
        assert!(!text.contains("token-raw-xyz"));
        assert!(!text.contains("signature-raw-abcdef"));
        assert!(!text.contains("password-raw-456"));
        assert!(!text.contains("private-key-raw-789"));
        assert!(!text.contains("master-key-raw-abc"));
        assert!(text.matches("***").count() >= 8);
        assert!(text.contains("binance"));
        drop(logger);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rotates_when_current_file_exceeds_threshold() {
        let dir = temp_dir("rotate");
        let logger = AppLogger::with_rotation(&dir, 128, 2);
        for i in 0..200 {
            logger.log(
                LogLevel::Info,
                "rotation_probe",
                &[("index", i.to_string())],
            );
        }
        let log_dir = dir.join("logs");
        assert!(log_dir.join("set.log").exists());
        assert!(log_dir.join("set.log.1").exists());
        drop(logger);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn app_state_logger_is_initialized_and_writes_without_secret() {
        let dir = temp_dir("state");
        let state = crate::AppState::load(dir.clone());
        state.logger.error("test_context", "普通错误上下文");
        state.logger.rejected(
            "risk_limit",
            &[
                ("symbol", "BTCUSDT".to_string()),
                ("api_secret", "secret-state-raw".to_string()),
            ],
        );
        state
            .logger
            .trigger_status("trigger-1", "pending", "BTCUSDT", "binance");
        state.logger.account_status("binance", "ready");

        let text = fs::read_to_string(dir.join("logs/set.log")).unwrap();
        assert!(text.contains("test_context"));
        assert!(text.contains("risk_limit"));
        assert!(text.contains("\"event\":\"account_status\""));
        assert!(text.contains("\"event\":\"trigger_status\""));
        assert!(!text.contains("secret-state-raw"));
        drop(state);
        let _ = fs::remove_dir_all(&dir);
    }
}
