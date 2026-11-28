//! 上下文页面状态。
//!
//! 页面保存的是打开时的一份只读快照；滚动范围由实际渲染行数与可见行数
//! 决定。首次打开跟随尾部，用户向上滚动后停在当前位置。

use wem_protocol::wire::agent::context::ContextSnapshot;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ContextSection {
    #[default]
    Messages,
    Environment,
}

#[derive(Default)]
pub struct ContextViewState {
    pub open: bool,
    pub snapshot: Option<ContextSnapshot>,
    pub scroll: usize,
    pub content_rows: usize,
    pub viewport_rows: usize,
    pub section: ContextSection,
    /// 清空的两段确认态：第一击进入，第二击执行，其它键取消（对齐启动页删除确认）
    pub confirm_clear: bool,
    follow_tail: bool,
}

impl ContextViewState {
    pub fn open(&mut self, snapshot: ContextSnapshot) {
        self.open = true;
        self.snapshot = Some(snapshot);
        self.scroll = 0;
        self.content_rows = 0;
        self.viewport_rows = 0;
        self.section = ContextSection::Messages;
        self.confirm_clear = false;
        self.follow_tail = true;
    }

    pub fn close(&mut self) {
        self.open = false;
        self.snapshot = None;
        self.scroll = 0;
        self.content_rows = 0;
        self.viewport_rows = 0;
        self.section = ContextSection::Messages;
        self.confirm_clear = false;
        self.follow_tail = false;
    }

    pub fn set_section(&mut self, section: ContextSection) {
        if self.section != section {
            self.section = section;
            self.scroll = 0;
            self.follow_tail = false;
        }
    }

    pub fn next_section(&mut self) {
        let next = match self.section {
            ContextSection::Messages => ContextSection::Environment,
            ContextSection::Environment => ContextSection::Messages,
        };
        self.set_section(next);
    }

    pub fn prev_section(&mut self) {
        let previous = match self.section {
            ContextSection::Messages => ContextSection::Environment,
            ContextSection::Environment => ContextSection::Messages,
        };
        self.set_section(previous);
    }

    pub fn max_scroll(&self) -> usize {
        self.content_rows.saturating_sub(self.viewport_rows)
    }

    pub fn scroll_by(&mut self, lines: isize) {
        self.follow_tail = false;
        self.scroll = if lines < 0 {
            self.scroll.saturating_sub(lines.unsigned_abs())
        } else {
            self.scroll
                .saturating_add(lines as usize)
                .min(self.max_scroll())
        };
    }

    pub fn page_rows(&self) -> usize {
        self.viewport_rows.saturating_sub(1).max(1)
    }

    pub fn scroll_to_top(&mut self) {
        self.follow_tail = false;
        self.scroll = 0;
    }

    pub fn scroll_to_end(&mut self) {
        self.follow_tail = true;
        self.scroll = self.max_scroll();
    }

    pub(crate) fn sync_viewport(&mut self, content_rows: usize, viewport_rows: usize) {
        self.content_rows = content_rows;
        self.viewport_rows = viewport_rows;
        self.scroll = if self.follow_tail {
            self.max_scroll()
        } else {
            self.scroll.min(self.max_scroll())
        };
    }
}

#[cfg(test)]
mod tests {
    use super::{ContextSection, ContextViewState};

    #[test]
    fn keeps_scroll_inside_rendered_content() {
        let mut view = ContextViewState {
            content_rows: 30,
            viewport_rows: 10,
            ..Default::default()
        };

        view.scroll_by(-1);
        assert_eq!(view.scroll, 0);

        view.scroll_by(100);
        assert_eq!(view.scroll, 20);

        view.scroll_to_top();
        assert_eq!(view.scroll, 0);

        view.scroll_to_end();
        assert_eq!(view.scroll, 20);
    }

    #[test]
    fn first_layout_follows_tail_and_shrink_is_clamped() {
        let mut view = ContextViewState {
            follow_tail: true,
            ..Default::default()
        };
        view.sync_viewport(40, 12);
        assert_eq!(view.scroll, 28);

        view.scroll_by(-5);
        view.sync_viewport(34, 12);
        assert_eq!(view.scroll, 22);
    }

    #[test]
    fn section_switches_reset_scroll() {
        let mut view = ContextViewState {
            content_rows: 40,
            viewport_rows: 10,
            scroll: 12,
            ..Default::default()
        };
        view.next_section();
        assert_eq!(view.section, ContextSection::Environment);
        assert_eq!(view.scroll, 0);
        view.prev_section();
        assert_eq!(view.section, ContextSection::Messages);
    }
}
