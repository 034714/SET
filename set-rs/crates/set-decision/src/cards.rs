//! 经验卡存储与管理（可视化/可删除/可备注/可归档）。
//!
//! 对应 Python `sim/cards.py` 的 JSONL 按周期分文件存储；这里补充 GUI 需要的
//! 管理操作：列出、删除、清空、编辑用户备注、归档。字段命名与 Python 卡片
//! （`decision` / `result` 嵌套）保持兼容，旧卡片可直接读取。

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// 卡片里的决策价位（与 Python `decision` 字段对应）。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct CardDecision {
    #[serde(default)]
    pub action: String,
    #[serde(default)]
    pub side: String,
    #[serde(default)]
    pub entry: f64,
    #[serde(default)]
    pub sl: f64,
    #[serde(default)]
    pub tp1: f64,
    #[serde(default)]
    pub tp2: f64,
}

/// 卡片里的结果（与 Python `result` 字段对应）。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct CardResult {
    #[serde(default)]
    pub outcome: String,
    #[serde(default, rename = "R")]
    pub r: Option<f64>,
    #[serde(default)]
    pub net_r: Option<f64>,
}

/// 一张经验卡。`note` 与 `archived` 是 Rust 侧新增的用户管理字段，
/// 旧 JSONL 没有时按默认值读取。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ExperienceCard {
    #[serde(default)]
    pub card_id: String,
    #[serde(default)]
    pub cycle: String,
    #[serde(default)]
    pub reason: String,
    /// 用户备注/说明（可在界面编辑）。
    #[serde(default)]
    pub note: String,
    /// 是否被归档（压缩/删除前的软删除）。
    #[serde(default)]
    pub archived: bool,
    #[serde(default)]
    pub created_time: i64,
    #[serde(default)]
    pub decision: Option<CardDecision>,
    #[serde(default)]
    pub result: Option<CardResult>,
}

impl ExperienceCard {
    pub fn new(
        card_id: impl Into<String>,
        cycle: impl Into<String>,
        reason: impl Into<String>,
    ) -> Self {
        Self {
            card_id: card_id.into(),
            cycle: cycle.into(),
            reason: reason.into(),
            note: String::new(),
            archived: false,
            created_time: 0,
            decision: None,
            result: None,
        }
    }
}

/// 经验卡仓库：按周期存为 `<cycle>.jsonl`。
#[derive(Debug, Clone)]
pub struct CardStore {
    dir: PathBuf,
}

impl CardStore {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn path_for(&self, cycle: &str) -> PathBuf {
        self.dir.join(format!("{}.jsonl", safe_filename(cycle)))
    }

    /// 读取某个周期；`cycle=None` 读取全部周期（含归档）。
    pub fn list(&self, cycle: Option<&str>, include_archived: bool) -> Vec<ExperienceCard> {
        let mut cards = Vec::new();
        let files: Vec<PathBuf> = match cycle {
            Some(c) => vec![self.path_for(c)],
            None => std::fs::read_dir(&self.dir)
                .into_iter()
                .flatten()
                .filter_map(|e| {
                    let p = e.ok()?.path();
                    (p.extension().and_then(|x| x.to_str()) == Some("jsonl")).then_some(p)
                })
                .collect(),
        };

        for path in files {
            if let Ok(text) = std::fs::read_to_string(&path) {
                for line in text.lines() {
                    let line = line.trim();
                    if line.is_empty() {
                        continue;
                    }
                    if let Ok(mut card) = serde_json::from_str::<ExperienceCard>(line) {
                        if !include_archived && card.archived {
                            continue;
                        }
                        // 以文件所在周期兜底，防止旧数据 cycle 为空。
                        if card.cycle.is_empty() {
                            card.cycle = path
                                .file_stem()
                                .and_then(|s| s.to_str())
                                .unwrap_or("")
                                .to_string();
                        }
                        cards.push(card);
                    }
                }
            }
        }
        cards.sort_by(|a, b| b.created_time.cmp(&a.created_time));
        cards
    }

    pub fn get(&self, card_id: &str) -> Option<ExperienceCard> {
        self.list(None, true)
            .into_iter()
            .find(|c| c.card_id == card_id)
    }

