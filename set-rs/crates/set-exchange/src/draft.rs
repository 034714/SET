//! 信号 → 合约订单草稿（不触网）与交易所私有交易能力枚举。
//!
//! 统一策略信号只能在本层映射为 [`OrderDraft`]：草稿携带方向、数量、价格、是否
//! 平仓减仓、客户端单号与信号元数据，但**不发送任何网络请求**，也不持有签名凭据。
//! 真实合约下单必须由 Web 层在凭据交易开关、人工二次确认、风控闸门与幂等校验全部
//! 通过后，通过既有手动 handler 提交；信号层不得绕过这些路径直接调用私有下单接口。

use serde::{Deserialize, Serialize};

use crate::types::ExchangeError;

/// 改单能力分类。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AmendCapability {
    /// 交易所原生支持修改挂单（OKX）。
    Native,
    /// 无原生改单，降级为撤销旧单 + 下新单（Binance / Gate）。
    DegradedCancelReplace,
    /// 不支持改单。
    #[default]
    Unsupported,
}

/// 各交易所私有合约交易能力；未列出 / 未适配的交易所全部为 `false`，后端不得宣称可交易。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ExchangeCapabilities {
    /// 提交限价 / 市价合约订单。
    pub place_order: bool,
    /// 撤销挂单。
    pub cancel: bool,
    /// 改单能力（原生 / 降级 / 不支持）。
    pub amend: AmendCapability,
    /// 触发单（条件单）支持状态。
    pub trigger: bool,
    /// 按客户端单号反查订单。
    pub client_id_lookup: bool,
}

impl ExchangeCapabilities {
    /// 是否支持私有合约交易（至少可下单）。
    pub fn supports_private_trading(&self) -> bool {
        self.place_order
    }
}

/// 订单草稿携带的信号元数据（复盘 / 日志用；不参与交易所签名）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SignalMetaDraft {
    /// `ema` / `rule` / `ai`。
    pub source: String,
    /// 模型名称（仅 AI 来源）。
    pub model: Option<String>,
    /// 置信度（0~1，可选）。
    pub confidence: Option<f64>,
    /// 信号理由。
    pub reason: String,
    /// 信号生成时间（秒）。
    pub created_at: i64,
    /// 有效期截止时间（秒）。
    pub expires_at: Option<i64>,
}

/// 合约订单草稿：由统一信号映射得到；**不发送网络请求**。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OrderDraft {
    /// 交易所短码（binance / gate / okx / local 等）。
    pub exchange: String,
    /// 合约 / 交易对规范字符串。
    pub symbol: String,
    /// 交易所侧方向：`BUY` / `SELL`。
    pub side: String,
    pub qty: f64,
    /// 委托价格；`None` 表示市价。
    pub price: Option<f64>,
    /// 是否仅平仓减仓。
    pub reduce_only: bool,
    pub client_order_id: Option<String>,
    /// 信号元数据。
    pub signal: SignalMetaDraft,
}

/// 返回某交易所的私有合约能力；未知 / 未适配交易所全部为不支持。
///
/// 口径：
/// - Binance：下单 / 撤单 / 触发单 / 单号反查；改单为撤旧 + 下新降级。
/// - Gate：下单 / 撤单；改单降级；触发单与单号反查不支持。
/// - OKX：下单 / 撤单 / 原生改单 / 单号反查；触发单不支持。
pub fn capabilities(exchange: &str) -> ExchangeCapabilities {
    match exchange.trim().to_ascii_lowercase().as_str() {
        "binance" => ExchangeCapabilities {
            place_order: true,
            cancel: true,
            amend: AmendCapability::DegradedCancelReplace,
            trigger: true,
            client_id_lookup: true,
        },
        "gate" => ExchangeCapabilities {
            place_order: true,
            cancel: true,
            amend: AmendCapability::DegradedCancelReplace,
            trigger: false,
            client_id_lookup: false,
        },
        "okx" => ExchangeCapabilities {
            place_order: true,
            cancel: true,
            amend: AmendCapability::Native,
            trigger: false,
            client_id_lookup: true,
        },
        _ => ExchangeCapabilities::default(),
    }
}

