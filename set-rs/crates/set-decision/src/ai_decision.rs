//! AI 决策输出解析与提示词构造。
//!
//! 对齐 Python `sim/ai_decider.py` 的约定：模型返回 JSON，包含 `action`、`side`
//! 以及完整价位 `entry/sl/tp1/tp2`；动作包括 `place_limit/place_stop/modify/cancel/skip`。
//! 这里只做**解析与校验**，不做下单；解析失败时由调用方决定降级（跳过该根或回退基线）。

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::cards::ExperienceCard;

/// 模型给出的一次决策（价位可选，缺失时由引擎按 ATR 推导）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AiDecision {
    /// place_limit / place_stop / modify / cancel / skip / hold 等。
    #[serde(default)]
    pub action: String,
    /// long / short（也兼容 buy/sell）。
    #[serde(default)]
    pub side: String,
    #[serde(default)]
    pub entry: Option<f64>,
    #[serde(default)]
    pub sl: Option<f64>,
    #[serde(default)]
    pub tp1: Option<f64>,
    #[serde(default)]
    pub tp2: Option<f64>,
    /// 模型自述理由（可写入经验卡）。
    #[serde(default)]
    pub reason: String,
    /// 置信度 0~1（可选）。
    #[serde(default)]
    pub confidence: Option<f64>,
}

impl AiDecision {
    /// 是否为开仓类动作（需要在引擎中产生信号）。
    pub fn is_entry_action(&self) -> bool {
        matches!(self.action.as_str(), "place_limit" | "place_stop")
    }

    /// 是否为做多。
    pub fn is_long(&self) -> bool {
        matches!(self.side.to_ascii_lowercase().as_str(), "long" | "buy")
    }

    /// 是否为做空。
    pub fn is_short(&self) -> bool {
        matches!(self.side.to_ascii_lowercase().as_str(), "short" | "sell")
    }
}