    /// 追加一张卡（按其 cycle 分文件）。
    pub fn add(&self, card: &ExperienceCard) -> std::io::Result<()> {
        std::fs::create_dir_all(&self.dir)?;
        let path = self.path_for(&card.cycle);
        let mut line = serde_json::to_string(card).unwrap_or_default();
        line.push('\n');
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)?;
        f.write_all(line.as_bytes())
    }

    /// 按 card_id 删除（从所有周期文件中移除）。返回是否删除成功。
    pub fn delete(&self, card_id: &str) -> bool {
        let mut changed = false;
        for path in self.all_files() {
            if self.rewrite_without(&path, |c| c.card_id != card_id) {
                changed = true;
            }
        }
        changed
    }

    /// 清空指定周期；`cycle=None` 清空全部卡片文件。
    pub fn clear(&self, cycle: Option<&str>) -> usize {
        let mut removed = 0;
        match cycle {
            Some(c) => {
                let p = self.path_for(c);
                if p.exists() {
                    if let Ok(text) = std::fs::read_to_string(&p) {
                        removed = text.lines().filter(|l| !l.trim().is_empty()).count();
                    }
                    let _ = std::fs::remove_file(p);
                }
            }
            None => {
                for p in self.all_files() {
                    if let Ok(text) = std::fs::read_to_string(&p) {
                        removed += text.lines().filter(|l| !l.trim().is_empty()).count();
                    }
                    let _ = std::fs::remove_file(p);
                }
            }
        }
        removed
    }

    /// 编辑用户备注。返回是否找到并更新。
    pub fn annotate(&self, card_id: &str, note: &str) -> bool {
        self.update(card_id, |c| c.note = note.to_string())
    }

    /// 归档/取消归档（软删除，可在界面恢复）。
    pub fn set_archived(&self, card_id: &str, archived: bool) -> bool {
        self.update(card_id, |c| c.archived = archived)
    }

    /// 修改 AI 原始理由（用户可校正记忆说明）。
    pub fn update_reason(&self, card_id: &str, reason: &str) -> bool {
        self.update(card_id, |c| c.reason = reason.to_string())
    }

    /// 卡片总数（不含归档）。
    pub fn count(&self) -> usize {
        self.list(None, false).len()
    }

    /// 按周期统计数量（不含归档）。
    pub fn count_by_cycle(&self) -> HashMap<String, usize> {
        let mut map = HashMap::new();
        for c in self.list(None, false) {
            *map.entry(c.cycle).or_default() += 1;
        }
        map
    }

    fn update<F: FnMut(&mut ExperienceCard)>(&self, card_id: &str, mut f: F) -> bool {
        for path in self.all_files() {
            let mut cards: Vec<ExperienceCard> = match read_all(&path) {
                Some(v) => v,
                None => continue,
            };
            let mut hit = false;
            for c in &mut cards {
                if c.card_id == card_id {
                    f(c);
                    hit = true;
                }
            }
            if hit {
                write_all(&path, &cards);
                return true;
            }
        }
        false
    }

    fn rewrite_without<F: Fn(&ExperienceCard) -> bool>(&self, path: &Path, keep: F) -> bool {
        let Some(cards) = read_all(path) else {
            return false;
        };
        let before = cards.len();
        let filtered: Vec<_> = cards.into_iter().filter(&keep).collect();
        if filtered.len() == before {
            return false;
        }
        write_all(path, &filtered);
        true
    }

    fn all_files(&self) -> Vec<PathBuf> {
        std::fs::read_dir(&self.dir)
            .into_iter()
            .flatten()
            .filter_map(|e| {
                let p = e.ok()?.path();
                (p.extension().and_then(|x| x.to_str()) == Some("jsonl")).then_some(p)
            })
            .collect()
    }
}

fn read_all(path: &Path) -> Option<Vec<ExperienceCard>> {
    let text = std::fs::read_to_string(path).ok()?;
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if let Ok(c) = serde_json::from_str::<ExperienceCard>(line) {
            out.push(c);
        }
    }
    Some(out)
}

