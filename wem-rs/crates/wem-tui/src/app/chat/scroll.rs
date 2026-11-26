//! ScrollState — 滚动 + 鼠标选区状态

use ratatui::layout::Rect;

use crate::ui::base::selection::SelectionState;

pub struct ScrollState {
    pub offset: usize,
    pub auto_follow: bool,
    /// 上一帧渲染出的总行数（前插历史时用来把新增行数补进 offset）
    pub last_total: usize,
    /// 前插历史前的总行数：非空表示下一帧要把差额补进 offset，视图停在原内容
    pub anchor_before: Option<usize>,

    // 鼠标选区
    pub selection: SelectionState,
    pub pending_copy: bool,
    pub copied_text: Option<String>,
    pub chat_area: Rect,
    pub jump_to_bottom_btn: Option<Rect>,
}

impl ScrollState {
    pub fn new() -> Self {
        Self {
            offset: 0,
            auto_follow: true,
            last_total: 0,
            anchor_before: None,
            selection: Default::default(),
            pending_copy: false,
            copied_text: None,
            chat_area: Rect::default(),
            jump_to_bottom_btn: None,
        }
    }

    /// 向上翻看（更老内容）
    pub fn scroll_up(&mut self, lines: usize) {
        self.offset = self.offset.saturating_sub(lines);
        self.auto_follow = false;
    }

    /// 向下翻看（更新内容）
    pub fn scroll_down(&mut self, lines: usize) {
        self.offset = self.offset.saturating_add(lines);
    }

    /// 跳到最早（offset 0 = 内容顶端；渲染侧钳位，越界无害）
    pub fn scroll_to_top(&mut self) {
        self.offset = 0;
        self.auto_follow = false;
    }

    /// 跳到最新（贴底：渲染侧把 offset 钳到 max_scroll，且此后跟随新内容）
    pub fn scroll_to_bottom(&mut self) {
        self.auto_follow = true;
    }

    /// 终端 cell → (绝对视觉行, 列相对聊天区)
    pub fn selection_pos(&self, col: u16, row: u16) -> Option<(usize, u16)> {
        let ca = self.chat_area;
        if row < ca.y || row >= ca.y + ca.height {
            return None;
        }
        let abs = self.offset + (row - ca.y) as usize;
        Some((abs, col.saturating_sub(ca.x)))
    }

    pub fn selection_start(&mut self, col: u16, row: u16) {
        if let Some((abs, crel)) = self.selection_pos(col, row) {
            self.selection.start(abs, crel);
        }
    }

    pub fn selection_update(&mut self, col: u16, row: u16) {
        if let Some((abs, crel)) = self.selection_pos(col, row) {
            self.selection.update(abs, crel);
        }
    }

    pub fn selection_finish(&mut self) {
        self.selection.finish();
        if self.selection.has_selection() {
            self.pending_copy = true;
        }
    }
}

impl Default for ScrollState {
    fn default() -> Self {
        Self::new()
    }
}
