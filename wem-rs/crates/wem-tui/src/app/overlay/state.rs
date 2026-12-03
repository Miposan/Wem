//! 居中浮层状态。浮层只描述当前打开的内容，不承载独立页面的数据。

use wem_protocol::wire::agent::rewind::RewindPoint;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverlayKind {
    Model,
    Help,
    Config,
    History,
    Rewind,
}

pub struct OverlayState {
    pub open: bool,
    pub kind: OverlayKind,
    pub selected: usize,
    pub history_filter: String,
    pub rewind_points: Vec<RewindPoint>,
}

impl OverlayState {
    pub fn new() -> Self {
        Self {
            open: false,
            kind: OverlayKind::Help,
            selected: 0,
            history_filter: String::new(),
            rewind_points: Vec::new(),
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
        // j/k 导航只留给无过滤位的列表（模型 / 快照）：有过滤位的列表
        // （历史搜索）里字符归过滤词——空过滤时也拿 j/k 导航的话，
        // 想搜以 j/k 开头的内容时第一个字符永远进不去
        KeyCode::Char('k') if bare && filter.is_none() => {
            *selected = selected.saturating_sub(1);
            true
        }
        KeyCode::Char('j') if bare && filter.is_none() => {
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
