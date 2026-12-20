//! MT5 本地桥接离线骨架。
//!
//! 当前只保存终端路径、账号标识与加密凭据引用；不连接 MT5 终端、不读取行情、不下单。
//! 终端扫描、进程通信、登录态与真实报价属于后续 Windows 联调范围。未接通前，前端与 API
//! 必须保持 `market_available=false`、`trading_available=false` 的保守状态。

use serde::{Deserialize, Serialize};

/// MT5 桥接状态。`Connected` 仅作为未来联调目标枚举值存在；当前代码不提供自动连接入口。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mt5BridgeState {
    Unconfigured,
    ScanPlaceholder,
    TerminalMissing,
    Unauthenticated,
    Connected,
}

/// 本地配置。凭据只保存加密后的存储引用；本结构不提供明文密码字段。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Mt5Config {
    pub enabled: bool,
    pub terminal_path: Option<String>,
    pub account: Option<String>,
    pub encrypted_credential_ref: Option<String>,
    pub updated_at: i64,
}

/// 桥接运行状态；能力布尔值在未接通时永远为 false。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Mt5BridgeStatus {
    pub state: Mt5BridgeState,
    pub market_available: bool,
    pub trading_available: bool,
    pub reason: String,
    pub config: Mt5Config,
}

impl Default for Mt5BridgeStatus {
    fn default() -> Self {
        Self::disconnected(
            Mt5Config::default(),
            "MT5 本地终端未接通；当前不展示行情，也不提供下单能力。".to_string(),
        )
    }
}

impl Mt5BridgeStatus {
    /// 构造未接通状态。无论配置如何，行情与交易能力都保持关闭。
    pub fn disconnected(config: Mt5Config, reason: String) -> Self {
        let state = if config.enabled && config.terminal_path.is_none() {
            Mt5BridgeState::TerminalMissing
        } else if config.enabled {
            Mt5BridgeState::Unauthenticated
        } else {
            Mt5BridgeState::Unconfigured
        };
        Self {
            state,
            market_available: false,
            trading_available: false,
            reason,
            config,
        }
    }

    /// 是否允许前端展示 MT5 行情入口；未接通时返回 false。
    pub fn market_enabled(&self) -> bool {
        self.market_available
    }

    /// 是否允许前端展示 MT5 下单入口；未接通时返回 false。
    pub fn trading_enabled(&self) -> bool {
        self.trading_available
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_status_keeps_market_and_trading_disabled() {
        let status = Mt5BridgeStatus::default();
        assert!(!status.market_enabled());
        assert!(!status.trading_enabled());
        assert!(!status.reason.is_empty());
        assert_eq!(status.state, Mt5BridgeState::Unconfigured);
    }

    #[test]
    fn enabled_config_without_terminal_path_remains_disconnected() {
        let config = Mt5Config {
            enabled: true,
            terminal_path: None,
            account: Some("demo-account".to_string()),
            encrypted_credential_ref: Some("local-keyring-ref".to_string()),
            updated_at: 123,
        };
        let status = Mt5BridgeStatus::disconnected(config, "等待终端联调".to_string());
        assert_eq!(status.state, Mt5BridgeState::TerminalMissing);
        assert!(!status.market_available);
        assert!(!status.trading_available);
    }

    #[test]
    fn config_serialization_contains_no_plaintext_secret_field() {
        let config = Mt5Config::default();
        let value = serde_json::to_value(&config).expect("serialize config");
        let keys = value
            .as_object()
            .expect("config object")
            .keys()
            .cloned()
            .collect::<Vec<_>>();
        assert!(!keys.iter().any(|key| {
            let lower = key.to_lowercase();
            lower.contains("password") || lower.contains("secret") || lower.contains("plaintext")
        }));
        assert!(keys.contains(&"encrypted_credential_ref".to_string()));
    }
}
