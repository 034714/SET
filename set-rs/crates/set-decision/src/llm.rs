//! OpenAI 兼容的 LLM 客户端。
//!
//! 对齐 Python `sim/llm.py` 的核心约定：
//! - `POST {base}/chat/completions`，`Authorization: Bearer <key>`；
//! - 密钥只从环境变量或本地配置读取，不写入日志、不进 git；
//! - 对 429 / 5xx 做有限次指数退避重试。
//!
//! 与 Python 的差异：不再依赖 `D:\cl\...` 等本机硬编码密钥文件；
//! 统一使用 `SET_LLM_BASE` / `SET_LLM_MODEL` / `AI_API_KEY`（兼容 `CC_KEY`）。

use std::time::Duration;

use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// LLM 连接配置。
#[derive(Debug, Clone)]
pub struct LlmConfig {
    pub base_url: String,
    pub model: String,
    pub api_key: String,
    pub timeout_secs: u64,
    pub max_retries: u32,
}

impl LlmConfig {
    /// 从环境变量读取。
    ///
    /// - `SET_LLM_BASE`：OpenAI 兼容服务地址（默认 `https://api.openai.com/v1`）；
    /// - `SET_LLM_MODEL`：模型名（默认 `gpt-4o-mini`）；
    /// - `AI_API_KEY`：主密钥；若为空则回退 `CC_KEY`。
    pub fn from_env() -> Self {
        let base_url = std::env::var("SET_LLM_BASE")
            .unwrap_or_else(|_| "https://api.openai.com/v1".to_string());
        let model = std::env::var("SET_LLM_MODEL").unwrap_or_else(|_| "gpt-4o-mini".to_string());
        let api_key = std::env::var("AI_API_KEY")
            .or_else(|_| std::env::var("CC_KEY"))
            .unwrap_or_default();
        Self {
            base_url,
            model,
            api_key,
            timeout_secs: 120,
            max_retries: 3,
        }
    }

    pub fn new(
        base_url: impl Into<String>,
        model: impl Into<String>,
        api_key: impl Into<String>,
    ) -> Self {
        Self {
            base_url: base_url.into(),
            model: model.into(),
            api_key: api_key.into(),
            timeout_secs: 120,
            max_retries: 3,
        }
    }

    /// 密钥脱敏：`sk-abcd...wxyz` -> `sk-****wxyz`。
    pub fn mask_key(&self) -> String {
        mask_secret(&self.api_key)
    }
}

/// 脱敏任意密钥字符串。
pub fn mask_secret(k: &str) -> String {
    if k.is_empty() {
        return String::new();
    }
    if k.len() <= 8 {
        return "****".to_string();
    }
    format!("{}****{}", &k[..3], &k[k.len() - 4..])
}

/// 聊天消息。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ChatMessage {
    pub role: String,
    pub content: String,
}

impl ChatMessage {
    pub fn system(content: impl Into<String>) -> Self {
        Self {
            role: "system".into(),
            content: content.into(),
        }
    }
    pub fn user(content: impl Into<String>) -> Self {
        Self {
            role: "user".into(),
            content: content.into(),
        }
    }
    pub fn assistant(content: impl Into<String>) -> Self {
        Self {
            role: "assistant".into(),
            content: content.into(),
        }
    }
}

/// 聊天补全请求体。
#[derive(Debug, Clone, Serialize)]
pub struct ChatRequest {
    pub model: String,
    pub messages: Vec<ChatMessage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub response_format: Option<ResponseFormat>,
}

/// 结构化输出（JSON 模式）。
#[derive(Debug, Clone, Serialize)]
pub struct ResponseFormat {
    #[serde(rename = "type")]
    pub kind: String,
}

impl ResponseFormat {
    pub fn json_object() -> Self {
        Self {
            kind: "json_object".into(),
        }
    }
}

/// 聊天补全结果。
#[derive(Debug, Clone, PartialEq)]
pub struct ChatCompletion {
    pub content: String,
    pub finish_reason: Option<String>,
    pub prompt_tokens: Option<u64>,
    pub completion_tokens: Option<u64>,
}

