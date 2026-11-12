//! 会话启动页状态。启动页是独立 screen，不与浮层共用选中项或过滤词。

use wem_protocol::session::SessionSummary;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LandingScope {
    Project,
    All,
}

pub struct LandingState {
    pub scope: LandingScope,
    pub sessions: Vec<SessionSummary>,
    pub selected: usize,
    pub filter: String,
    pub pending_reload: bool,
    pub pending_resume: Option<String>,
    pub pending_new_session: bool,
    pub confirm_delete: bool,
    pub pending_destroy: Option<String>,
}

impl LandingState {
    pub fn new() -> Self {
        Self {
            scope: LandingScope::Project,
            sessions: Vec::new(),
            selected: 0,
            filter: String::new(),
            pending_reload: false,
            pending_resume: None,
            pending_new_session: false,
            confirm_delete: false,
            pending_destroy: None,
        }
    }

    pub fn reset(&mut self) {
        self.scope = LandingScope::Project;
        self.selected = 0;
        self.filter.clear();
        self.pending_reload = true;
        self.pending_resume = None;
        self.pending_new_session = false;
        self.confirm_delete = false;
        self.pending_destroy = None;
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
