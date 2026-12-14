//! 桌面 / 页面通知抽象（离线可测，默认 no-op）。
//!
//! `NotifySink` 由桌面壳（Tauri）实现并注入 `AppState`；CLI、测试与浏览器版默认使用
//! `NoopSink`，不改变现有行为。通知调用是 best-effort：开关关闭或 sink 为空时直接跳过，
//! sink 内部失败也不得影响交易 / 下单主流程。
//!
//! 原生 OS 通知插件（`tauri-plugin-notification`）当前离线 registry 不可用，未引入；
//! 桌面壳先通过 Tauri 事件把标题 / 正文 / 级别转发给前端，由前端浏览器 Notification 或
//! 页面内 toast 呈现。

use std::sync::Mutex;

use serde::{Deserialize, Serialize};

/// 通知级别。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NotifyLevel {
    /// 普通提示（已提交、撤单成功、连接恢复等）。
    Info,
    /// 警告（状态未知、部分成交、熔断等需人工留意）。
    Warn,
    /// 错误（风控拦截、撤单失败、委托被拒等）。
    Error,
}

impl NotifyLevel {
    /// 前端 toast 样式关键字（与 terminal.html 的 toast class 对齐）。
    pub fn kind(self) -> &'static str {
        match self {
            NotifyLevel::Info => "ok",
            NotifyLevel::Warn => "warn",
            NotifyLevel::Error => "err",
        }
    }
}

/// 通知出口：桌面壳实现为 Tauri 事件转发；其余环境为 no-op。
///
/// 方法保持同步：sink 内部只做线程安全的事件投递（fire-and-forget），不阻塞 axum handler。
pub trait NotifySink: Send + Sync + 'static {
    fn notify(&self, level: NotifyLevel, title: &str, body: &str);
}

/// 默认空实现：丢弃所有通知。
#[allow(dead_code)]
pub struct NoopSink;

impl NotifySink for NoopSink {
    fn notify(&self, _level: NotifyLevel, _title: &str, _body: &str) {}
}

/// 测试用记录 sink：按时间顺序保存 `(level, title, body)`，便于断言钩子是否触发。
#[allow(dead_code)]
pub struct RecordingSink {
    pub records: Mutex<Vec<(String, String, String)>>,
}

#[allow(dead_code)]
impl RecordingSink {
    pub fn new() -> Self {
        Self {
            records: Mutex::new(Vec::new()),
        }
    }

    pub fn snapshot(&self) -> Vec<(String, String, String)> {
        self.records.lock().unwrap().clone()
    }
}

impl Default for RecordingSink {
    fn default() -> Self {
        Self::new()
    }
}

impl NotifySink for RecordingSink {
    fn notify(&self, level: NotifyLevel, title: &str, body: &str) {
        self.records.lock().unwrap().push((
            format!("{level:?}"),
            title.to_string(),
            body.to_string(),
        ));
    }
}
