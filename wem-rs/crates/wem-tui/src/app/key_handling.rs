//! 键盘事件处理（impl App 扩展）
//!
//! handle_key 路由所有按键到对应子 struct 或编排方法。

use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use wem_protocol::permission::ApprovalDecision;

use crate::app::{App, AppPhase, AppView, ChatEntry, OverlayKind};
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
        if self.phase == AppPhase::Picking {
            self.handle_picker_key(key);
            return true;
        }
        if self.phase == AppPhase::WaitingPermission {
            self.handle_approval_key(key);
            return true;
        }
        if self.phase == AppPhase::WaitingQuestion {
            self.handle_question_key(key);
            return true;
        }

        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);

        // 命令输入期间：懒刷新自定义命令（mtime 签名一致时零读盘）
        if self.phase == AppPhase::Idle && self.input.text.starts_with('/') {
            self.refresh_custom_commands();
        }

        // ── 行编辑快捷键（Ctrl/Alt 组合优先于字符插入）──
        if ctrl && !alt {
            match key.code {
                KeyCode::Char('a') => { self.input.move_home(); return true; }
                KeyCode::Char('e') => { self.input.move_end(); return true; }
                KeyCode::Char('u') => { self.input.delete_to_line_start(); return true; }
                KeyCode::Char('k') => { self.input.delete_to_line_end(); return true; }
                KeyCode::Char('w') => { self.input.delete_word_back(); return true; }
                KeyCode::Char('r') => { self.open_history_search(); return true; }
                KeyCode::Home => { self.input.move_box_home(); return true; }
                KeyCode::End => { self.input.move_box_end(); return true; }
                _ => {}
            }
        }
        if alt && !ctrl {
            match key.code {
                KeyCode::Char('b') => { self.input.move_word_left(); return true; }
                KeyCode::Char('f') => { self.input.move_word_right(); return true; }
                KeyCode::Backspace => { self.input.delete_word_back(); return true; }
                _ => {}
            }
        }

        match key.code {
            KeyCode::Enter if key.modifiers.contains(KeyModifiers::SHIFT) => self.input.insert_newline(),
            KeyCode::Enter => self.submit_input(),
            // ?：输入为空时打开帮助浮层；输入中是普通字符
            KeyCode::Char('?') if self.phase == AppPhase::Idle && self.input.text.is_empty() => {
                self.open_help_overlay();
            }
            // 字符插入 / 删除：输入变了，命令浮层选中重置回第一项（用户
            // 重新打字时视线预期在顶部——选中位置保留会执行「不是看着的那条」）
            KeyCode::Char(c) => {
                self.input.insert_char(c);
                self.input.cmd_selected = 0;
            }
            KeyCode::Tab if self.phase == AppPhase::Idle && self.input.text.starts_with('/') => self.complete_command(),
            KeyCode::Tab if self.phase == AppPhase::Idle && !self.input.text.starts_with('/') => {
                self.pending_docs_refresh = true;
                self.docs.status.clear();
                self.docs.new_title_active = false;
                self.docs.mode = DocsMode::Browse;
                self.view = AppView::Docs;
            }
            KeyCode::Backspace => {
                self.input.backspace();
                self.input.cmd_selected = 0;
            }
            KeyCode::Delete => {
                self.input.delete();
                self.input.cmd_selected = 0;
            }
            KeyCode::Left => self.input.move_left(),
            KeyCode::Right => self.input.move_right(),
            KeyCode::Home => self.input.move_home(),
            KeyCode::End => self.input.move_end(),
            KeyCode::Up if key.modifiers.contains(KeyModifiers::SHIFT) => self.scroll.scroll_up(1),
            KeyCode::Down if key.modifiers.contains(KeyModifiers::SHIFT) => self.scroll.scroll_down(1),
            KeyCode::PageUp => self.scroll.scroll_up(10),
            KeyCode::PageDown => self.scroll.scroll_down(10),
            // ↑：多行输入内先跨行移动；首行才转命令菜单/历史（对齐 Claude Code）
            KeyCode::Up if self.phase == AppPhase::Idle => {
                if !self.input.move_up() {
                    if self.input.text.starts_with('/') { self.move_cmd_selection(true) } else { self.input.history_prev() }
                }
            }
            // ↓：同上（末行才转）
            KeyCode::Down if self.phase == AppPhase::Idle
                && !self.input.move_down() => {
                    if self.input.text.starts_with('/') { self.move_cmd_selection(false) } else { self.input.history_next() }
                }
            _ => {}
        }
        true
    }

    /// 粘贴事件（bracketed paste 整块到达；多行原样进输入框，不自动执行）。
    /// /config 编辑态例外：粘进当前编辑缓冲（换行替换成空格，字段值单行）
    pub fn handle_paste(&mut self, text: &str) {
        if self.phase == AppPhase::Picking
            && self.picker.kind == OverlayKind::Config
            && let Some(buf) = self.config_form.editing.as_mut()
        {
            buf.push_str(&text.replace("\r\n", " ").replace('\n', " "));
            return;
        }
        self.input.insert_text(text);
    }

    /// 浮层按键路由（kind 决定行为）
    fn handle_picker_key(&mut self, key: KeyEvent) {
        match self.picker.kind {
            OverlayKind::Session => self.handle_session_picker_key(key),
            OverlayKind::Model => self.handle_model_picker_key(key),
            OverlayKind::Help => {
                if matches!(key.code, KeyCode::Esc | KeyCode::Enter | KeyCode::Char('?') | KeyCode::Char('q')) {
                    self.phase = AppPhase::Idle;
                }
            }
            OverlayKind::Config => self.handle_config_key(key),
            OverlayKind::History => self.handle_history_picker_key(key),
            OverlayKind::Agents => self.handle_agents_key(key),
            OverlayKind::AgentDetail => self.handle_agent_detail_key(key),
            OverlayKind::Rewind => self.handle_rewind_key(key),
        }
    }

    /// /rewind 快照点列表：导航 + Enter 撤销（执行走 tick 的 pending_rewind）
    fn handle_rewind_key(&mut self, key: KeyEvent) {
        let n = self.picker.snapshots.len();
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => {
                self.picker.selected = self.picker.selected.saturating_sub(1);
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if self.picker.selected + 1 < n {
                    self.picker.selected += 1;
                }
            }
            KeyCode::Enter => {
                if let Some(item) = self.picker.snapshots.get(self.picker.selected) {
                    self.picker.pending_rewind = Some(item.id.clone());
                }
                self.phase = AppPhase::Idle;
            }
            KeyCode::Esc => self.phase = AppPhase::Idle,
            _ => {}
        }
    }

    /// /agents 全景：导航 + 看过程/输出 + 取消/终止。作用对象按选中段分派
    ///（子 agent 段 / 长任务段）；拉数据是 async，各键只设 pending，tick 消费
    fn handle_agents_key(&mut self, key: KeyEvent) {
        let n = self.sub_agents.selectable_len();
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => {
                self.sub_agents.selected = self.sub_agents.selected.saturating_sub(1);
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if self.sub_agents.selected + 1 < n {
                    self.sub_agents.selected += 1;
                }
            }
            KeyCode::Enter => {
                if let Some(id) = self.sub_agents.selected_sub_agent() {
                    self.sub_agents.pending_view = Some(id);
                } else if let Some(id) = self.sub_agents.selected_task() {
                    self.sub_agents.pending_task_output = Some(id);
                }
            }
            KeyCode::Char('d') => {
                if let Some(id) = self.sub_agents.selected_sub_agent() {
                    self.sub_agents.pending_cancel = Some(id);
                } else if let Some(id) = self.sub_agents.selected_task() {
                    self.sub_agents.pending_task_terminate = Some(id);
                }
            }
            KeyCode::Esc => self.phase = AppPhase::Idle,
            _ => {}
        }
    }

    /// 二级视图只读：Esc 返回全景
    fn handle_agent_detail_key(&mut self, key: KeyEvent) {
        if matches!(key.code, KeyCode::Esc | KeyCode::Char('q')) {
            self.sub_agents.viewing = None;
            self.sub_agents.viewing_archive.clear();
            self.picker.kind = OverlayKind::Agents;
        }
    }

    /// Ctrl+R 打开历史搜索（仅空闲且有历史时；回复进行中忽略，避免打断流式）
    fn open_history_search(&mut self) {
        if self.phase != AppPhase::Idle || self.input.history.is_empty() {
            return;
        }
        self.picker.kind = OverlayKind::History;
        self.picker.history_filter.clear();
        self.picker.selected = 0;
        self.phase = AppPhase::Picking;
    }

    /// 历史搜索浮层：过滤输入 + 导航 + Enter 填入输入框。
    /// vim 键 j/k 只在未输入过滤时生效（同 Session 浮层的设计）
    fn handle_history_picker_key(&mut self, key: KeyEvent) {
        let visible_len = self.picker.filtered_history(&self.input.history).len();
        let typing = !self.picker.history_filter.is_empty();
        match key.code {
            KeyCode::Up => {
                self.picker.selected = self.picker.selected.saturating_sub(1);
            }
            KeyCode::Down => {
                if self.picker.selected + 1 < visible_len {
                    self.picker.selected += 1;
                }
            }
            KeyCode::Char('k') if !typing => {
                self.picker.selected = self.picker.selected.saturating_sub(1);
            }
            KeyCode::Char('j') if !typing => {
                if self.picker.selected + 1 < visible_len {
                    self.picker.selected += 1;
                }
            }
            KeyCode::Enter => {
                if let Some(idx) = self.picker.filtered_history(&self.input.history).get(self.picker.selected).copied()
                    && let Some(text) = self.input.history.get(idx)
                {
                    self.input.text = text.clone();
                    self.input.cursor = self.input.char_count();
                    self.input.history_index = 0;
                    self.phase = AppPhase::Idle;
                }
            }
            KeyCode::Backspace => {
                self.picker.history_filter.pop();
                self.picker.selected = 0;
            }
            KeyCode::Esc => self.phase = AppPhase::Idle,
            KeyCode::Char(c) => {
                self.picker.history_filter.push(c);
                self.picker.selected = 0;
            }
            _ => {}
        }
    }

    /// Session 浮层：过滤输入 + 导航 + 恢复/删除。
    /// vim 键 j/k/d 只在未输入过滤时生效——过滤中它们是普通字符，
    /// 否则含这三个字母的标题永远无法输入。
    fn handle_session_picker_key(&mut self, key: KeyEvent) {
        let visible = self.picker.filtered_sessions();
        let typing = !self.picker.filter.is_empty();
        match key.code {
            KeyCode::Up => {
                self.picker.selected = self.picker.selected.saturating_sub(1);
            }
            KeyCode::Down => {
                if self.picker.selected + 1 < visible.len() {
                    self.picker.selected += 1;
                }
            }
            KeyCode::Char('k') if !typing => {
                self.picker.selected = self.picker.selected.saturating_sub(1);
            }
            KeyCode::Char('j') if !typing => {
                if self.picker.selected + 1 < visible.len() {
                    self.picker.selected += 1;
                }
            }
            KeyCode::Enter => {
                if let Some(item) = visible.get(self.picker.selected) {
                    self.picker.pending_resume = Some(item.id.clone());
                }
            }
            // d：删除选中会话（tick 异步 destroy 后从列表移除）
            KeyCode::Char('d') if !typing => {
                if let Some(item) = visible.get(self.picker.selected) {
                    self.picker.pending_destroy = Some(item.id.clone());
                }
            }
            KeyCode::Backspace => {
                self.picker.filter.pop();
                self.picker.selected = 0;
            }
            KeyCode::Esc => self.phase = AppPhase::Idle,
            // Tab：本项目 ↔ 全部（对齐 Codex 的 Cwd/All 过滤切换）
            KeyCode::Tab => {
                self.picker.scope = match self.picker.scope {
                    crate::app::OverlayScope::Project => crate::app::OverlayScope::All,
                    crate::app::OverlayScope::All => crate::app::OverlayScope::Project,
                };
                self.picker.pending_scope_reload = true;
            }
            KeyCode::Char(c) => {
                self.picker.filter.push(c);
                self.picker.selected = 0;
            }
            _ => {}
        }
    }

    /// Model 浮层：导航 + 切换（选中项走既有 pending_model 管线）
    fn handle_model_picker_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => {
                self.picker.selected = self.picker.selected.saturating_sub(1);
            }
            KeyCode::Down | KeyCode::Char('j') => {
                if self.picker.selected + 1 < self.agent.models.len() {
                    self.picker.selected += 1;
                }
            }
            KeyCode::Enter => {
                if let Some(model) = self.agent.models.get(self.picker.selected) {
                    self.agent.pending_model = Some(model.clone());
                    self.phase = AppPhase::Idle;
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
                let dec = self.agent.pending_permission_ctx.as_ref().and_then(|c| c.suggested_rule())
                    .map(|rule| ApprovalDecision::AllowAlways { rule })
                    .unwrap_or(ApprovalDecision::AllowOnce);
                self.agent.pending_approval = Some(dec);
            }
            // d：拒绝并始终（同一建议规则值，方向为 deny）
            KeyCode::Char('d') => {
                let dec = self.agent.pending_permission_ctx.as_ref().and_then(|c| c.suggested_rule())
                    .map(|rule| ApprovalDecision::DenyAlways { rule })
                    .unwrap_or(ApprovalDecision::Deny);
                self.agent.pending_approval = Some(dec);
            }
            KeyCode::Char('n') | KeyCode::Esc => self.agent.pending_approval = Some(ApprovalDecision::Deny),
            _ => {}
        }
    }

    /// 提问浮层的键处理：↑↓/jk 移动选项，Enter 确认（中途进下一题、
    /// 最后一题整批提交），Esc 放弃（按未回答处理）
    fn handle_question_key(&mut self, key: KeyEvent) {
        // take 出来在本地推进，最后按结果放回或转提交——避免嵌套借用
        let Some(mut q) = self.agent.pending_question.take() else { return };
        let count = q
            .questions
            .get(q.current)
            .map(|x| x.options.len())
            .unwrap_or(0)
            .max(1);
        let mut submit: Option<super::agent_comm::QuestionAnswer> = None;
        match key.code {
            KeyCode::Up | KeyCode::Char('k') => q.cursor = q.cursor.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => q.cursor = (q.cursor + 1).min(count - 1),
            KeyCode::Enter => {
                q.answers.push(q.cursor);
                if q.current + 1 < q.questions.len() {
                    q.current += 1;
                    q.cursor = 0;
                } else {
                    submit = Some(super::agent_comm::QuestionAnswer::Picked(q.answers.clone()));
                }
            }
            KeyCode::Esc => submit = Some(super::agent_comm::QuestionAnswer::Dismissed),
            _ => {}
        }
        match submit {
            Some(answer) => {
                self.agent.pending_question = None;
                self.agent.pending_question_answer = Some(answer);
            }
            None => self.agent.pending_question = Some(q),
        }
    }

    fn handle_ctrl_c(&mut self) {
        if self.scroll.selection.has_selection() {
            self.scroll.pending_copy = true;
            return;
        }
        match self.phase {
            AppPhase::Idle => self.running = false,
            AppPhase::Picking => self.phase = AppPhase::Idle,
            AppPhase::Cancelling => {
                self.phase = AppPhase::Idle;
                self.agent.rx = None;
                self.agent.cancel_started = None;
            }
            AppPhase::WaitingPermission => {
                // 审批等待中止：审批一并作废（Deny 闭合权限通道）+ 中止回复，
                // 不留半悬状态
                self.agent.pending_approval = Some(ApprovalDecision::Deny);
                let client = self.agent.client.clone();
                let sid = self.agent.session_id.clone();
                tokio::spawn(async move { let _ = client.abort_session(&sid).await; });
                self.chat.finalize_streaming();
                self.chat.push_entry(ChatEntry::SystemInfo { text: "(cancelled)".into() });
                self.phase = AppPhase::Cancelling;
                self.agent.cancel_started = Some(Instant::now());
            }
            AppPhase::WaitingQuestion => {
                // 提问等待中止：本地浮层清掉 + 中止回复（轮取消会让等待端
                // 得「未回答」并自行清理挂起槽），不留半悬状态
                self.agent.pending_question = None;
                let client = self.agent.client.clone();
                let sid = self.agent.session_id.clone();
                tokio::spawn(async move { let _ = client.abort_session(&sid).await; });
                self.chat.finalize_streaming();
                self.chat.push_entry(ChatEntry::SystemInfo { text: "(cancelled)".into() });
                self.phase = AppPhase::Cancelling;
                self.agent.cancel_started = Some(Instant::now());
            }
            _ => {
                let client = self.agent.client.clone();
                let sid = self.agent.session_id.clone();
                tokio::spawn(async move { let _ = client.abort_session(&sid).await; });
                self.chat.finalize_streaming();
                self.chat.push_entry(ChatEntry::SystemInfo { text: "(cancelled)".into() });
                self.phase = AppPhase::Cancelling;
                self.agent.cancel_started = Some(Instant::now());
            }
        }
    }

    fn submit_input(&mut self) {
        let mut text = self.input.text.trim().to_string();
        if text.is_empty() { return; }
        if text.starts_with('/') {
            // 完整命令（含带参数）直接执行；前缀（包括只输入 "/"）一律执行
            // 浮层选中项——回车 = Tab 补全 + 回车，选中什么就执行什么
            let known = crate::commands::COMMANDS.iter().any(|c| {
                text == c.name || text.starts_with(&format!("{} ", c.name))
            });
            if !known {
                let cands = self.cmd_candidates();
                // 候选缩减后 cmd_selected 可能过期（如 ↓↓ 后删字符），执行前钳位；
                // 没有候选（拼错的命令名）→ text 保持原样走 Unknown 分支提示
                let sel = self.input.cmd_selected.min(cands.len().saturating_sub(1));
                if let Some(cand) = cands.get(sel) {
                    text = cand.name.to_string();
                }
            }
            self.handle_slash_command(&text);
            self.input.clear();
            return;
        }
        if self.phase != AppPhase::Idle {
            // 回复进行中：交给服务端排队（02 末节忙时投递——缺省 followUp，
            // 「已排队：第 N 位」由服务端 SystemNotice 回来）。本地补偿单槽
            // 已删：服务端队列支持多条、不乱序、跨重启可重投
            self.chat.push_entry(ChatEntry::UserMessage { text: text.clone() });
            self.input.push_history(&text);
            self.input.history_index = 0;
            self.input.text.clear();
            self.input.cursor = 0;
            self.agent.pending_message = Some(text);
            return;
        }

        self.chat.push_entry(ChatEntry::UserMessage { text: text.clone() });
        self.input.push_history(&text);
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
