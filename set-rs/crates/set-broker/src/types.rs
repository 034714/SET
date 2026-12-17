//! 订单、成交与账户类型。

/// 多空方向。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Side {
    Long,
    Short,
}

impl Side {
    pub fn sign(self) -> f64 {
        match self {
            Side::Long => 1.0,
            Side::Short => -1.0,
        }
    }
}

/// 订单类型。当前模拟引擎主要使用限价/止损（对应 Python 的 place_limit/place_stop）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OrderKind {
    Market,
    Limit,
    Stop,
}

impl OrderKind {
    pub fn as_str(self) -> &'static str {
        match self {
            OrderKind::Market => "market",
            OrderKind::Limit => "limit",
            OrderKind::Stop => "stop",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OrderStatus {
    Pending,
    PartiallyFilled,
    Filled,
    Canceled,
    Rejected,
}

/// 一笔订单。价格字段为 `None` 表示该订单不使用该价位（如市价单无 entry）。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Order {
    pub id: u64,
    pub symbol: String,
    pub side: Side,
    pub kind: OrderKind,
    pub qty: f64,
    pub entry: Option<f64>,
    pub sl: Option<f64>,
    pub tp1: Option<f64>,
    pub tp2: Option<f64>,
    pub status: OrderStatus,
    pub filled_qty: f64,
    pub avg_fill_price: f64,
    /// 创建时所在 K 线的秒级时间。
    pub created_time: i64,
}

impl Order {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        id: u64,
        symbol: impl Into<String>,
        side: Side,
        kind: OrderKind,
        qty: f64,
        entry: Option<f64>,
        sl: Option<f64>,
        tp1: Option<f64>,
        tp2: Option<f64>,
        created_time: i64,
    ) -> Self {
        Self {
            id,
            symbol: symbol.into(),
            side,
            kind,
            qty,
            entry,
            sl,
            tp1,
            tp2,
            status: OrderStatus::Pending,
            filled_qty: 0.0,
            avg_fill_price: 0.0,
            created_time,
        }
    }

    pub fn is_active(&self) -> bool {
        matches!(
            self.status,
            OrderStatus::Pending | OrderStatus::PartiallyFilled
        )
    }
}

/// 一次成交回报。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Fill {
    pub order_id: u64,
    pub symbol: String,
    pub side: Side,
    pub qty: f64,
    pub price: f64,
    pub fee: f64,
    pub time: i64,
}

/// 账户快照。`position_notional` 为当前持仓名义价值（绝对值）。
#[derive(Debug, Clone, Default)]
pub struct Account {
    pub cash: f64,
    pub equity: f64,
    pub realized_pnl_today: f64,
    pub position_notional: f64,
}

impl Account {
    /// 风控快照构造函数：本地纸面 / 交易所持仓口径都先汇总为持仓名义与当日已实现盈亏。
    pub fn new(position_notional: f64, realized_pnl_today: f64) -> Self {
        Self {
            cash: 0.0,
            equity: 0.0,
            realized_pnl_today,
            position_notional,
        }
    }
}
