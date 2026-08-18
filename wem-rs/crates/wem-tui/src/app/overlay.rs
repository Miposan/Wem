//! Overlay — 居中浮层状态（会话恢复 / 模型选择 / 帮助 / 项目切换）
//!
//! 一个浮层容器四种内容（kind 决定按键路由与渲染）：
//! - Session：/resume 会话列表（scope 过滤 + 字符过滤 + d 删除）
//! - Model：/model 模型选择（数据源 agent.models）
//! - Help：? / /help 按键速查（只读）
//! - Project：/projects 项目切换（数据源 projects 聚合）
//!
//! 数据留在原处（resume_items / agent.models / projects），浮层只持选中索引与过滤词。

use wem_protocol::chat_room::ChatRoomSummary;
use wem_protocol::project::ProjectSummary;

/// 浮层内容类型
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverlayKind {
    /// /resume 会话列表
    Session,
    /// /model 模型选择
    Model,
    /// ? / /help 按键速查
    Help,
    /// /projects 项目切换
    Project,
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
    pub kind: OverlayKind,
    /// Session 列表范围（默认只看当前项目）
    pub scope: OverlayScope,
    /// Session 数据源（拉取后常驻；过滤视图按 title 即时计算）
    pub resume_items: Vec<ChatRoomSummary>,
    /// Project 数据源（/projects 聚合）
    pub projects: Vec<ProjectSummary>,
    /// 选中索引（基于过滤后的可见列表）
    pub selected: usize,
    /// Session 过滤词（title 子串匹配，大小写不敏感）
    pub filter: String,
    pub pending_resume: Option<String>,
    /// Session 浮层中按 d 删除的房间（tick 异步消费）
    pub pending_destroy: Option<String>,
    /// Project 浮层确认切换的目录（tick 异步消费）
    pub pending_switch_project: Option<String>,
    pub pending_resume_picker: bool,
    /// /projects 命令的懒打开（tick 异步拉聚合）
    pub pending_project_picker: bool,
    /// scope 切换后的懒重拉（Session 浮层，tick 异步消费）
    pub pending_scope_reload: bool,
    pub pending_new_session: bool,
    pub pending_stats: bool,
    pub pending_permissions: bool,
    pub pending_compact: bool,
    pub pending_diff: bool,
}

impl OverlayState {
    pub fn new() -> Self {
        Self {
            kind: OverlayKind::Session,
            scope: OverlayScope::Project,
            resume_items: Vec::new(),
            projects: Vec::new(),
            selected: 0,
            filter: String::new(),
            pending_resume: None,
            pending_destroy: None,
            pending_switch_project: None,
            pending_resume_picker: false,
            pending_project_picker: false,
            pending_scope_reload: false,
            pending_new_session: false,
            pending_stats: false,
            pending_permissions: false,
            pending_compact: false,
            pending_diff: false,
        }
    }

    /// 过滤后的会话可见列表（filter 空 = 全部）
    pub fn filtered_sessions(&self) -> Vec<&ChatRoomSummary> {
        let needle = self.filter.to_lowercase();
        self.resume_items
            .iter()
            .filter(|s| needle.is_empty() || s.title.to_lowercase().contains(&needle))
            .collect()
    }
}

impl Default for OverlayState {
    fn default() -> Self {
        Self::new()
    }
}
