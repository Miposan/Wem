//! 鼠标/滚轮操作（impl App 扩展）
//!
//! 滚轮滚动（跨 scroll + docs）、选区、点击折叠行展开。

use crate::app::App;
use crate::app::docs_state::DocsMode;

impl App {
    pub fn wheel_scroll(&mut self, up: bool) {
        if self.view == super::AppView::Docs {
            let delta = 3usize;
            if self.docs.mode == DocsMode::Edit {
                if up { self.docs.block_scroll = self.docs.block_scroll.saturating_sub(delta); }
                else { self.docs.block_scroll = self.docs.block_scroll.saturating_add(delta); }
                return;
            }
            if !self.docs.status.is_empty() {
                if up { self.docs.list_scroll = self.docs.list_scroll.saturating_sub(delta); }
                else { self.docs.list_scroll = self.docs.list_scroll.saturating_add(delta); }
            } else {
                let n = self.docs.children_docs().len();
                if up { self.docs.selected = self.docs.selected.saturating_sub(delta); }
                else if n > 0 { self.docs.selected = (self.docs.selected + delta).min(n - 1); }
            }
            return;
        }
        const WHEEL_LINES: usize = 3;
        if up { self.scroll.scroll_up(WHEEL_LINES); } else { self.scroll.scroll_down(WHEEL_LINES); }
    }

    pub fn selection_start(&mut self, col: u16, row: u16) { self.scroll.selection_start(col, row); }
    pub fn selection_update(&mut self, col: u16, row: u16) { self.scroll.selection_update(col, row); }
    pub fn selection_finish(&mut self) { self.scroll.selection_finish(); }

    pub fn handle_thinking_click(&mut self, row: u16) {
        if self.chat.toggle_thinking_at_row(row) { self.needs_redraw = true; }
    }
    pub fn handle_tool_click(&mut self, row: u16) {
        if self.chat.toggle_tool_at_row(row) { self.needs_redraw = true; }
    }
}
