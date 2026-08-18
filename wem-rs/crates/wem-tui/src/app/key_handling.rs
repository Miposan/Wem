//! 键盘事件处理（impl App 扩展）
//!
//! handle_key 路由所有按键到对应子 struct 或编排方法。

use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use wem_protocol::permission::ApprovalDecision;

use crate::app::{App, AppPhase, AppView, ChatEntry};
use crate::app::docs_state::DocsMode;

impl App {
    pub fn handle_key(&mut self, key: KeyEvent) -> bool {
        if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
            self.handle_ctrl_c();
            return true;
        }
        if self.view == AppView::Docs {
            self.pending_docs_key = Some(key);
            return true;
        }
        if self.phase == AppPhase::PickingSession {
            self.handle_picker_key(key);
            return true;
        }
        if self.phase == AppPhase::WaitingPermission {
            self.handle_approval_key(key);
            return true;
        }

        match key.code {
            KeyCode::Enter if key.modifiers.contains(KeyModifiers::SHIFT) => self.input.insert_newline(),
            KeyCode::Enter => self.submit_input(),
            KeyCode::Char(c) => self.input.insert_char(c),
            KeyCode::Tab if self.phase == AppPhase::Idle && self.input.text.starts_with('/') => self.complete_command(),
            KeyCode::Tab if self.phase == AppPhase::Idle && !self.input.text.starts_with('/') => {
                self.pending_docs_refresh = true;
                self.docs.status.clear();
                self.docs.new_title_active = false;
                self.docs.mode = DocsMode::Browse;
                self.view = AppView::Docs;
            }
            KeyCode::Backspace => self.input.backspace(),
            KeyCode::Delete => self.input.delete(),
            KeyCode::Left => self.input.move_left(),
            KeyCode::Right => self.input.move_right(),
            KeyCode::Home => self.input.move_home(),
            KeyCode::End => self.input.move_end(),
            KeyCode::Up if key.modifiers.contains(KeyModifiers::SHIFT) => self.scroll.scroll_up(1),
            KeyCode::Down if key.modifiers.contains(KeyModifiers::SHIFT) => self.scroll.scroll_down(1),
            KeyCode::PageUp => self.scroll.scroll_up(10),
            KeyCode::PageDown => self.scroll.scroll_down(10),
            KeyCode::Up if self.phase == AppPhase::Idle => {
                if self.input.text.starts_with('/') { self.move_cmd_selection(true) } else { self.input.history_prev() }
            }
            KeyCode::Down if self.phase == AppPhase::Idle => {
                if self.input.text.starts_with('/') { self.move_cmd_selection(false) } else { self.input.history_next() }
            }
            _ => {}
        }
        true
    }

    fn handle_picker_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => self.picker.resume_selected = self.picker.resume_selected.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => {
                if self.picker.resume_selected + 1 < self.picker.resume_items.len() {
                    self.picker.resume_selected += 1;
                }
            }
            KeyCode::Enter => {
                if let Some(item) = self.picker.resume_items.get(self.picker.resume_selected) {
                    self.picker.pending_resume = Some(item.id.clone());
                }
            }
            KeyCode::Esc => self.phase = AppPhase::Idle,
            _ => {}
        }
    }

    fn handle_approval_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Char('y') | KeyCode::Enter => self.agent.pending_approval = Some(ApprovalDecision::AllowOnce),
            KeyCode::Char('a') => {
                let dec = self.agent.pending_permission_ctx.as_ref().and_then(|c| c.allow_rule())
                    .map(|rule| ApprovalDecision::AllowAlways { rule })
                    .unwrap_or(ApprovalDecision::AllowOnce);
                self.agent.pending_approval = Some(dec);
            }
            KeyCode::Char('n') | KeyCode::Esc => self.agent.pending_approval = Some(ApprovalDecision::Deny),
            _ => {}
        }
    }

    fn handle_ctrl_c(&mut self) {
        if self.scroll.selection.has_selection() {
            self.scroll.pending_copy = true;
            return;
        }
        match self.phase {
            AppPhase::Idle => self.running = false,
            AppPhase::PickingSession => self.phase = AppPhase::Idle,
            AppPhase::Cancelling => {
                self.phase = AppPhase::Idle;
                self.agent.rx = None;
                self.agent.cancel_started = None;
            }
            _ => {
                let client = self.agent.client.clone();
                let sid = self.agent.chat_room_id.clone();
                tokio::spawn(async move { let _ = client.abort_chat_room(&sid).await; });
                self.chat.finalize_streaming();
                self.chat.entries.push(ChatEntry::SystemInfo { text: "(cancelled)".into() });
                self.phase = AppPhase::Cancelling;
                self.agent.cancel_started = Some(Instant::now());
            }
        }
    }

    fn submit_input(&mut self) {
        let mut text = self.input.text.trim().to_string();
        if text.is_empty() { return; }
        if text.starts_with('/') {
            if text == "/" {
                self.chat.entries.push(ChatEntry::SystemInfo { text: "输入命令名，或按 Tab 补全（/help 查看全部）".into() });
                return;
            }
            // 非完整命令名（前缀）且浮层有候选 → 执行浮层选中项（对标 CC/Codex 的命令菜单行为）
            let known = crate::commands::COMMANDS.iter().any(|c| {
                text == c.name || text.starts_with(&format!("{} ", c.name))
            });
            if !known {
                let sel = self.input.cmd_selected;
                if let Some(cand) = self.cmd_candidates().get(sel) {
                    text = cand.name.to_string();
                }
            }
            self.handle_slash_command(&text);
            self.input.clear();
            return;
        }
        if self.phase != AppPhase::Idle { return; }

        self.chat.entries.push(ChatEntry::UserMessage { text: text.clone() });
        self.input.history.push(text.clone());
        self.input.history_index = 0;
        self.input.text.clear();
        self.input.cursor = 0;

        self.phase = AppPhase::Thinking;
        self.chat.streaming_text.clear();
        self.chat.streaming_thinking.clear();
        self.scroll.auto_follow = true;
        self.agent.pending_message = Some(text);
    }
}
