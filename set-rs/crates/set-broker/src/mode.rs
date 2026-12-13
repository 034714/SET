//! 交易模式：回测 / 模拟盘 / 实盘。
//!
//! 实盘（[`TradingMode::Live`]）必须由用户在界面显式切换并二次确认；
//! 回测与模拟盘不会向交易所发送任何真实订单。

/// 运行模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TradingMode {
    /// 历史数据回测，不接行情、不下单。
    Backtest,
    /// 实时行情 + 模拟撮合（PaperBroker），不发送真实订单。
    Paper,
    /// 真实交易所下单（需密钥、显式开启与二次确认）。
    Live,
}

impl TradingMode {
    pub fn as_str(self) -> &'static str {
        match self {
            TradingMode::Backtest => "backtest",
            TradingMode::Paper => "paper",
            TradingMode::Live => "live",
        }
    }

    pub fn from_str(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "backtest" | "bt" => Some(TradingMode::Backtest),
            "paper" | "sim" | "simulate" => Some(TradingMode::Paper),
            "live" | "real" => Some(TradingMode::Live),
            _ => None,
        }
    }

    /// 是否允许真实下单（仅 Live）。
    pub fn allows_real_orders(self) -> bool {
        matches!(self, TradingMode::Live)
    }

    /// 是否使用实时行情。
    pub fn uses_live_market_data(self) -> bool {
        matches!(self, TradingMode::Paper | TradingMode::Live)
    }
}

/// 切换到实盘的确认强度。
///
/// 用户可在设置里选择：
/// - [`LiveConfirm::None`]：不弹二次确认（仍需手动切换模式；熔断与密钥安全保留）；
/// - [`LiveConfirm::Single`]：一次明确确认（默认）；
/// - [`LiveConfirm::Double`]：两次确认（最保守）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LiveConfirm {
    None,
    Single,
    Double,
}

impl Default for LiveConfirm {
    fn default() -> Self {
        LiveConfirm::Single
    }
}

impl LiveConfirm {
    pub fn as_str(self) -> &'static str {
        match self {
            LiveConfirm::None => "none",
            LiveConfirm::Single => "single",
            LiveConfirm::Double => "double",
        }
    }

    pub fn from_str(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "none" | "off" | "0" => Some(LiveConfirm::None),
            "single" | "one" | "1" => Some(LiveConfirm::Single),
            "double" | "two" | "2" => Some(LiveConfirm::Double),
            _ => None,
        }
    }

    /// 是否需要第二次确认。
    pub fn requires_second_confirm(self) -> bool {
        matches!(self, LiveConfirm::Double)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_and_permissions() {
        assert_eq!(TradingMode::from_str("paper"), Some(TradingMode::Paper));
        assert_eq!(TradingMode::from_str("live"), Some(TradingMode::Live));
        assert_eq!(TradingMode::from_str("nope"), None);
        assert!(!TradingMode::Backtest.allows_real_orders());
        assert!(!TradingMode::Paper.allows_real_orders());
        assert!(TradingMode::Live.allows_real_orders());
        assert!(TradingMode::Paper.uses_live_market_data());
        assert!(!TradingMode::Backtest.uses_live_market_data());
    }

    #[test]
    fn live_confirm_levels() {
        assert_eq!(LiveConfirm::default(), LiveConfirm::Single);
        assert!(!LiveConfirm::None.requires_second_confirm());
        assert!(!LiveConfirm::Single.requires_second_confirm());
        assert!(LiveConfirm::Double.requires_second_confirm());
        assert_eq!(LiveConfirm::from_str("double"), Some(LiveConfirm::Double));
        assert_eq!(LiveConfirm::from_str("off"), Some(LiveConfirm::None));
    }
}