/// 决策解析错误。
#[derive(Debug, thiserror::Error)]
pub enum DecisionParseError {
    #[error("响应中没有可解析的 JSON 对象")]
    NoJson,
    #[error("JSON 解析失败: {0}")]
    Json(#[from] serde_json::Error),
    #[error("缺少 action 字段")]
    MissingAction,
}

/// 从模型文本中提取第一个 JSON 对象（兼容 ```json 代码块与前后缀文字）。
fn extract_json(text: &str) -> Option<&str> {
    let start = text.find('{')?;
    // 从后往前找最后一个 '}'，容忍尾部说明文字。
    let end = text.rfind('}')?;
    if end >= start {
        Some(&text[start..=end])
    } else {
        None
    }
}

/// 数字可能以字符串形式返回（"100.5"），统一转 f64。
fn as_f64(v: Option<&Value>) -> Option<f64> {
    match v? {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

/// 解析模型输出。支持扁平结构，也支持 `{"decision": {...}}` 嵌套。
pub fn parse_ai_decision(text: &str) -> Result<AiDecision, DecisionParseError> {
    let raw = extract_json(text).ok_or(DecisionParseError::NoJson)?;
    let root: Value = serde_json::from_str(raw)?;

    // 兼容嵌套 decision 字段。
    let obj = root
        .get("decision")
        .and_then(|d| d.as_object())
        .map(|_| root.get("decision").unwrap())
        .unwrap_or(&root);

    let action = obj
        .get("action")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    if action.is_empty() {
        return Err(DecisionParseError::MissingAction);
    }

    Ok(AiDecision {
        action,
        side: obj
            .get("side")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        entry: as_f64(obj.get("entry")),
        sl: as_f64(obj.get("sl")),
        tp1: as_f64(obj.get("tp1")),
        tp2: as_f64(obj.get("tp2")),
        reason: obj
            .get("reason")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        confidence: as_f64(obj.get("confidence")),
    })
}

/// 系统提示词：约束输出 JSON 与风控底线。
pub fn system_prompt() -> &'static str {
    "你是一个严格的加密货币价格行为交易助手。只根据给定的 K 线与历史经验卡决策，\
不预测无法证实的信息，不承诺收益。\n\
必须只输出一个 JSON 对象，不要输出多余文字，字段如下：\n\
{\"action\":\"place_limit|place_stop|modify|cancel|skip\",\"side\":\"long|short\",\
\"entry\":数字,\"sl\":数字,\"tp1\":数字,\"tp2\":数字,\"reason\":\"简短理由\",\"confidence\":0到1}\n\
规则：\n\
1) 仅在有明确价格行为依据时开仓；无把握用 skip。\n\
2) 做多时 entry 低于当前价、sl 低于 entry、tp1/tp2 高于 entry；做空反之。\n\
3) 盈亏比至少 1.0，tp2 不得劣于 tp1；止损距离要与 ATR 匹配。\n\
4) 你不能绕过止损、限额、熔断等风控；不要建议提币或对外转账。"
}

/// 构造用户提示词。
///
/// - `recent_bars`：已格式化的最近 K 线（建议 JSON/CSV 文本）；
/// - `cards`：检索到的相关经验卡（会被压缩成简短行）。
pub fn user_prompt(
    symbol: &str,
    cycle: &str,
    recent_bars: &str,
    cards: &[ExperienceCard],
) -> String {
    let mut out = String::new();
    out.push_str(&format!("标的：{symbol}，周期：{cycle}\n"));
    out.push_str("最近 K 线（时间,开,高,低,收,量）：\n");
    out.push_str(recent_bars);
    out.push('\n');

    if cards.is_empty() {
        out.push_str("历史经验卡：无。\n");
    } else {
        out.push_str("相关历史经验卡（仅供参考，勿照搬）：\n");
        for c in cards.iter().take(20) {
            let d = c
                .decision
                .as_ref()
                .map(|d| {
                    format!(
                        "{} {} entry={:.2} sl={:.2} tp1={:.2} tp2={:.2}",
                        d.action, d.side, d.entry, d.sl, d.tp1, d.tp2
                    )
                })
                .unwrap_or_else(|| "无价位".to_string());
            let r = c
                .result
                .as_ref()
                .and_then(|r| r.net_r.or(r.r))
                .map(|v| format!(" netR={v:.2}"))
                .unwrap_or_default();
            out.push_str(&format!("- [{}{}] {}{}\n", c.cycle, d, r, c.reason));
        }
    }
    out.push_str("\n请按系统要求只输出 JSON。");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_flat_json_with_fence() {
        let text = "```json\n{\"action\":\"place_limit\",\"side\":\"long\",\"entry\":100.1,\"sl\":99.0,\"tp1\":101.2,\"tp2\":102.4,\"reason\":\"突破回踩\"}\n```";
        let d = parse_ai_decision(text).unwrap();
        assert_eq!(d.action, "place_limit");
        assert!(d.is_long());
        assert_eq!(d.entry, Some(100.1));
        assert_eq!(d.tp2, Some(102.4));
        assert_eq!(d.reason, "突破回踩");
    }

    #[test]
    fn parses_nested_and_string_numbers() {
        let text = r#"前缀 {"decision":{"action":"place_stop","side":"sell","entry":"100","sl":"101","tp1":"98","tp2":"96"}} 后缀"#;
        let d = parse_ai_decision(text).unwrap();
        assert!(d.is_short());
        assert_eq!(d.sl, Some(101.0));
        assert_eq!(d.tp1, Some(98.0));
    }

    #[test]
    fn skip_and_missing_action() {
        let d = parse_ai_decision(r#"{"action":"skip","reason":"无信号"}"#).unwrap();
        assert!(!d.is_entry_action());
        assert!(parse_ai_decision(r#"{"side":"long"}"#).is_err());
        assert!(parse_ai_decision("no json here").is_err());
    }

    #[test]
    fn prompt_includes_cards() {
        let card = ExperienceCard::new("c1", "15m", "测试理由");
        let p = user_prompt("BTCUSDT", "15m", "1,2,3", &[card]);
        assert!(p.contains("BTCUSDT"));
        assert!(p.contains("测试理由"));
        assert!(system_prompt().contains("JSON"));
    }
}
