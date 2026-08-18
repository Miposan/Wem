//! SessionPicker — 会话管理状态（/resume/new/stats）
//!
//! /resume 会话列表选择 + /new /stats 的 pending 标记。

use wem_protocol::chat_room::ChatRoomSummary;

pub struct SessionPicker {
    pub resume_items: Vec<ChatRoomSummary>,
    pub resume_selected: usize,
    pub pending_resume: Option<String>,
    pub pending_resume_picker: bool,
    pub pending_new_session: bool,
    pub pending_stats: bool,
    pub pending_permissions: bool,
    pub pending_compact: bool,
    pub pending_diff: bool,
}

impl SessionPicker {
    pub fn new() -> Self {
        Self {
            resume_items: Vec::new(),
            resume_selected: 0,
            pending_resume: None,
            pending_resume_picker: false,
            pending_new_session: false,
            pending_stats: false,
            pending_permissions: false,
            pending_compact: false,
            pending_diff: false,
        }
    }
}

impl Default for SessionPicker {
    fn default() -> Self {
        Self::new()
    }
}