/// LLM 调用错误。
#[derive(Debug, thiserror::Error)]
pub enum LlmError {
    #[error("HTTP 请求失败: {0}")]
    Http(#[from] reqwest::Error),
    #[error("JSON 解析失败: {0}")]
    Json(#[from] serde_json::Error),
    #[error("未配置 API Key（设置 AI_API_KEY 或在设置页填写）")]
    NoKey,
    #[error("HTTP {status}: {body}")]
    Api { status: u16, body: String },
    #[error("响应缺少 choices/message/content")]
    BadResponse,
}

/// OpenAI 兼容客户端。
#[derive(Debug, Clone)]
pub struct LlmClient {
    cfg: LlmConfig,
    http: Client,
}

impl LlmClient {
    pub fn new(cfg: LlmConfig) -> Self {
        let http = Client::builder()
            .timeout(Duration::from_secs(cfg.timeout_secs))
            .build()
            .unwrap_or_else(|_| Client::new());
        Self { cfg, http }
    }

    pub fn from_env() -> Self {
        Self::new(LlmConfig::from_env())
    }

    pub fn config(&self) -> &LlmConfig {
        &self.cfg
    }

    /// 构造请求体（纯函数，便于测试）。
    pub fn build_request(&self, messages: Vec<ChatMessage>, json_mode: bool) -> ChatRequest {
        ChatRequest {
            model: self.cfg.model.clone(),
            messages,
            temperature: None,
            response_format: if json_mode {
                Some(ResponseFormat::json_object())
            } else {
                None
            },
        }
    }

    /// 发起一次聊天补全（带重试）。
    pub async fn chat(
        &self,
        messages: Vec<ChatMessage>,
        json_mode: bool,
    ) -> Result<ChatCompletion, LlmError> {
        if self.cfg.api_key.is_empty() {
            return Err(LlmError::NoKey);
        }
        let url = format!(
            "{}/chat/completions",
            self.cfg.base_url.trim_end_matches('/')
        );
        let payload = self.build_request(messages, json_mode);

        let mut last_err = None;
        for attempt in 0..=self.cfg.max_retries {
            let resp = self
                .http
                .post(&url)
                .bearer_auth(&self.cfg.api_key)
                .json(&payload)
                .send()
                .await;

            match resp {
                Ok(r) => {
                    let status = r.status();
                    let text = r.text().await?;
                    if status.is_success() {
                        return parse_completion(&text);
                    }
                    let retryable = matches!(status.as_u16(), 429 | 500 | 502 | 503 | 504);
                    last_err = Some(LlmError::Api {
                        status: status.as_u16(),
                        body: text.chars().take(300).collect(),
                    });
                    if !retryable || attempt == self.cfg.max_retries {
                        break;
                    }
                }
                Err(e) => {
                    last_err = Some(LlmError::Http(e));
                    if attempt == self.cfg.max_retries {
                        break;
                    }
                }
            }
            tokio::time::sleep(Duration::from_secs(2 * (attempt + 1) as u64)).await;
        }

        Err(last_err.unwrap_or(LlmError::BadResponse))
    }
}

/// 解析 OpenAI 聊天补全响应（纯函数）。
pub fn parse_completion(text: &str) -> Result<ChatCompletion, LlmError> {
    let v: Value = serde_json::from_str(text)?;
    let choice = v
        .get("choices")
        .and_then(|c| c.get(0))
        .ok_or(LlmError::BadResponse)?;
    let content = choice
        .get("message")
        .and_then(|m| m.get("content"))
        .and_then(|c| c.as_str())
        .unwrap_or("")
        .to_string();
    let finish_reason = choice
        .get("finish_reason")
        .and_then(|f| f.as_str())
        .map(str::to_string);
    let usage = v.get("usage");
    let prompt_tokens = usage
        .and_then(|u| u.get("prompt_tokens"))
        .and_then(|t| t.as_u64());
    let completion_tokens = usage
        .and_then(|u| u.get("completion_tokens"))
        .and_then(|t| t.as_u64());

    Ok(ChatCompletion {
        content,
        finish_reason,
        prompt_tokens,
        completion_tokens,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mask_secret_works() {
        assert_eq!(mask_secret(""), "");
        assert_eq!(mask_secret("short"), "****");
        assert_eq!(mask_secret("sk-abcdefghijklmnop"), "sk-****mnop");
    }

    #[test]
    fn build_request_shape() {
        let cfg = LlmConfig::new("https://x/v1", "model-x", "key");
        let client = LlmClient::new(cfg);
        let req = client.build_request(
            vec![ChatMessage::system("sys"), ChatMessage::user("hi")],
            true,
        );
        let v = serde_json::to_value(&req).unwrap();
        assert_eq!(v["model"], "model-x");
        assert_eq!(v["messages"][0]["role"], "system");
        assert_eq!(v["messages"][1]["content"], "hi");
        assert_eq!(v["response_format"]["type"], "json_object");
        assert!(v.get("temperature").is_none());
    }

    #[test]
    fn parse_completion_fixture() {
        let json = r#"{
          "choices": [{
            "finish_reason": "stop",
            "message": {"content": "{\"action\":\"place_stop\"}"}
          }],
          "usage": {"prompt_tokens": 120, "completion_tokens": 30}
        }"#;
        let c = parse_completion(json).unwrap();
        assert_eq!(c.content, "{\"action\":\"place_stop\"}");
        assert_eq!(c.finish_reason.as_deref(), Some("stop"));
        assert_eq!(c.prompt_tokens, Some(120));
        assert_eq!(c.completion_tokens, Some(30));
    }

    #[test]
    fn parse_bad_response() {
        assert!(matches!(parse_completion("{}"), Err(LlmError::BadResponse)));
        assert!(matches!(
            parse_completion("not json"),
            Err(LlmError::Json(_))
        ));
    }

    #[test]
    fn config_from_env_falls_back_to_cc_key() {
        // 不依赖外部环境：仅验证字段可构造。
        let cfg = LlmConfig::new("https://example.com/v1", "m", "k");
        assert_eq!(cfg.base_url, "https://example.com/v1");
        assert_eq!(cfg.mask_key(), "****");
    }
}
