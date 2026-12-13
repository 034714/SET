//! 核心领域模型。对应 Python 中散落的数据结构（K 线、市场周期等）。

/// 一根 K 线。`time` 为秒级 Unix 时间（与 Python `sim/data.py` 一致）。
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Bar {
    pub time: i64,
    pub open: f64,
    pub high: f64,
    pub low: f64,
    pub close: f64,
    /// Python 字段名为 `tick_volume`（币安回放时为成交量）。
    pub volume: f64,
}

impl Bar {
    pub fn new(time: i64, open: f64, high: f64, low: f64, close: f64, volume: f64) -> Self {
        Self {
            time,
            open,
            high,
            low,
            close,
            volume,
        }
    }
}

/// 五类市场周期。标签必须与 Python `sim/config.py::CYCLES` 完全一致，
/// 因为提示词与经验卡按中文周期名检索。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Cycle {
    FastUp,
    FastDown,
    UpChannel,
    DownChannel,
    Range,
}

impl Cycle {
    pub const ALL: [Cycle; 5] = [
        Cycle::FastUp,
        Cycle::FastDown,
        Cycle::UpChannel,
        Cycle::DownChannel,
        Cycle::Range,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Cycle::FastUp => "极速上涨",
            Cycle::FastDown => "极速下跌",
            Cycle::UpChannel => "上涨通道",
            Cycle::DownChannel => "下跌通道",
            Cycle::Range => "震荡区间",
        }
    }

    pub fn from_label(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|c| c.label() == s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cycle_labels_match_python() {
        assert_eq!(Cycle::FastUp.label(), "极速上涨");
        assert_eq!(Cycle::FastDown.label(), "极速下跌");
        assert_eq!(Cycle::UpChannel.label(), "上涨通道");
        assert_eq!(Cycle::DownChannel.label(), "下跌通道");
        assert_eq!(Cycle::Range.label(), "震荡区间");
        assert_eq!(Cycle::from_label("震荡区间"), Some(Cycle::Range));
        assert_eq!(Cycle::from_label("不存在"), None);
    }
}
