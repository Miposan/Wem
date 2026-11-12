//! ContextWindow 页面状态。
//!
//! 页面保存的是打开时的一份只读快照；滚动范围由实际渲染行数与可见行数
//! 决定。首次打开跟随尾部，用户向上滚动后停在当前位置。

use wem_protocol::context::ContextInspection;

#[derive(Default)]
pub struct ContextViewState {
    pub open: bool,
    pub inspection: Option<ContextInspection>,
    pub scroll: usize,
    pub content_rows: usize,
    pub viewport_rows: usize,
    follow_tail: bool,
}

impl ContextViewState {
    pub fn open(&mut self, inspection: ContextInspection) {
        self.open = true;
        self.inspection = Some(inspection);
        self.scroll = 0;
        self.content_rows = 0;
        self.viewport_rows = 0;
        self.follow_tail = true;
    }

    pub fn close(&mut self) {
        self.open = false;
        self.inspection = None;
        self.scroll = 0;
        self.content_rows = 0;
        self.viewport_rows = 0;
        self.follow_tail = false;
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
    use super::ContextViewState;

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
}
