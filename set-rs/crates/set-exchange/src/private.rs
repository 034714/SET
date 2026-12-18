//! 合约私有接口共享配置与错误/编码工具。
//!
//! 本模块只保留被 Binance / Gate / OKX 合约适配器复用的类型和纯函数；
//! 旧现货私有交易客户端与统一 trait 已移除。真实交易仍需上层风控、
//! 二次确认、密钥本地安全存储、IP 白名单与限额/熔断。

use serde_json::Value;

use crate::types::ExchangeError;

/// 私有接口配置。
#[derive(Debug, Clone)]
pub struct PrivateConfig {
    pub api_key: String,
    pub secret: String,
    /// OKX 等交易所额外要求的 API Passphrase；其余交易所留空。
    pub passphrase: String,
    pub base_url: String,
    /// 时间戳有效窗口（毫秒），币安默认 5000。
    pub recv_window_ms: u64,
    /// 是否允许真实下单/撤单。默认 `false`：仅可查询账户/订单。
    pub allow_trading: bool,
}

/// 最小百分号编码（保留 unreserved 字符）。
pub(crate) fn url_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{:02X}", b));
        }
    }
    out
}

/// 把交易所错误响应映射为统一错误；401/403 归为鉴权失败。
pub(crate) fn map_api_error(status: u16, text: &str) -> ExchangeError {
    if status == 401 || status == 403 {
        return ExchangeError::Auth(format!("HTTP {status}: {text}"));
    }
    if status == 429 || status == 418 {
        return ExchangeError::RateLimited;
    }
    let code = serde_json::from_str::<Value>(text)
        .ok()
        .and_then(|v| v.get("code").and_then(|c| c.as_i64()))
        .unwrap_or(status as i64);
    let msg = serde_json::from_str::<Value>(text)
        .ok()
        .and_then(|v| v.get("msg").and_then(|m| m.as_str().map(str::to_string)))
        .unwrap_or_else(|| text.chars().take(200).collect());
    ExchangeError::Api { code, msg }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_encoding() {
        assert_eq!(url_encode("BTC/USDT"), "BTC%2FUSDT");
        assert_eq!(url_encode("BTCUSDT"), "BTCUSDT");
    }
}
