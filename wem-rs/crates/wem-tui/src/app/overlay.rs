//! 居中浮层状态。浮层只描述当前打开的内容，不承载独立页面的数据。

use wem_protocol::session::RewindPoint;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverlayKind {
    Model,
    Help,
    Config,
    History,
    Rewind,
}

#[derive(Debug, Clone)]
pub struct PendingRewind {
    pub point_id: String,
}

pub struct OverlayState {
    pub open: bool,
    pub kind: OverlayKind,
    pub selected: usize,
    pub history_filter: String,
    pub pending_stats: bool,
    pub pending_permissions: bool,
    pub pending_compact: bool,
    pub pending_diff: bool,
    pub rewind_points: Vec<RewindPoint>,
    pub pending_rewind: Option<PendingRewind>,
    pub pending_rewind_picker: bool,
}

impl OverlayState {
    pub fn new() -> Self {
        Self {
            open: false,
            kind: OverlayKind::Help,
            selected: 0,
            history_filter: String::new(),
            pending_stats: false,
            pending_permissions: false,
            pending_compact: false,
            pending_diff: false,
            rewind_points: Vec::new(),
            pending_rewind: None,
            pending_rewind_picker: false,
        }
    }

    pub fn open(&mut self, kind: OverlayKind) {
        self.kind = kind;
        self.open = true;
    }

    pub fn close(&mut self) {
        self.open = false;
    }

    pub fn filtered_history(&self, history: &[String]) -> Vec<usize> {
        let needle = self.history_filter.to_lowercase();
        history
            .iter()
            .enumerate()
            .rev()
            .filter(|(_, item)| fuzzy_contains(item, &needle))
            .map(|(index, _)| index)
            .collect()
    }
}

impl Default for OverlayState {
    fn default() -> Self {
        Self::new()
    }
}

pub(crate) fn fuzzy_contains(haystack: &str, needle_lower: &str) -> bool {
    needle_lower.is_empty() || haystack.to_lowercase().contains(needle_lower)
}

pub(crate) fn list_nav_key(
    key: crossterm::event::KeyEvent,
    selected: &mut usize,
    len: usize,
    filter: Option<&mut String>,
    reserved: &[char],
) -> bool {
    use crossterm::event::{KeyCode, KeyModifiers};

    let bare = !key
        .modifiers
        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
    let typing = filter.as_deref().is_some_and(|text| !text.is_empty());
    match key.code {
        KeyCode::Up => {
            *selected = selected.saturating_sub(1);
            true
        }
        KeyCode::Down => {
            if *selected + 1 < len {
                *selected += 1;
            }
            true
        }
        KeyCode::Char('k') if bare && !typing => {
            *selected = selected.saturating_sub(1);
            true
        }
        KeyCode::Char('j') if bare && !typing => {
            if *selected + 1 < len {
                *selected += 1;
            }
            true
        }
        KeyCode::Char(c) if bare && !typing && reserved.contains(&c) => false,
        KeyCode::Backspace => match filter {
            Some(text) => {
                text.pop();
                *selected = 0;
                true
            }
            None => false,
        },
        KeyCode::Char(_) if !bare => true,
        KeyCode::Char(c) => match filter {
            Some(text) => {
                text.push(c);
                *selected = 0;
                true
            }
            None => false,
        },
        _ => false,
    }
}
