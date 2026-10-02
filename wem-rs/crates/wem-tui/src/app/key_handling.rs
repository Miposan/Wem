//! 键盘事件处理（impl App 扩展）
//!
//! handle_key 路由所有按键到对应子 struct 或编排方法。

use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use wem_protocol::permission::ApprovalDecision;

use crate::app::agent_comm::{FreeText, Outgoing};
use crate::app::docs_state::DocsMode;
use crate::app::{App, AppPhase, AppView, ChatEntry, Modal, ObserveTarget, OverlayKind};

/// 切换某题的选中项（多选勾选/取消）
fn toggle_selected(sel: &mut Vec<usize>, idx: usize) {
    if let Some(pos) = sel.iter().position(|&x| x == idx) {
        sel.remove(pos);
    } else {
        sel.push(idx);
    }
}

/// 前进到下一题；已是最后一题则整批提交（None = 继续留浮层）
fn advance(q: &mut super::agent_comm::PendingQuestionCtx) -> Option<super::agent_comm::QuestionAnswer> {
    if q.current + 1 < q.questions.len() {
        q.current += 1;
        q.cursor = 0;
        q.typing = false;
        None
    } else {
        Some(super::agent_comm::QuestionAnswer::Picked(q.build_answers()))
    }
}

/// 进入「其它」自由文本输入态：建编辑位（没有则新建）、光标置尾（接着打字即
/// 追加），并置 typing。空格 / Enter 落在「其它…」项时调用
fn enter_free_text(q: &mut super::agent_comm::PendingQuestionCtx, cur: usize) {
    let ft = q.custom[cur].get_or_insert_with(FreeText::new);
    ft.move_to_end();
    q.typing = true;
}

