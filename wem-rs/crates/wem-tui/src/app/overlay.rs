//! Overlay — 居中浮层状态（会话恢复 / 模型选择 / 帮助）
//!
//! 一个浮层容器三种内容（kind 决定按键路由与渲染）：
//! - Session：/resume 会话列表（scope 过滤 + 字符过滤 + d 删除）
//! - Model：/model 模型选择（数据源 agent.models）
//! - Help：? / /help 按键速查
//!
//! 数据留在原处（resume_items / agent.models），浮层只持选中索引与过滤词。

use wem_protocol::session::SessionSummary;

/// 浮层内容类型
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverlayKind {
    /// /resume 会话列表
    Session,
    /// /model 模型选择
    Model,
    /// ? / /help 按键速查
    Help,
    /// /config 模型配置表单（状态在 App.config_form，本枚举只管路由）
    Config,
    /// Ctrl+R 历史搜索（数据源 input.history）
    History,
    /// /rewind 编辑快照点列表（数据源 picker.snapshots）
    Rewind,
}

/// 快照点列表项（/rewind 浮层数据源）
#[derive(Debug, Clone)]
pub struct RewindItem {
    pub id: String,
    pub created_at: String,
    /// 涉及文件的绝对路径（展示用；过长的由渲染层截断）
    pub files: Vec<String>,
}

/// Session 浮层的列表范围（对齐 Codex 的 Cwd ↔ All；Tab 切换）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverlayScope {
    /// 只看当前项目的会话（working_dir 过滤）
    Project,
    /// 全部项目的会话
    All,
}

pub struct OverlayState {
    /// 浮层是否打开。**与运行状态正交**：浮层开着时回复可能仍在进行，
    /// 关掉浮层不该影响「轮次跑到哪了」。此前浮层开合用 AppPhase::Picking
    /// 表示，关浮层一律写成 Idle——运行中打开 /resume 再关掉，TUI 就以为
    /// 自己空闲了（footer 显示 ready、回车不再排队、Ctrl+C 变成退出）
    pub open: bool,
    pub kind: OverlayKind,
    /// Session 列表范围（默认只看当前项目）
    pub scope: OverlayScope,
    /// Session 数据源（拉取后常驻；过滤视图按 title 即时计算）
    pub resume_items: Vec<SessionSummary>,
    /// 选中索引（基于过滤后的可见列表）
    pub selected: usize,
    /// Session 过滤词（title 子串匹配，大小写不敏感）
    pub filter: String,
    /// History 浮层过滤词（Ctrl+R；子串匹配，大小写不敏感）
    pub history_filter: String,
    pub pending_resume: Option<String>,
    /// Session 浮层中按 d 删除的会话（tick 异步消费）
    pub pending_destroy: Option<String>,
    pub pending_resume_picker: bool,
    /// scope 切换后的懒重拉（Session 浮层，tick 异步消费）
    pub pending_scope_reload: bool,
    pub pending_new_session: bool,
    pub pending_stats: bool,
    pub pending_permissions: bool,
    pub pending_compact: bool,
    pub pending_diff: bool,
    /// /rewind 快照点列表（拉取后常驻）
    pub snapshots: Vec<RewindItem>,
    /// /rewind 选中后待执行的恢复（tick 异步消费）
    pub pending_rewind: Option<String>,
    /// /rewind 打开请求（tick 拉列表后开浮层）
    pub pending_rewind_picker: bool,
}

impl OverlayState {
    pub fn new() -> Self {
        Self {
            open: false,
            kind: OverlayKind::Session,
            scope: OverlayScope::Project,
            resume_items: Vec::new(),
            selected: 0,
            filter: String::new(),
            history_filter: String::new(),
            pending_resume: None,
            pending_destroy: None,
            pending_resume_picker: false,
            pending_scope_reload: false,
            pending_new_session: false,
            pending_stats: false,
            pending_permissions: false,
            pending_compact: false,
            pending_diff: false,
            snapshots: Vec::new(),
            pending_rewind: None,
            pending_rewind_picker: false,
        }
    }

    /// 打开浮层（kind 决定内容与按键路由）。选中项由调用方按需设置
    pub fn open(&mut self, kind: OverlayKind) {
        self.kind = kind;
        self.open = true;
    }

    /// 关闭浮层（运行状态不动——浮层与「回复是否进行中」是两件事）
    pub fn close(&mut self) {
        self.open = false;
    }

    /// 过滤后的会话可见列表（filter 空 = 全部）
    pub fn filtered_sessions(&self) -> Vec<&SessionSummary> {
        let needle = self.filter.to_lowercase();
        self.resume_items
            .iter()
            .filter(|s| fuzzy_contains(&s.title, &needle))
            .collect()
    }

    /// 历史搜索可见列表（原历史索引，逆序 = 最近优先；filter 空 = 全部）
    pub fn filtered_history(&self, history: &[String]) -> Vec<usize> {
        let needle = self.history_filter.to_lowercase();
        history
            .iter()
            .enumerate()
            .rev()
            .filter(|(_, h)| fuzzy_contains(h, &needle))
            .map(|(i, _)| i)
            .collect()
    }
}

impl Default for OverlayState {
    fn default() -> Self {
        Self::new()
    }
}

/// 子串匹配（大小写不敏感；needle 为空 = 恒真）。浮层过滤共用谓词：
/// 会话过滤 / 历史搜索 / config 选择层（filtered_pick_items）
pub(crate) fn fuzzy_contains(haystack: &str, needle_lower: &str) -> bool {
    needle_lower.is_empty() || haystack.to_lowercase().contains(needle_lower)
}

#[cfg(test)]
mod tests {
    use super::fuzzy_contains;

    #[test]
    fn fuzzy_contains_case_insensitive_and_empty() {
        assert!(fuzzy_contains("Hello Wem", ""));
        assert!(fuzzy_contains("Hello Wem", "hello"));
        assert!(fuzzy_contains("你好世界", "好世"));
        assert!(!fuzzy_contains("Hello", "xyz"));
    }
}