/// 构造订单草稿并做基础合法性校验；草稿不触网、不含凭据。
pub fn make_draft(
    exchange: impl Into<String>,
    symbol: impl Into<String>,
    side: &str,
    qty: f64,
    price: Option<f64>,
    reduce_only: bool,
    client_order_id: Option<String>,
    signal: SignalMetaDraft,
) -> Result<OrderDraft, ExchangeError> {
    let exchange = exchange.into();
    let symbol = symbol.into();
    if symbol.trim().is_empty() {
        return Err(ExchangeError::Invalid("交易对不能为空".to_string()));
    }
    if side != "BUY" && side != "SELL" {
        return Err(ExchangeError::Invalid(format!("非法方向: {side}")));
    }
    if !qty.is_finite() || qty <= 0.0 {
        return Err(ExchangeError::Invalid(format!("非法数量: {qty}")));
    }
    if let Some(price) = price {
        if !price.is_finite() || price <= 0.0 {
            return Err(ExchangeError::Invalid(format!("非法价格: {price}")));
        }
    }
    Ok(OrderDraft {
        exchange,
        symbol,
        side: side.to_string(),
        qty,
        price,
        reduce_only,
        client_order_id,
        signal,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn meta(source: &str) -> SignalMetaDraft {
        SignalMetaDraft {
            source: source.to_string(),
            model: Some("model-x".to_string()),
            confidence: Some(0.75),
            reason: "测试信号".to_string(),
            created_at: 1_700_000_000,
            expires_at: Some(1_700_000_900),
        }
    }

    #[test]
    fn capability_matrix_matches_client_methods() {
        let b = capabilities("binance");
        assert!(b.place_order && b.cancel && b.trigger && b.client_id_lookup);
        assert_eq!(b.amend, AmendCapability::DegradedCancelReplace);

        let g = capabilities("gate");
        assert!(g.place_order && g.cancel);
        assert!(!g.trigger && !g.client_id_lookup);
        assert_eq!(g.amend, AmendCapability::DegradedCancelReplace);

        let o = capabilities("okx");
        assert!(o.place_order && o.cancel && o.client_id_lookup);
        assert!(!o.trigger);
        assert_eq!(o.amend, AmendCapability::Native);
    }

    #[test]
    fn unsupported_exchange_reports_no_private_trading() {
        let c = capabilities("bybit");
        assert!(!c.supports_private_trading());
        assert!(!c.place_order && !c.cancel && !c.trigger && !c.client_id_lookup);
        assert_eq!(c.amend, AmendCapability::Unsupported);

        let empty = capabilities("");
        assert!(!empty.supports_private_trading());
    }

    #[test]
    fn draft_preserves_fields_and_metadata() {
        let draft = make_draft(
            "binance",
            "BTCUSDT",
            "BUY",
            0.1,
            Some(100.0),
            false,
            Some("set-1".to_string()),
            meta("ai"),
        )
        .unwrap();
        assert_eq!(draft.side, "BUY");
        assert_eq!(draft.qty, 0.1);
        assert_eq!(draft.price, Some(100.0));
        assert!(!draft.reduce_only);
        assert_eq!(draft.signal.source, "ai");
        assert_eq!(draft.signal.model, Some("model-x".to_string()));
        assert!(draft.signal.expires_at.is_some());
    }

    #[test]
    fn draft_rejects_invalid_qty_price_side() {
        assert!(make_draft(
            "binance",
            "BTCUSDT",
            "BUY",
            0.0,
            None,
            false,
            None,
            meta("ema")
        )
        .is_err());
        assert!(make_draft(
            "binance",
            "BTCUSDT",
            "BUY",
            f64::NAN,
            None,
            false,
            None,
            meta("ema")
        )
        .is_err());
        assert!(make_draft(
            "binance",
            "BTCUSDT",
            "BUY",
            0.1,
            Some(-1.0),
            false,
            None,
            meta("ema"),
        )
        .is_err());
        assert!(make_draft(
            "binance",
            "BTCUSDT",
            "LONG",
            0.1,
            None,
            false,
            None,
            meta("ema")
        )
        .is_err());
        assert!(make_draft("binance", "", "BUY", 0.1, None, false, None, meta("ema")).is_err());
    }
}
