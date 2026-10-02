//! 鼠标/滚轮操作（impl App 扩展）
//!
//! 滚轮滚动（跨 scroll + docs）、选区、点击折叠行展开。

use crate::app::docs_state::DocsMode;
use crate::app::{App, Modal};

impl App {
    pub fn wheel_scroll(&mut self, up: bool) {
        // 滚轮归属与按键同一判据：浮层里滚列表，审批 / 提问卡是静态选择
        //（滚轮无效，也不该滚到背后的聊天流）
        match self.modal() {
            Some(Modal::Picker) => {
                self.overlay_wheel(up);
                return;
            }
            Some(_) => return,
            None => {}
        }
        if self.view == super::AppView::Docs {
            let delta = 3usize;
            if self.docs.mode == DocsMode::Edit {
                if up {
                    self.docs.block_scroll = self.docs.block_scroll.saturating_sub(delta);
                } else {
                    self.docs.block_scroll = self.docs.block_scroll.saturating_add(delta);
                }
                return;
            }
            if !self.docs.status.is_empty() {
                if up {
                    self.docs.status_scroll = self.docs.status_scroll.saturating_sub(delta);
                } else {
                    self.docs.status_scroll = self.docs.status_scroll.saturating_add(delta);
                }
            } else {
                let n = self.docs.children_docs().len();
                if up {
                    self.docs.selected = self.docs.selected.saturating_sub(delta);
                } else if n > 0 {
                    self.docs.selected = (self.docs.selected + delta).min(n - 1);
                }
            }
            return;
        }
        // 滚轮与键盘滚动键共用同一分派（主视图聊天区 / 子 agent 视图 /
        // 任务视图各滚自己的）
        const WHEEL_LINES: u16 = 3;
        if up {
            self.scroll_up_view(WHEEL_LINES);
        } else {
            self.scroll_down_view(WHEEL_LINES);
        }
    }

    /// 浮层里的滚轮：移动列表选中项。三个列表（会话 / 模型 / 历史 / 快照）
    /// 共用 picker.selected；配置表单与帮助是静态内容，滚轮不动
    fn overlay_wheel(&mut self, up: bool) {
        const DELTA: usize = 3;
        let n = match self.picker.kind {
            super::OverlayKind::Session => self.picker.filtered_sessions().len(),
            super::OverlayKind::Model => self.agent.models.len(),
            super::OverlayKind::History => self.picker.filtered_history(&self.input.history).len(),
            super::OverlayKind::Rewind => self.picker.snapshots.len(),
            super::OverlayKind::Config | super::OverlayKind::Help => return,
        };
        if n == 0 {
            return;
        }
        if up {
            self.picker.selected = self.picker.selected.saturating_sub(DELTA);
        } else {
            self.picker.selected = (self.picker.selected + DELTA).min(n - 1);
        }
        self.needs_redraw = true;
    }

    /// 左键按下：记落点（点击 vs 拖选用）并起选区。只在 Chat 视图、无模态
    /// 时——任务视图是纯文本流（active_scroll_mut 返回 None，天然无选区）
    pub fn mouse_press(&mut self, col: u16, row: u16) {
        if !self.input_editable() || self.view != super::AppView::Chat {
            return;
        }
        if let Some(s) = self.active_scroll_mut() {
            s.mouse_down = Some((col, row));
            s.selection_start(col, row);
        }
    }

    pub fn mouse_drag(&mut self, col: u16, row: u16) {
        if !self.input_editable() || self.view != super::AppView::Chat {
            return;
        }
        self.selection_update(col, row);
    }

    /// 左键抬起：收选区（拖选即复制），返回是否「点击」（位移 ≤2 格）。
    /// 点击分派见 click_at
    pub fn mouse_release(&mut self, col: u16, row: u16) -> bool {
        let is_click = match self.active_scroll_mut() {
            Some(s) => {
                let is_click = s
                    .mouse_down
                    .take()
                    .map(|(dc, dr)| {
                        (dc as isize - col as isize).abs() <= 2
                            && (dr as isize - row as isize).abs() <= 2
                    })
                    .unwrap_or(false);
                if is_click {
                    s.selection.clear();
                }
                s.selection_finish();
                is_click
            }
            None => false,
        };
        if is_click && self.input_editable() {
            self.click_at(col, row);
        }
        is_click
    }

    /// 单击分派：执行单元条 → 跳到底按钮 → 折叠行。后两处只在「真的画过的
    /// 视图」里命中——任务视图没有折叠行也没有跳底按钮，主对话停画之后残留
    /// 在状态里的行号不该再被点到（此前会展开看不见的折叠行）
    fn click_at(&mut self, col: u16, row: u16) {
        if let Some(target) = self.units.hit_test(col, row) {
            self.units.set_observe(target);
            self.needs_redraw = true;
            return;
        }
        // 任务视图：纯文本流，没有折叠行也没有跳底按钮
        if matches!(self.units.observe, super::ObserveTarget::Task(_)) {
            return;
        }
        // 跳到底按钮只画在主视图上
        if matches!(self.units.observe, super::ObserveTarget::Main)
            && let Some(btn) = self.main.scroll.jump_to_bottom_btn
            && col >= btn.x
            && col < btn.x + btn.width
            && row >= btn.y
            && row < btn.y + btn.height
        {
            self.main.scroll.auto_follow = true;
            self.needs_redraw = true;
            return;
        }
        self.handle_thinking_click(row);
        self.handle_tool_click(row);
    }

    pub fn selection_start(&mut self, col: u16, row: u16) {
        if let Some(s) = self.active_scroll_mut() {
            s.selection_start(col, row);
        }
    }
    pub fn selection_update(&mut self, col: u16, row: u16) {
        if let Some(s) = self.active_scroll_mut() {
            s.selection_update(col, row);
        }
    }
    pub fn selection_finish(&mut self) {
        if let Some(s) = self.active_scroll_mut() {
            s.selection_finish();
        }
    }

    /// 点击折叠行 / 工具卡行：作用于当前视图。任务视图没有这些东西，
    /// active_chat_mut 返回 None 即自然空操作
    pub fn handle_thinking_click(&mut self, row: u16) {
        let toggled = self
            .active_chat_mut()
            .is_some_and(|c| c.toggle_thinking_at_row(row));
        if toggled {
            self.needs_redraw = true;
        }
    }

    pub fn handle_tool_click(&mut self, row: u16) {
        let toggled = self
            .active_chat_mut()
            .is_some_and(|c| c.toggle_tool_at_row(row));
        if toggled {
            self.needs_redraw = true;
        }
    }
}
