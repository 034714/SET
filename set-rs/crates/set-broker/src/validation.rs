//! 下单前基础输入校验（纯函数，无网络、无状态依赖）。
//!
//! 与 [`crate::risk::RiskManager`] 分工：风控负责名义价值、持仓敞口与当日亏损限额；
//! 本模块只校验订单数量与价位本身是否合法（有限、为正、满足最小名义）。
//! 交易所粒度的价格/数量 tick 精度由适配层在联网规则确认后补齐。

/// 订单输入校验错误。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OrderInputError {
    /// 数量为 NaN 或 ±Infinity。
    NonFiniteQty,
    /// 数量小于等于 0。
    NonPositiveQty,
    /// 价位为 NaN 或 ±Infinity。
    NonFinitePrice,
    /// 限价 / 止损触发价小于等于 0。
    NonPositivePrice,
    /// 订单名义价值（价格 × 数量）低于允许的最小名义。
    NotionalBelowMin,
}

/// 校验下单数量与价位。
///
/// - `qty`：下单数量，必须有限且大于 0。
/// - `entry`：限价 / 止损触发价；市价单传 `None`，跳过价位与名义校验。
/// - `min_notional`：允许的最小订单名义价值；传 `<= 0` 表示不校验名义。
pub fn validate_order_inputs(
    qty: f64,
    entry: Option<f64>,
    min_notional: f64,
) -> Result<(), OrderInputError> {
    if !qty.is_finite() {
        return Err(OrderInputError::NonFiniteQty);
    }
    if qty <= 0.0 {
        return Err(OrderInputError::NonPositiveQty);
    }
    if let Some(price) = entry {
        if !price.is_finite() {
            return Err(OrderInputError::NonFinitePrice);
        }
        if price <= 0.0 {
            return Err(OrderInputError::NonPositivePrice);
        }
        if min_notional > 0.0 {
            let notional = qty * price;
            if notional < min_notional {
                return Err(OrderInputError::NotionalBelowMin);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn valid_limit_order_passes() {
        assert!(validate_order_inputs(0.5, Some(100.0), 10.0).is_ok());
    }

    #[test]
    fn market_order_without_price_passes() {
        assert!(validate_order_inputs(1.0, None, 10.0).is_ok());
    }

    #[test]
    fn rejects_non_finite_qty() {
        assert_eq!(
            validate_order_inputs(f64::NAN, Some(100.0), 0.0),
            Err(OrderInputError::NonFiniteQty)
        );
        assert_eq!(
            validate_order_inputs(f64::INFINITY, Some(100.0), 0.0),
            Err(OrderInputError::NonFiniteQty)
        );
    }

    #[test]
    fn rejects_non_positive_qty() {
        assert_eq!(
            validate_order_inputs(0.0, Some(100.0), 0.0),
            Err(OrderInputError::NonPositiveQty)
        );
        assert_eq!(
            validate_order_inputs(-0.2, Some(100.0), 0.0),
            Err(OrderInputError::NonPositiveQty)
        );
    }

    #[test]
    fn rejects_non_finite_price() {
        assert_eq!(
            validate_order_inputs(0.5, Some(f64::NAN), 0.0),
            Err(OrderInputError::NonFinitePrice)
        );
    }

    #[test]
    fn rejects_non_positive_price() {
        assert_eq!(
            validate_order_inputs(0.5, Some(0.0), 0.0),
            Err(OrderInputError::NonPositivePrice)
        );
        assert_eq!(
            validate_order_inputs(0.5, Some(-1.0), 0.0),
            Err(OrderInputError::NonPositivePrice)
        );
    }

    #[test]
    fn rejects_notional_below_minimum() {
        // 0.01 × 100 = 1.0，低于最小名义 10.0。
        assert_eq!(
            validate_order_inputs(0.01, Some(100.0), 10.0),
            Err(OrderInputError::NotionalBelowMin)
        );
    }

    #[test]
    fn min_notional_disabled_when_non_positive() {
        assert!(validate_order_inputs(0.01, Some(100.0), 0.0).is_ok());
        assert!(validate_order_inputs(0.01, Some(100.0), -1.0).is_ok());
    }
}
