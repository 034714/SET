//! 各交易所公共 REST 共用的 HTTP 辅助。

use std::time::Duration;

use reqwest::Client;
use serde_json::Value;

use crate::types::ExchangeError;

/// 构造带超时的 HTTP 客户端。
pub fn build_client() -> Client {
    Client::builder()
        .timeout(Duration::from_secs(15))
        .build()
        .unwrap_or_else(|_| Client::new())
}

/// GET 并解析 JSON；统一处理 HTTP 状态与限流。
pub async fn get_json(http: &Client, base: &str, path: &str) -> Result<Value, ExchangeError> {
    let url = format!("{}{}", base.trim_end_matches('/'), path);
    let resp = http.get(&url).send().await?;
    let status = resp.status();
    let text = resp.text().await?;

    if status.is_success() {
        Ok(serde_json::from_str(&text)?)
    } else {
        if status.as_u16() == 429 || status.as_u16() == 418 || status.as_u16() == 403 {
            // 403 也可能是 Bybit 的 IP 限流/封禁，统一归为限流。
            return Err(ExchangeError::RateLimited);
        }
        let code = serde_json::from_str::<Value>(&text)
            .ok()
            .and_then(|v| {
                v.get("code")
                    .or_else(|| v.get("retCode"))
                    .and_then(|c| c.as_i64())
            })
            .unwrap_or(status.as_u16() as i64);
        let msg = serde_json::from_str::<Value>(&text)
            .ok()
            .and_then(|v| {
                v.get("msg")
                    .or_else(|| v.get("retMsg"))
                    .and_then(|m| m.as_str().map(str::to_string))
            })
            .unwrap_or_else(|| text.chars().take(200).collect());
        Err(ExchangeError::Api { code, msg })
    }
}

/// 把毫秒时间戳转成秒。
pub fn ms_to_sec(v: i64) -> i64 {
    v / 1000
}
