//! set-decision：AI 决策与客观复盘。
//!
//! 当前包含：
//! - [`labels`]：三重障碍标签（先碰 TP1/止损/时间）、MFE/MAE、持有到时间 R。
//!
//! 后续迁移：LLM 客户端（OpenAI 兼容）、提示词构造、经验卡检索与压缩、
//! 决策动作解析（place_stop/place_limit/filled 等）。

pub mod ai_decision;
pub mod cards;
pub mod labels;
pub mod llm;

pub use ai_decision::{
    parse_ai_decision, system_prompt, user_prompt, AiDecision, DecisionParseError,
};
pub use cards::{
    CardDecision, CardResult, CardStore, ExperienceCard,
};
pub use labels::{compute_labels, Labels, TbLabel, TradeParams};
pub use llm::{
    mask_secret, ChatCompletion, ChatMessage, ChatRequest, LlmClient, LlmConfig, LlmError,
    ResponseFormat,
};
