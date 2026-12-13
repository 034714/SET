//! 公共行情接口（无需密钥）。

use set_core::model::Bar;

use crate::types::{ExchangeError, Symbol};

/// 行情数据提供者。各交易所实现该 trait 以屏蔽差异。
///
/// 当前仅在具体类型上使用（无需 `dyn` 与跨线程 Future 约束），因此允许
/// 直接使用 `async fn`；后续若需要 trait object，再改为 `async-trait`。
#[allow(async_fn_in_trait)]
pub trait MarketData {
    /// 拉取 K 线，按时间升序。`interval` 采用统一周期标识（1m/5m/15m/1h/...）。
    async fn klines(
        &self,
        symbol: &Symbol,
        interval: &str,
        limit: u32,
    ) -> Result<Vec<Bar>, ExchangeError>;

    /// 最新成交价。
    async fn last_price(&self, symbol: &Symbol) -> Result<f64, ExchangeError>;
}
