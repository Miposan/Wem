//! 会话启动页状态。启动页是独立 screen，不与浮层共用选中项或过滤词。

use wem_protocol::wire::agent::session::SessionSummary;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LandingScope {
    Folder,
    All,
}

pub struct LandingState {
    pub scope: LandingScope,
    pub sessions: Vec<SessionSummary>,
    pub selected: usize,
    pub filter: String,
    pub confirm_delete: bool,
}

impl LandingState {
    pub fn new() -> Self {
        Self {
            scope: LandingScope::Folder,
            sessions: Vec::new(),
            selected: 0,
            filter: String::new(),
            confirm_delete: false,
        }
    }

    pub fn reset(&mut self) {
        self.scope = LandingScope::Folder;
        self.selected = 0;
        self.filter.clear();
        self.confirm_delete = false;
    }

    pub fn filtered_sessions(&self) -> Vec<&SessionSummary> {
        let needle = self.filter.to_lowercase();
        self.sessions
            .iter()
            .filter(|session| needle.is_empty() || session.title.to_lowercase().contains(&needle))
            .collect()
    }
}

impl Default for LandingState {
    fn default() -> Self {
        Self::new()
    }
}
