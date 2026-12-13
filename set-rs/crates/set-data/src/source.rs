//! K 线数据源抽象与 CSV/内存实现。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use set_core::model::Bar;

/// 数据加载错误。
#[derive(Debug, thiserror::Error)]
pub enum DataError {
    #[error("读取文件失败: {0}")]
    Io(#[from] std::io::Error),
    #[error("CSV 解析失败: {0}")]
    Csv(#[from] csv::Error),
    #[error("CSV 第 {line} 行解析失败: {msg}")]
    CsvParse { line: usize, msg: String },
    #[error("缺少必需列: {0}")]
    MissingColumn(String),
    #[error("数据为空或没有有效 K 线")]
    Empty,
}

/// K 线数据源。
pub trait BarSource {
    /// 加载并返回按时间升序、去重后的 K 线。
    fn load(&self) -> Result<Vec<Bar>, DataError>;
}

/// 内存数据源（测试 / 回放）。
#[derive(Debug, Clone, Default)]
pub struct MemoryBarSource {
    bars: Vec<Bar>,
}

impl MemoryBarSource {
    pub fn new(bars: Vec<Bar>) -> Self {
        Self { bars }
    }
}

impl BarSource for MemoryBarSource {
    fn load(&self) -> Result<Vec<Bar>, DataError> {
        if self.bars.is_empty() {
            return Err(DataError::Empty);
        }
        Ok(sort_dedup(self.bars.clone()))
    }
}

/// CSV 文件数据源。
///
/// 表头列名兼容（大小写/空格不敏感）：
/// - 时间：`time` / `timestamp` / `date` / `datetime`
/// - 开高低收：`open` / `high` / `low` / `close`
/// - 成交量：`volume` / `tick_volume` / `vol`（可缺省，置 0）
///
/// 时间戳若大于 `1e11` 视为毫秒，自动除以 1000 转为秒（与 Python 口径一致）。
#[derive(Debug, Clone)]
pub struct CsvBarSource {
    path: PathBuf,
}

impl CsvBarSource {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl BarSource for CsvBarSource {
    fn load(&self) -> Result<Vec<Bar>, DataError> {
        let mut reader = csv::ReaderBuilder::new()
            .flexible(true)
            .has_headers(true)
            .from_path(&self.path)?;

        let headers: Vec<String> = reader
            .headers()?
            .iter()
            .map(|h| normalize_header(h))
            .collect();

        let idx = |names: &[&str]| -> Result<usize, DataError> {
            names
                .iter()
                .find_map(|n| headers.iter().position(|h| h == n))
                .ok_or_else(|| DataError::MissingColumn(names[0].to_string()))
        };

        let i_time = idx(&["time", "timestamp", "date", "datetime"])?;
        let i_open = idx(&["open"])?;
        let i_high = idx(&["high"])?;
        let i_low = idx(&["low"])?;
        let i_close = idx(&["close"])?;
        let i_vol = idx(&["volume", "tick_volume", "vol"]).ok();

        let mut raw: Vec<(i64, Bar)> = Vec::new();
        for (line_no, record) in reader.records().enumerate() {
            let record = record?;
            let get = |i: usize| -> Result<&str, DataError> {
                record.get(i).ok_or_else(|| DataError::CsvParse {
                    line: line_no + 2,
                    msg: format!("列索引 {i} 越界"),
                })
            };

            let time_raw = get(i_time)?;
            let open = parse_f64(get(i_open)?, line_no + 2, "open")?;
            let high = parse_f64(get(i_high)?, line_no + 2, "high")?;
            let low = parse_f64(get(i_low)?, line_no + 2, "low")?;
            let close = parse_f64(get(i_close)?, line_no + 2, "close")?;
            let volume = match i_vol {
                Some(i) => parse_f64(get(i)?, line_no + 2, "volume").unwrap_or(0.0),
                None => 0.0,
            };

            let time = parse_time(time_raw, line_no + 2)?;
            raw.push((time, Bar::new(time, open, high, low, close, volume)));
        }

        if raw.is_empty() {
            return Err(DataError::Empty);
        }

        // 毫秒 -> 秒：取首行判断（同一文件口径一致）。
        let ms = raw[0].0 > 100_000_000_000;
        let bars: Vec<Bar> = raw
            .into_iter()
            .map(|(mut t, mut b)| {
                if ms {
                    t /= 1000;
                    b.time = t;
                }
                b
            })
            .collect();

        Ok(sort_dedup(bars))
    }
}

fn normalize_header(h: &str) -> String {
    h.trim().to_ascii_lowercase().replace([' ', '-'], "_")
}

fn parse_f64(s: &str, line: usize, field: &str) -> Result<f64, DataError> {
    s.trim().parse::<f64>().map_err(|_| DataError::CsvParse {
        line,
        msg: format!("{field} 不是合法数字: {s:?}"),
    })
}

fn parse_time(s: &str, line: usize) -> Result<i64, DataError> {
    let s = s.trim();
    // 支持纯数字时间戳；ISO 日期时间（如 2024-01-01T00:00:00Z）暂不解析，
    // 后续可在此接入 chrono。
    s.parse::<i64>().map_err(|_| DataError::CsvParse {
        line,
        msg: format!("time 不是 Unix 时间戳: {s:?}"),
    })
}

/// 按时间升序；同一时间戳保留最后一根（与“后写入覆盖”的直觉一致）。
fn sort_dedup(mut bars: Vec<Bar>) -> Vec<Bar> {
    bars.sort_by_key(|b| b.time);
    let mut map: BTreeMap<i64, Bar> = BTreeMap::new();
    for b in bars {
        map.insert(b.time, b);
    }
    map.into_values().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn write_tmp(name: &str, content: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("set_data_test_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join(name);
        let mut f = std::fs::File::create(&p).unwrap();
        f.write_all(content.as_bytes()).unwrap();
        p
    }

    #[test]
    fn csv_seconds_sorted_and_volume_alias() {
        let csv = "time,open,high,low,close,tick_volume\n\
                   1700000000,100,101,99,100.5,10\n\
                   1700000900,100.5,102,100,101.5,20\n";
        let path = write_tmp("sec.csv", csv);
        let bars = CsvBarSource::new(&path).load().unwrap();
        assert_eq!(bars.len(), 2);
        assert_eq!(bars[0].time, 1700000000);
        assert_eq!(bars[0].close, 100.5);
        assert_eq!(bars[0].volume, 10.0);
        assert_eq!(bars[1].time, 1700000900);
    }

    #[test]
    fn csv_milliseconds_converted() {
        let csv = "timestamp,open,high,low,close,vol\n\
                   1700000000000,1,2,0.5,1.5,3\n";
        let path = write_tmp("ms.csv", csv);
        let bars = CsvBarSource::new(&path).load().unwrap();
        assert_eq!(bars[0].time, 1700000000);
        assert_eq!(bars[0].volume, 3.0);
    }

    #[test]
    fn csv_duplicate_time_keeps_last() {
        let csv = "time,open,high,low,close\n\
                   100,1,2,0.5,1.0\n\
                   100,1,2,0.5,1.2\n";
        let path = write_tmp("dup.csv", csv);
        let bars = CsvBarSource::new(&path).load().unwrap();
        assert_eq!(bars.len(), 1);
        assert_eq!(bars[0].close, 1.2);
    }

    #[test]
    fn missing_column_errors() {
        let csv = "time,open,high\n1,1,2\n";
        let path = write_tmp("bad.csv", csv);
        assert!(matches!(
            CsvBarSource::new(&path).load(),
            Err(DataError::MissingColumn(_))
        ));
    }

    #[test]
    fn memory_source_roundtrip() {
        let bars = vec![Bar::new(1, 1., 2., 0.5, 1.5, 0.)];
        let loaded = MemoryBarSource::new(bars).load().unwrap();
        assert_eq!(loaded[0].close, 1.5);
    }
}