fn write_all(path: &Path, cards: &[ExperienceCard]) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let mut text = String::new();
    for c in cards {
        if let Ok(s) = serde_json::to_string(c) {
            text.push_str(&s);
            text.push('\n');
        }
    }
    let tmp = path.with_extension("jsonl.tmp");
    let _ = std::fs::write(&tmp, text);
    // Windows 上 rename 不能覆盖已存在文件，先删除目标。
    let _ = std::fs::remove_file(path);
    let _ = std::fs::rename(&tmp, path);
}

/// 文件名安全化：去掉路径分隔符与空白（保留中文等 Unicode）。
fn safe_filename(cycle: &str) -> String {
    cycle
        .chars()
        .map(|ch| match ch {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            c if c.is_whitespace() => '_',
            c => c,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::sync::atomic::{AtomicUsize, Ordering};
    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    fn tmp_dir() -> PathBuf {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        // 线程名可能含 `::` 等 Windows 非法文件名字符，需清洗。
        let safe_thread: String = std::thread::current()
            .name()
            .unwrap_or("t")
            .chars()
            .map(|c| {
                if c.is_alphanumeric() || c == '_' || c == '-' {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let d = std::env::temp_dir().join(format!(
            "set_cards_{}_{}_{}",
            std::process::id(),
            n,
            safe_thread
        ));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn sample(id: &str, cycle: &str, r: f64) -> ExperienceCard {
        let mut c = ExperienceCard::new(id, cycle, "AI 理由");
        c.created_time = 1_700_000_000;
        c.result = Some(CardResult {
            outcome: "止盈".into(),
            r: Some(r),
            net_r: Some(r),
        });
        c
    }

    #[test]
    fn add_list_and_count() {
        let store = CardStore::new(tmp_dir());
        store.add(&sample("a", "震荡区间", 1.0)).unwrap();
        store.add(&sample("b", "极速上涨", -0.5)).unwrap();
        assert_eq!(store.count(), 2);
        assert_eq!(store.list(Some("震荡区间"), false).len(), 1);
        assert_eq!(store.count_by_cycle().get("极速上涨"), Some(&1));
    }

    #[test]
    fn annotate_and_reason_update() {
        let store = CardStore::new(tmp_dir());
        store.add(&sample("a", "震荡区间", 1.0)).unwrap();
        assert!(store.annotate("a", "这是我的备注"));
        assert!(store.update_reason("a", "修正后的理由"));
        let c = store.get("a").unwrap();
        assert_eq!(c.note, "这是我的备注");
        assert_eq!(c.reason, "修正后的理由");
    }

    #[test]
    fn delete_and_clear() {
        let store = CardStore::new(tmp_dir());
        store.add(&sample("a", "震荡区间", 1.0)).unwrap();
        store.add(&sample("b", "震荡区间", 0.5)).unwrap();
        assert!(store.delete("a"));
        assert_eq!(store.count(), 1);
        let removed = store.clear(Some("震荡区间"));
        assert_eq!(removed, 1);
        assert_eq!(store.count(), 0);
    }

    #[test]
    fn archive_hides_from_default_list() {
        let store = CardStore::new(tmp_dir());
        store.add(&sample("a", "震荡区间", 1.0)).unwrap();
        assert!(store.set_archived("a", true));
        assert_eq!(store.list(None, false).len(), 0);
        assert_eq!(store.list(None, true).len(), 1);
        assert!(store.set_archived("a", false));
        assert_eq!(store.count(), 1);
    }

    #[test]
    fn old_jsonl_without_note_loads() {
        let dir = tmp_dir();
        std::fs::write(
            dir.join("震荡区间.jsonl"),
            r#"{"card_id":"old","cycle":"震荡区间","reason":"x","decision":null,"result":null}"#,
        )
        .unwrap();
        let store = CardStore::new(&dir);
        let c = store.get("old").unwrap();
        assert_eq!(c.note, "");
        assert!(!c.archived);
    }

    #[test]
    fn safe_filename_strips_separators() {
        assert_eq!(safe_filename("a/b:c"), "a_b_c");
    }
}