impl App {
    pub fn handle_key(&mut self, key: KeyEvent) {
        if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
            self.handle_ctrl_c();
            return;
        }
        // 浮层 / 审批 / 提问挂起时按键归它们（模态交互优先）。判据与
        // 「输入框能不能打字」同一个（App::modal）——各列一遍必漂移
        match self.modal() {
            Some(Modal::Picker) => {
                self.handle_picker_key(key);
                return;
            }
            Some(Modal::Approval) => {
                self.handle_approval_key(key);
                return;
            }
            Some(Modal::Question) => {
                // 提问面板占底部、历史上方可读——滚动键放行给对话区（提问
                // 期间也能翻看历史），其余键归面板
                if !self.scroll_key(key) {
                    self.handle_question_key(key);
                }
                return;
            }
            None => {}
        }
        // 执行单元环：Ctrl+←/→ 切换观察视图、Ctrl+X 终止当前单元。
        // 在常规态与 Docs 视图下都可用（从文档直接入环）
        if self.handle_observe_key(key) {
            return;
        }
        if self.view == AppView::Docs {
            self.pending_docs_keys.push_back(key);
            return;
        }

        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);

        // 焦点：输入框失焦时（点过对话流），裸方向键 / 翻页键滚对话流——终端常把
        // 滚轮转成方向键，失焦态下这就是滚轮的主用键。其余普通键（字符、退格、
        // 回车、Tab）重获焦点，照常编辑
        if !self.input_focused && self.input_editable() {
            let plain_scroll = !ctrl
                && !alt
                && matches!(
                    key.code,
                    KeyCode::Up | KeyCode::Down | KeyCode::PageUp | KeyCode::PageDown
                );
            if plain_scroll {
                match key.code {
                    KeyCode::Up => self.scroll_up_view(1),
                    KeyCode::Down => self.scroll_down_view(1),
                    KeyCode::PageUp => self.scroll_up_view(10),
                    KeyCode::PageDown => self.scroll_down_view(10),
                    _ => {}
                }
                return;
            }
            if !ctrl && !alt {
                self.input_focused = true;
                self.needs_redraw = true;
            }
        }

        // 命令输入期间：懒刷新自定义命令。1 秒节流——目录 read_dir + 每
        // 文件 stat 是文件系统调用，不该每个按键都做（签名比对省的是解析，
        // 目录枚举省不掉）
        if self.input_editable()
            && self.input.text.starts_with('/')
            && self
                .custom_cmds_checked_at
                .is_none_or(|t| t.elapsed() >= std::time::Duration::from_secs(1))
        {
            self.refresh_custom_commands();
            self.custom_cmds_checked_at = Some(std::time::Instant::now());
        }

        // ── 行编辑快捷键（Ctrl/Alt 组合优先于字符插入）──
        if ctrl && !alt {
            match key.code {
                KeyCode::Char('a') => {
                    self.input.move_home();
                    return;
                }
                KeyCode::Char('e') => {
                    self.input.move_end();
                    return;
                }
                KeyCode::Char('u') => {
                    self.input.delete_to_line_start();
                    return;
                }
                KeyCode::Char('k') => {
                    self.input.delete_to_line_end();
                    return;
                }
                KeyCode::Char('w') => {
                    self.input.delete_word_back();
                    return;
                }
                KeyCode::Char('r') => {
                    self.open_history_search();
                    return;
                }
                KeyCode::Char('o') => {
                    // 全部展开/收起（键盘用户看工具全文与 diff 的通路）
                    if let Some(chat) = self.active_chat_mut() {
                        chat.all_expanded = !chat.all_expanded;
                        self.needs_redraw = true;
                    }
                    return;
                }
                // Ctrl+P/N：翻输入历史（readline 惯例）。↑/↓ 在空草稿下已让给
                // 视图滚动（终端把滚轮转成方向键的场景），历史导航改由这对键承担
                KeyCode::Char('p') => {
                    self.input.history_prev();
                    return;
                }
                KeyCode::Char('n') => {
                    self.input.history_next();
                    return;
                }
                // 草稿为空时 Ctrl+Home/End 让给聊天流（跳最早 / 跳最新——
                // 纯键盘用户此前回底只有鼠标那个浮动按钮一条路）
                KeyCode::Home => {
                    if self.input.text.is_empty() {
                        self.scroll_to_top();
                    } else {
                        self.input.move_box_home();
                    }
                    return;
                }
                KeyCode::End => {
                    if self.input.text.is_empty() {
                        self.scroll_to_bottom();
                    } else {
                        self.input.move_box_end();
                    }
                    return;
                }
                _ => {}
            }
        }
        if alt && !ctrl {
            match key.code {
                KeyCode::Char('b') => {
                    self.input.move_word_left();
                    return;
                }
                KeyCode::Char('f') => {
                    self.input.move_word_right();
                    return;
                }
                KeyCode::Backspace => {
                    self.input.delete_word_back();
                    return;
                }
                // Alt+↑：取回排队的输入（Pi 的 edit-queued 范式）
                KeyCode::Up => {
                    if !self.agent.queued_inputs.is_empty() {
                        self.agent.pending_dequeue_all = true;
                    }
                    return;
                }
                _ => {}
            }
        }

        match key.code {
            KeyCode::Enter if key.modifiers.contains(KeyModifiers::SHIFT) => {
                self.input.insert_newline()
            }
            KeyCode::Enter => self.submit_input(),
            // ?：输入为空时打开帮助浮层；输入中是普通字符
            KeyCode::Char('?') if self.input_editable() && self.input.text.is_empty() => {
                self.open_help_overlay();
            }
            // 字符插入 / 删除：输入变了，命令浮层选中重置回第一项（用户
            // 重新打字时视线预期在顶部——选中位置保留会执行「不是看着的那条」）
            // 未绑定的 Ctrl 组合（Ctrl+D/N/P/L…，终端送成 Char+CONTROL）
            // 不插入字符——已绑定组合在前面白名单里处理过；AltGr 同报
            // Ctrl+Alt，放行给下面的普通插入
            KeyCode::Char(_)
                if key.modifiers.contains(KeyModifiers::CONTROL)
                    && !key.modifiers.contains(KeyModifiers::ALT) => {}
            KeyCode::Char(c) => {
                self.input.insert_char(c);
                self.input.cmd_selected = 0;
            }
            KeyCode::Tab if self.input_editable() && self.input.text.starts_with('/') => {
                self.complete_command()
            }
            KeyCode::Tab if self.input_editable() && !self.input.text.starts_with('/') => {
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
            KeyCode::Up if key.modifiers.contains(KeyModifiers::SHIFT) => self.scroll_up_view(1),
            KeyCode::Down if key.modifiers.contains(KeyModifiers::SHIFT) => {
                self.scroll_down_view(1)
            }
            KeyCode::PageUp => self.scroll_up_view(10),
            KeyCode::PageDown => self.scroll_down_view(10),
            // ↑/↓：语义按输入状态分派，集中在 arrow_key
            KeyCode::Up => self.arrow_key(true),
            KeyCode::Down => self.arrow_key(false),
            _ => {}
        }
    }

    /// 视图滚动键（与常规态的滚动键同一套）：Shift+↑/↓ 逐行、PgUp/PgDn 翻页、
    /// Ctrl+Home/End 跳首尾。返回是否已当作滚动处理——提问面板占底部、历史照读，
    /// 按键分发在先调它放行给对话区，让提问期间也能翻看上方历史
    fn scroll_key(&mut self, key: KeyEvent) -> bool {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let shift = key.modifiers.contains(KeyModifiers::SHIFT);
        match key.code {
            KeyCode::Up if shift => self.scroll_up_view(1),
            KeyCode::Down if shift => self.scroll_down_view(1),
            KeyCode::PageUp => self.scroll_up_view(10),
            KeyCode::PageDown => self.scroll_down_view(10),
            KeyCode::Home if ctrl => self.scroll_to_top(),
            KeyCode::End if ctrl => self.scroll_to_bottom(),
            _ => return false,
        }
        true
    }

    /// ↑/↓ 的语义由输入状态决定，一处集中：命令补全菜单 → 多行光标 → 历史 / 滚动。
    /// 多行草稿内先跨行移动光标；到首 / 末行（或单行草稿）后再分派：
    ///
    /// - **运行中**：滚当前对话流——终端常把鼠标滚轮转成方向键（备用屏
    ///   alternate-scroll），运行中滚轮是想看上面正在跑的输出，不是把历史塞进
    ///   输入框；这也让「够不着鼠标的终端」无需先点对话流即可滚动（失焦时走
    ///   handle_key 开头那段，同样滚对话流；这里是「焦点还在输入框」的分支）
    /// - **空闲**：翻输入历史（shell 一贯预期）
    ///
    /// 历史在运行中要翻用 Ctrl+P/N；视图滚动另有 Shift+↑/↓、PgUp/PgDn 与滚轮事件
    fn arrow_key(&mut self, up: bool) {
        if !self.input_editable() {
            return;
        }
        if self.input.text.starts_with('/') {
            self.move_cmd_selection(up);
            return;
        }
        let moved = if up {
            self.input.move_up()
        } else {
            self.input.move_down()
        };
        if !moved {
            if self.phase.is_busy() {
                if up {
                    self.scroll_up_view(1);
                } else {
                    self.scroll_down_view(1);
                }
            } else if up {
                self.input.history_prev();
            } else {
                self.input.history_next();
            }
        }
    }

    /// 粘贴事件（bracketed paste 整块到达；多行原样进输入框，不自动执行）。
    /// /config 编辑态例外：粘进当前编辑缓冲（换行替换成空格，字段值单行）
    pub fn handle_paste(&mut self, text: &str) {
        if self.picker.open
            && self.picker.kind == OverlayKind::Config
            && let Some(buf) = self.config_form.editing.as_mut()
        {
            buf.push_str(&text.replace("\r\n", " ").replace('\n', " "));
            return;
        }
        self.input.insert_paste(text);
    }

    /// 浮层按键路由（kind 决定行为）
    fn handle_picker_key(&mut self, key: KeyEvent) {
        match self.picker.kind {
            OverlayKind::Session => self.handle_session_picker_key(key),
            OverlayKind::Model => self.handle_model_picker_key(key),
            OverlayKind::Help => {
                if matches!(
                    key.code,
                    KeyCode::Esc | KeyCode::Enter | KeyCode::Char('?') | KeyCode::Char('q')
                ) {
                    self.picker.close();
                }
            }
            OverlayKind::Config => self.handle_config_key(key),
            OverlayKind::History => self.handle_history_picker_key(key),
            OverlayKind::Rewind => self.handle_rewind_key(key),
        }
    }

    /// 执行单元环键：Ctrl+←/→ 循环切换观察视图（切入即离开 Docs 视图域）、
    /// Ctrl+X 终止当前观察单元。Alt 组合同样接受——不同终端对 Ctrl+方向键
    /// 的透传不一致（有的被宿主截获），Alt 作备用。其余键照常路由
    fn handle_observe_key(&mut self, key: KeyEvent) -> bool {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        if !ctrl && !alt {
            return false;
        }
        match key.code {
            KeyCode::Left => {
                self.units.cycle(-1);
                self.view = AppView::Chat;
                true
            }
            KeyCode::Right => {
                self.units.cycle(1);
                self.view = AppView::Chat;
                true
            }
            KeyCode::Char('x') => {
                self.units.request_stop();
                true
            }
            _ => false,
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
                self.picker.close();
            }
            KeyCode::Esc => self.picker.close(),
            _ => {}
        }
    }

    /// Ctrl+R 打开历史搜索（仅空闲且有历史时；回复进行中忽略，避免打断流式）
    fn open_history_search(&mut self) {
        if self.phase != AppPhase::Idle || self.input.history.is_empty() {
            return;
        }
        self.picker.history_filter.clear();
        self.picker.selected = 0;
        self.picker.open(OverlayKind::History);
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
                if let Some(idx) = self
                    .picker
                    .filtered_history(&self.input.history)
                    .get(self.picker.selected)
                    .copied()
                    && let Some(text) = self.input.history.get(idx)
                {
                    self.input.text = text.clone();
                    self.input.cursor = self.input.text.len();
                    self.input.history_index = 0;
                    self.picker.close();
                }
            }
            KeyCode::Backspace => {
                self.picker.history_filter.pop();
                self.picker.selected = 0;
            }
            KeyCode::Esc => self.picker.close(),
            // 未绑定的 Ctrl 组合不进过滤词（同主输入的守卫）
            KeyCode::Char(_) if key.modifiers.contains(KeyModifiers::CONTROL) => {}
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
            KeyCode::Esc => self.picker.close(),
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
                    self.picker.close();
                }
            }
            KeyCode::Esc => self.picker.close(),
            _ => {}
        }
    }

    fn handle_approval_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Char('y') | KeyCode::Enter => {
                self.agent.pending_approval = Some(ApprovalDecision::AllowOnce)
            }
            KeyCode::Char('a') => {
                let dec = self
                    .agent
                    .pending_permission_ctx
                    .as_ref()
                    .and_then(|c| c.suggested_rule())
                    .map(|rule| ApprovalDecision::AllowAlways { rule })
                    .unwrap_or(ApprovalDecision::AllowOnce);
                self.agent.pending_approval = Some(dec);
            }
            // d：拒绝并始终（同一建议规则值，方向为 deny）
            KeyCode::Char('d') => {
                let dec = self
                    .agent
                    .pending_permission_ctx
                    .as_ref()
                    .and_then(|c| c.suggested_rule())
                    .map(|rule| ApprovalDecision::DenyAlways { rule })
                    .unwrap_or(ApprovalDecision::Deny);
                self.agent.pending_approval = Some(dec);
            }
            KeyCode::Char('n') | KeyCode::Esc => {
                self.agent.pending_approval = Some(ApprovalDecision::Deny)
            }
            _ => {}
        }
    }

    /// 提问浮层的键处理。光标 0..=options.len()（== options.len() 是「其它…」项）。
    /// 单选：↑↓/jk 移动、数字直选、Enter 选中并进下一题；多选：空格/数字切换勾选、
    /// Enter 确认本题进下一题；光标落在「其它…」时 Enter 进入自由文本输入（Enter
    /// 确认文本、Esc 取消）。整批最后一题提交即回执；Esc 在选项态放弃整批。
    fn handle_question_key(&mut self, key: KeyEvent) {
        // take 出来在本地推进，最后按结果放回或转提交——避免嵌套借用
        let Some(mut q) = self.agent.pending_question.take() else {
            return;
        };
        q.interacted = true; // 任何交互都暂停自动解决
        let cur = q.current;
        let other = q.other_index();
        let multi = q.multi_select();
        let mut submit: Option<super::agent_comm::QuestionAnswer> = None;

        if q.typing {
            // 自由文本输入态：「其它」文本按光标编辑——左右移 / 中间插入 /
            // Backspace·Delete / Home·End 行首尾（与主输入框同一套语义）。
            // Enter 确认——非空即本题答案（单选推进 / 多选保留继续勾选），空文本
            // 视为取消回到选项；Esc 清空并返回
            match key.code {
                KeyCode::Enter => {
                    q.typing = false;
                    let has_text = q
                        .custom
                        .get(cur)
                        .and_then(|c| c.as_ref())
                        .is_some_and(|f| !f.is_blank());
                    if !has_text {
                        // 空文本＝取消，不留下一个空的「其它」答案
                        if cur < q.custom.len() {
                            q.custom[cur] = None;
                        }
                    } else if !multi {
                        submit = advance(&mut q);
                    } else {
                        // 多选：文本收下，光标挪开「其它」——再一次 Enter 才是确认本题
                        //（否则光标停在「其它」上，下一次 Enter 又进输入态，回环）
                        q.cursor = 0;
                    }
                }
                KeyCode::Esc => {
                    if cur < q.custom.len() {
                        q.custom[cur] = None;
                    }
                    q.typing = false;
                }
                _ => {
                    // 其余键全是文本编辑动作，作用在当前题的编辑位上（进输入态时
                    // 必已建；None 是异常兜底，静默忽略）
                    if let Some(ft) = q.custom.get_mut(cur).and_then(|c| c.as_mut()) {
                        match key.code {
                            KeyCode::Backspace => ft.backspace(),
                            KeyCode::Delete => ft.delete(),
                            KeyCode::Left => ft.move_left(),
                            KeyCode::Right => ft.move_right(),
                            KeyCode::Home => ft.move_home(),
                            KeyCode::End => ft.move_end(),
                            KeyCode::Up => {
                                ft.move_up();
                            }
                            KeyCode::Down => {
                                ft.move_down();
                            }
                            KeyCode::Char(c) if !c.is_control() => ft.insert_char(c),
                            _ => {}
                        }
                    }
                }
            }
        } else {
            match key.code {
                KeyCode::Up | KeyCode::Char('k') => q.cursor = q.cursor.saturating_sub(1),
                KeyCode::Down | KeyCode::Char('j') => q.cursor = (q.cursor + 1).min(other),
                // 空格：多选切换勾选；落在「其它…」进自由文本
                KeyCode::Char(' ') => {
                    if q.cursor == other {
                        enter_free_text(&mut q, cur);
                    } else if multi {
                        toggle_selected(&mut q.selected[cur], q.cursor);
                    }
                }
                // 数字键直选：单选选中并前进；多选切换勾选
                KeyCode::Char(c @ '1'..='9') => {
                    let idx = c as usize - '1' as usize;
                    let n_opts = q.questions.get(cur).map(|x| x.options.len()).unwrap_or(0);
                    if idx < n_opts {
                        if multi {
                            toggle_selected(&mut q.selected[cur], idx);
                        } else {
                            q.selected[cur] = vec![idx];
                            submit = advance(&mut q);
                        }
                    }
                }
                KeyCode::Enter => {
                    if q.cursor == other {
                        // 「其它…」：进自由文本输入
                        enter_free_text(&mut q, cur);
                    } else if multi {
                        // 多选已用空格/数字勾选；Enter 只确认本题前进
                        submit = advance(&mut q);
                    } else {
                        q.selected[cur] = vec![q.cursor];
                        submit = advance(&mut q);
                    }
                }
                KeyCode::Esc => submit = Some(super::agent_comm::QuestionAnswer::Dismissed),
                // 在选项上直接打字 → 跳进自由文本（对标 codex：typing jumps into
                // notes）——不必先移到「其它」。j/k/空格/数字已在上面的分支处理
                KeyCode::Char(c) if !c.is_control() => {
                    q.cursor = other;
                    let ft = q.custom[cur].get_or_insert_with(FreeText::new);
                    ft.move_to_end();
                    ft.insert_char(c);
                    q.typing = true;
                }
                _ => {}
            }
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
        // 有选区先复制——「当前视图」的选区，不是主视图的（观察子 agent 时
        // 选中了内容再按 Ctrl+C，此前落到下面的停止分支，把这个子 agent
        // 杀了；选区只有在 Chat 视图里才可能建立，Docs 视图已提前分流）
        if let Some(s) = self.active_scroll()
            && s.selection.has_selection()
        {
            if let Some(s) = self.active_scroll_mut() {
                s.pending_copy = true;
            }
            return;
        }
        // 浮层开着：Ctrl+C 关掉它，运行状态不动（回复该跑还在跑）
        if self.picker.open {
            self.picker.close();
            return;
        }
        // 模态阶段优先：审批拒绝、提问跳过。Ctrl+C 不该穿透到浮层背后的
        // 执行单元（观察子 agent 时打开审批卡，此前它会先被这条分支杀掉）
        match self.phase {
            AppPhase::WaitingPermission => {
                // 审批等待中止：审批一并作废（Deny 闭合权限通道）+ 中止回复，
                // 不留半悬状态
                self.agent.pending_approval = Some(ApprovalDecision::Deny);
                let client = self.agent.client.clone();
                let sid = self.agent.session_id.clone();
                tokio::spawn(async move {
                    let _ = client.abort_session(&sid).await;
                });
                self.main.chat.finalize_streaming();
                self.main.chat.push_entry(ChatEntry::SystemInfo {
                    text: "（已取消）".into(),
                });
                self.phase = AppPhase::Cancelling;
                self.agent.cancel_started = Some(Instant::now());
                return;
            }
            AppPhase::WaitingQuestion => {
                // 提问等待中止：本地浮层清掉 + 中止回复（轮取消会让等待端
                // 得「未回答」并自行清理挂起槽），不留半悬状态
                self.agent.pending_question = None;
                let client = self.agent.client.clone();
                let sid = self.agent.session_id.clone();
                tokio::spawn(async move {
                    let _ = client.abort_session(&sid).await;
                });
                self.main.chat.finalize_streaming();
                self.main.chat.push_entry(ChatEntry::SystemInfo {
                    text: "（已取消）".into(),
                });
                self.phase = AppPhase::Cancelling;
                self.agent.cancel_started = Some(Instant::now());
                return;
            }
            _ => {}
        }
        // 观察视图：看得见谁就停谁——Ctrl+C 与 Ctrl+X 同效，停当前观察的
        // 子 agent / 任务；主 agent 不受影响（回主视图再按才是停它）
        if self.view == AppView::Chat && self.units.observe != crate::app::ObserveTarget::Main {
            self.units.request_stop();
            return;
        }
        match self.phase {
            AppPhase::Idle => self.running = false,
            AppPhase::Cancelling => {
                self.phase = AppPhase::Idle;
                self.agent.cancel_started = None;
            }
            _ => {
                let client = self.agent.client.clone();
                let sid = self.agent.session_id.clone();
                tokio::spawn(async move {
                    let _ = client.abort_session(&sid).await;
                });
                self.main.chat.finalize_streaming();
                self.main.chat.push_entry(ChatEntry::SystemInfo {
                    text: "（已取消）".into(),
                });
                self.phase = AppPhase::Cancelling;
                self.agent.cancel_started = Some(Instant::now());
            }
        }
    }

    fn submit_input(&mut self) {
        // 提交前展开大粘贴占位符（输入框里显示的是 [粘贴#N …]）
        let mut text = self.input.expand_pastes().trim().to_string();
        if text.is_empty() {
            return;
        }
        if text.starts_with('/') {
            // 完整命令（含带参数）直接执行；前缀（包括只输入 "/"）一律执行
            // 浮层选中项——回车 = Tab 补全 + 回车，选中什么就执行什么
            let known = crate::commands::COMMANDS
                .iter()
                .any(|c| text == c.name || text.starts_with(&format!("{} ", c.name)));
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
        // 记录历史 + 清空输入框：三条发送路径的公共收尾，只有一处
        self.input.push_history(&text);
        self.input.clear();
        // 目标 = 输入栏当前跟的视图：观察子 agent 时发给它（send_to_agent 语义
        // ——运行中追加指令 / 待机派活 / 休眠唤醒），否则发给主 agent。斜杠命令
        // 不受影响（上面已返回）
        let outgoing = match &self.units.observe {
            ObserveTarget::Sub(id) => Outgoing::to_sub(id.clone(), text),
            _ => Outgoing::to_main(text),
        };
        // 发给主 agent 且空闲：立即进对话流（忙时只排队，见 agent_events）。子 agent 的
        // 输入进它自己的观察视图（存档 + 实时事件），不进主对话流
        if outgoing.agent.is_none() && self.phase == AppPhase::Idle {
            self.main
                .chat
                .push_entry(ChatEntry::UserMessage { text: outgoing.text.clone() });
            self.phase = AppPhase::Thinking;
            self.main.chat.streaming_text.clear();
            self.main.chat.streaming_thinking.clear();
            self.main.scroll.auto_follow = true;
        }
        self.agent.pending_outgoing = Some(outgoing);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::test_app;

    /// 忙时提交的消息**不进对话流**（只排队，由排队区显示）——回归：此前提交即推
    /// 一条 UserMessage，与排队区重复显示
    #[tokio::test]
    async fn busy_submit_does_not_echo_into_conversation() {
        let mut app = test_app().await;
        app.phase = AppPhase::Streaming; // 忙
        app.input.text = "排队消息".into();
        app.input.cursor = app.input.text.len();
        app.submit_input();
        assert!(
            !app.main
                .chat
                .entries
                .iter()
                .any(|e| matches!(e, ChatEntry::UserMessage { .. })),
            "忙时提交不应推进对话流"
        );
        let out = app.agent.pending_outgoing.as_ref().expect("应置位待发送");
        assert!(out.agent.is_none(), "目标是主 agent");
        assert_eq!(out.text, "排队消息", "应交给服务端排队");
    }

    /// 空闲提交照旧立即进对话流（此路径不受排队改动影响）
    #[tokio::test]
    async fn idle_submit_echoes_into_conversation() {
        let mut app = test_app().await;
        app.phase = AppPhase::Idle;
        app.input.text = "现在发".into();
        app.input.cursor = app.input.text.len();
        app.submit_input();
        assert!(
            app.main
                .chat
                .entries
                .iter()
                .any(|e| matches!(e, ChatEntry::UserMessage { text } if text == "现在发")),
            "空闲提交应进对话流"
        );
    }

    /// 观察子 agent 时，输入栏跟随视图：回车发给该子 agent（pending_outgoing 带子 agent 目标），
    /// **不进**主对话流
    #[tokio::test]
    async fn submit_while_observing_sub_routes_to_that_agent() {
        let mut app = test_app().await;
        app.units.set_observe(ObserveTarget::Sub("s1".into()));
        app.input.text = "给子 agent 的指令".into();
        app.input.cursor = app.input.text.len();
        app.submit_input();
        let out = app.agent.pending_outgoing.as_ref().expect("应置位待发送");
        assert_eq!(out.agent.as_deref(), Some("s1"), "目标是该子 agent");
        assert_eq!(out.text, "给子 agent 的指令");
        assert!(
            !app.main
                .chat
                .entries
                .iter()
                .any(|e| matches!(e, ChatEntry::UserMessage { .. })),
            "发给子 agent 的消息不应进主对话流"
        );
    }

    /// 聚焦（编辑态）下空 / 单行草稿 ↑/↓ 翻输入历史（shell 惯例）；Ctrl+P/N 同样能翻
    #[tokio::test]
    async fn empty_input_arrows_recall_history_and_ctrl_p_also_works() {
        let mut app = test_app().await;
        app.input_focused = true;
        app.input.push_history("旧消息");
        // 空草稿：↑ 翻出历史填进输入框
        app.handle_key(key(KeyCode::Up));
        assert_eq!(app.input.text, "旧消息", "空草稿 ↑ 应翻出历史");
        // Ctrl+N：翻回空草稿
        app.handle_key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::CONTROL));
        assert!(app.input.text.is_empty(), "Ctrl+N 应翻回空草稿");
        // Ctrl+P：再次翻历史
        app.handle_key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL));
        assert_eq!(app.input.text, "旧消息", "Ctrl+P 应翻出历史");
    }

    /// 聚焦（编辑态）下多行草稿 ↑/↓ 先跨行移动光标，到首 / 末行才转历史
    #[tokio::test]
    async fn multi_line_draft_arrows_move_cursor_then_history() {
        let mut app = test_app().await;
        app.input_focused = true;
        app.input.push_history("旧消息");
        // 多行草稿、光标在末行：↑ 上移到首行，不翻历史、不动内容
        app.input.text = "第一行\n第二行".into();
        app.input.cursor = app.input.text.len();
        app.handle_key(key(KeyCode::Up));
        assert_eq!(app.input.text, "第一行\n第二行", "多行草稿未到首行 ↑ 不应翻历史");
        // 已在首行，再 ↑ 转历史：翻出上一条
        app.handle_key(key(KeyCode::Up));
        assert_eq!(app.input.text, "旧消息", "多行草稿到首行后 ↑ 应翻出历史");
    }

    // ─── ask_user 升级：单选 / 多选 / 「其它」自由文本 / id 映射 ───

    use crate::app::agent_comm::{PendingQuestionCtx, QuestionAnswer};
    use wem_protocol::event::{QuestionOption, UserQuestion};

    fn qctx() -> PendingQuestionCtx {
        let mkq = |id: &str, n: usize, multi: bool| UserQuestion {
            id: id.into(),
            header: id.into(),
            question: format!("{id}?"),
            detail: None,
            options: (0..n)
                .map(|i| QuestionOption {
                    label: format!("o{i}"),
                    description: String::new(),
                })
                .collect(),
            multi_select: multi,
        };
        let questions = vec![mkq("a", 2, false), mkq("b", 3, true)];
        PendingQuestionCtx {
            selected: vec![Vec::new(); questions.len()],
            custom: vec![None; questions.len()],
            questions,
            current: 0,
            cursor: 0,
            typing: false,
            auto_resolution_ms: None,
            auto_resolve_at: None,
            interacted: false,
        }
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::from(code)
    }

    /// 单选：Enter 选当前项并进下一题；数字键直选；最后一题提交（按 id 映射）
    #[tokio::test]
    async fn question_single_select_advances() {
        let mut app = test_app().await;
        app.phase = AppPhase::WaitingQuestion;
        app.agent.pending_question = Some(qctx());
        app.handle_question_key(key(KeyCode::Enter)); // 题 1 选 o0 → 题 2
        assert_eq!(app.agent.pending_question.as_ref().unwrap().current, 1);
        app.handle_question_key(key(KeyCode::Char('2'))); // 题 2（多选）数字 2 → 勾 o1
        app.handle_question_key(key(KeyCode::Enter)); // 确认（最后一题）→ 提交
        match &app.agent.pending_question_answer {
            Some(QuestionAnswer::Picked(a)) => {
                assert_eq!(a[0].id, "a");
                assert_eq!(a[0].selected, vec![0]);
                assert_eq!(a[1].id, "b");
                assert_eq!(a[1].selected, vec![1]);
            }
            o => panic!("应提交: {o:?}"),
        }
    }

    /// 多选：空格切换勾选，Enter 确认本题
    #[tokio::test]
    async fn question_multi_select_toggles() {
        let mut app = test_app().await;
        app.phase = AppPhase::WaitingQuestion;
        let mut c = qctx();
        c.current = 1; // 直接到多选的题 2
        app.agent.pending_question = Some(c);
        app.handle_question_key(key(KeyCode::Char(' '))); // 勾 o0
        app.handle_question_key(key(KeyCode::Down)); // 移到 o1
        app.handle_question_key(key(KeyCode::Char(' '))); // 勾 o1
        app.handle_question_key(key(KeyCode::Enter)); // 确认（最后一题）→ 提交
        match &app.agent.pending_question_answer {
            Some(QuestionAnswer::Picked(a)) => assert_eq!(a[1].selected, vec![0, 1]),
            o => panic!("应提交: {o:?}"),
        }
    }

    /// 「其它」：光标移到「其它」项，Enter 进文本输入，打字后 Enter 确认
    #[tokio::test]
    async fn question_other_free_text() {
        let mut app = test_app().await;
        app.phase = AppPhase::WaitingQuestion;
        let mut c = qctx();
        c.current = 1; // 题 2 有 3 选项 → 「其它」下标 3
        c.cursor = 3;
        app.agent.pending_question = Some(c);
        app.handle_question_key(key(KeyCode::Enter)); // 进输入态
        assert!(app.agent.pending_question.as_ref().unwrap().typing);
        for ch in "自定义".chars() {
            app.handle_question_key(key(KeyCode::Char(ch)));
        }
        app.handle_question_key(key(KeyCode::Enter)); // 确认文本（退出输入态）
        assert!(!app.agent.pending_question.as_ref().unwrap().typing);
        assert_eq!(
            app.agent.pending_question.as_ref().unwrap().custom[1]
                .as_ref()
                .map(|f| f.text.as_str()),
            Some("自定义")
        );
    }

    /// 在选项上直接打字 → 跳进自由文本（对标 codex：typing jumps into notes），
    /// 不必先移到「其它」
    #[tokio::test]
    async fn question_typing_jumps_into_freeform() {
        let mut app = test_app().await;
        app.phase = AppPhase::WaitingQuestion;
        app.agent.pending_question = Some(qctx()); // 题 0 单选，2 选项 → 「其它」下标 2
        app.handle_question_key(key(KeyCode::Char('自')));
        let q = app.agent.pending_question.as_ref().unwrap();
        assert!(q.typing, "在选项上打字应跳进自由文本输入");
        assert_eq!(
            q.custom[0].as_ref().map(|f| f.text.as_str()),
            Some("自"),
            "首字已进 custom"
        );
        assert_eq!(q.cursor, 2, "光标移到「其它」项");
    }

    /// 自由文本输入态回车＝提交：单选推进到下一题（原 bug：只退出输入态、答不了）
    #[tokio::test]
    async fn question_free_text_enter_advances_single() {
        let mut app = test_app().await;
        app.phase = AppPhase::WaitingQuestion;
        app.agent.pending_question = Some(qctx()); // 两题，当前题 0（单选）
        for ch in "自定义".chars() {
            app.handle_question_key(key(KeyCode::Char(ch)));
        }
        app.handle_question_key(key(KeyCode::Enter)); // 提交
        let q = app
            .agent
            .pending_question
            .as_ref()
            .expect("未到最后一题，留在浮层");
        assert_eq!(q.current, 1, "单选自由文本回车应推进到下一题");
        assert_eq!(
            q.custom[0].as_ref().map(|f| f.text.as_str()),
            Some("自定义")
        );
        assert!(!q.typing, "已退出输入态");
    }

    /// 最后一题自由文本回车 → 整批提交（自定义答案随回执带回）
    #[tokio::test]
    async fn question_free_text_enter_submits_last() {
        let mut app = test_app().await;
        app.phase = AppPhase::WaitingQuestion;
        let mut c = qctx();
        c.questions.truncate(1); // 只留题 0（单选），成为最后一题
        c.selected.truncate(1);
        c.custom.truncate(1);
        app.agent.pending_question = Some(c);
        for ch in "自由答案".chars() {
            app.handle_question_key(key(KeyCode::Char(ch)));
        }
        app.handle_question_key(key(KeyCode::Enter));
        match &app.agent.pending_question_answer {
            Some(QuestionAnswer::Picked(a)) => {
                assert_eq!(a.len(), 1);
                assert_eq!(a[0].custom.as_deref(), Some("自由答案"));
            }
            o => panic!("应提交: {o:?}"),
        }
        assert!(app.agent.pending_question.is_none(), "提交后清空浮层");
    }

    /// 提问期间历史可滚动：滚动键放行给对话区（面板只占底部，历史照读），
    /// 面板自身的 ↑↓ 仍归选项光标
    #[tokio::test]
    async fn question_allows_scrolling_history() {
        let mut app = test_app().await;
        app.phase = AppPhase::WaitingQuestion;
        app.agent.pending_question = Some(qctx());
        let cur_before = app.agent.pending_question.as_ref().unwrap().cursor;
        // Shift+↑：滚历史（auto_follow 关掉），不动选项光标
        app.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::SHIFT));
        assert!(
            app.active_scroll().is_some_and(|s| !s.auto_follow),
            "提问期间 Shift+↑ 应滚历史"
        );
        assert_eq!(
            app.agent.pending_question.as_ref().unwrap().cursor,
            cur_before,
            "滚动不应移动选项光标"
        );
        // 普通 ↑/↓：仍归选项光标（下移一位）
        app.handle_key(key(KeyCode::Down));
        assert_eq!(
            app.agent.pending_question.as_ref().unwrap().cursor,
            cur_before + 1,
            "普通方向键仍归选项光标"
        );
    }

    /// 自由文本中间编辑：经 handle_question_key 左右移 + 中间插入 + Delete 生效
    #[tokio::test]
    async fn question_free_text_mid_edit() {
        let mut app = test_app().await;
        app.phase = AppPhase::WaitingQuestion;
        app.agent.pending_question = Some(qctx()); // 题 0 单选，2 选项 → 「其它」下标 2
        for ch in "abc".chars() {
            app.handle_question_key(key(KeyCode::Char(ch)));
        }
        // 左移两次到 'b' 前，插入 'X'
        app.handle_question_key(key(KeyCode::Left));
        app.handle_question_key(key(KeyCode::Left));
        app.handle_question_key(key(KeyCode::Char('X')));
        {
            let q = app.agent.pending_question.as_ref().unwrap();
            let f = q.custom[0].as_ref().expect("已有文本");
            assert_eq!(f.text, "aXbc", "字符插在光标处（不是追加）");
            assert_eq!(f.cursor, 2, "光标停在 X 之后");
        }
        // Delete 删光标处的 'b'
        app.handle_question_key(key(KeyCode::Delete));
        let q = app.agent.pending_question.as_ref().unwrap();
        assert_eq!(q.custom[0].as_ref().unwrap().text, "aXc");
    }

    /// 输入失焦（点过对话流）时：方向键滚对话流（不翻历史）；打字重获焦点
    #[tokio::test]
    async fn blurred_input_arrows_scroll_chat_not_history() {
        let mut app = test_app().await;
        app.input.push_history("旧消息");
        app.input_focused = false;
        // 失焦 ↑：滚对话流（auto_follow 关掉），不翻历史
        app.handle_key(key(KeyCode::Up));
        assert!(app.input.text.is_empty(), "失焦 ↑ 不该翻历史");
        assert!(
            app.active_scroll().is_some_and(|s| !s.auto_follow),
            "失焦 ↑ 应滚对话流"
        );
        // 打字：重获焦点，字符进输入
        app.handle_key(key(KeyCode::Char('x')));
        assert!(app.input_focused, "打字应重获焦点");
        assert_eq!(app.input.text, "x");
    }

    /// 默认失焦启动：终端把滚轮转成方向键时，一进来就能滚对话流，无需先点对话流
    ///（默认失焦是「滚轮滚不了信息流」这个反复出现的 bug 的兜底；聚焦后由
    /// 打字或点输入框触发，见 blurred_input_arrows_scroll_chat_not_history）
    #[tokio::test]
    async fn default_starts_blurred_wheel_scrolls_chat() {
        let mut app = test_app().await;
        app.input.push_history("旧消息");
        assert!(!app.input_focused, "默认应失焦启动");
        // 失焦态下滚轮被终端转成的 ↑：应滚对话流、不把历史塞进输入框
        app.handle_key(key(KeyCode::Up));
        assert!(app.input.text.is_empty(), "默认 ↑ 不该翻历史");
        assert!(
            app.active_scroll().is_some_and(|s| !s.auto_follow),
            "默认 ↑ 应滚对话流"
        );
    }

    /// 聚焦（编辑态）下：运行中 ↑（终端把滚轮转成的方向键）滚对话流，不翻历史；
    /// 空闲时回到 shell 习惯：↑ 翻历史
    #[tokio::test]
    async fn busy_arrows_scroll_chat_idle_arrows_history() {
        let mut app = test_app().await;
        app.input_focused = true;
        app.input.push_history("旧消息");
        // 运行中、焦点在输入框：↑ 滚对话流（不翻历史）
        app.phase = AppPhase::Streaming;
        app.handle_key(key(KeyCode::Up));
        assert!(app.input.text.is_empty(), "运行中 ↑ 不该翻历史");
        assert!(
            app.active_scroll().is_some_and(|s| !s.auto_follow),
            "运行中 ↑ 应滚对话流"
        );
        // 空闲：↑ 翻历史
        app.phase = AppPhase::Idle;
        app.main.scroll.auto_follow = true;
        app.handle_key(key(KeyCode::Up));
        assert_eq!(app.input.text, "旧消息", "空闲 ↑ 翻历史");
    }
}
