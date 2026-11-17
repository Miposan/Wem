//! 键盘事件处理（impl App 扩展）
//!
//! handle_key 路由所有按键到对应子 struct 或编排方法。

use std::time::Instant;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use wem_protocol::permission::ApprovalDecision;

use crate::app::agent_comm::{FreeText, Outgoing};
use crate::app::config_form::ConfigStage;
use crate::app::{App, AppPhase, Modal, ObserveTarget, OverlayKind};

/// 单行语义的文本归一：换行与回车压成空格（过滤词 / 字段值 / 单行答案共用）
fn flatten_lines(text: &str) -> String {
    text.replace("\r\n", " ").replace(['\n', '\r'], " ")
}

/// 退出武装窗口：空闲时第一次 ⌃C 只进入武装态（提示再按一次），窗口内第二击
/// 才真退出。与 Claude Code 的 800ms 双击、Codex/CodeWhale 的武装窗口同量级
const QUIT_ARM_WINDOW: std::time::Duration = std::time::Duration::from_secs(1);

/// 审批卡的防误触窗口：卡片弹出后这段时间内的按键不作数（打字途中的回车
/// 不能算「用户已允许」）。Claude Code 用 200ms，理由同：人的按键间隔 50-150ms
const APPROVAL_GRACE: std::time::Duration = std::time::Duration::from_millis(200);

/// 切换某题的选中项（多选勾选/取消）
fn toggle_selected(sel: &mut Vec<usize>, idx: usize) {
    if let Some(pos) = sel.iter().position(|&x| x == idx) {
        sel.remove(pos);
    } else {
        sel.push(idx);
    }
}

/// 前进到下一题；已是最后一题则整批提交（None = 继续留浮层）
fn advance(
    q: &mut super::agent_comm::PendingQuestionCtx,
) -> Option<super::agent_comm::QuestionAnswer> {
    if q.current + 1 < q.questions.len() {
        q.current += 1;
        q.cursor = 0;
        q.typing = false;
        None
    } else {
        Some(super::agent_comm::QuestionAnswer::Picked(q.build_answers()))
    }
}

/// 切到相邻题：只动游标（答案本来就按题存在数组里，回看不丢任何一题）。
/// 到边界无操作——不回绕，避免「一路回车到底再回车又回第一题」的意外
fn switch_question(q: &mut super::agent_comm::PendingQuestionCtx, next: bool) {
    let target = if next {
        q.current + 1
    } else {
        q.current.saturating_sub(1)
    };
    if target < q.questions.len() {
        q.current = target;
        q.cursor = 0;
        q.typing = false;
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
        if self.landing {
            self.handle_landing_key(key);
            return;
        }
        // 浮层 / 审批 / 提问挂起时按键归它们（模态交互优先）。判据与
        // 「输入框能不能打字」同一个（App::modal）——各列一遍必漂移
        match self.modal() {
            Some(Modal::Picker) => {
                self.handle_picker_key(key);
                return;
            }
            Some(Modal::Context) => {
                self.handle_context_key(key);
                return;
            }
            Some(Modal::Approval) => {
                self.handle_approval_key(key);
                return;
            }
            Some(Modal::Question) => {
                // 提问面板占底部、历史上方可读——滚动键放行给对话区（提问
                // 期间也能翻看历史），其余键归面板
                if !self.view_scroll_key(key, false) {
                    self.handle_question_key(key);
                }
                return;
            }
            None => {}
        }
        // 执行单元环：Alt+←/→ 切换观察视图、Ctrl+X 终止当前单元
        if self.handle_observe_key(key) {
            return;
        }

        // 只读态（观察任务）：滚动键放行（看输出要能翻页），其余一律不进输入区。
        // 不加这道闸，「只读」就只是渲染层的样子——字符照旧改草稿、回车照旧把
        // 消息静默发给主 agent（用户以为发给了这个任务）。
        // Esc 必须放行：它是观察视图的退出口（handle_esc 里「退一层回主
        // 对话」）——闸把它一并吞掉，用户在任务页里就真的退不出来了
        if !self.input_editable() {
            if matches!(key.code, KeyCode::Esc) {
                self.handle_esc();
                return;
            }
            self.view_scroll_key(key, true);
            return;
        }

        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);

        // 焦点：输入框失焦时（点过对话流），裸方向键 / 翻页键滚对话流——终端常把
        // 滚轮转成方向键，失焦态下这就是滚轮的主用键。其余普通键（字符、退格、
        // 回车、Tab）重获焦点，照常编辑
        if !self.input_focused && self.input_editable() {
            let bare = !ctrl && !alt;
            // 失焦态裸 ↑/↓ 也算滚动（聚焦时 ↑/↓ 归输入历史与光标）
            if bare && self.view_scroll_key(key, true) {
                return;
            }
            if bare {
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
                // Ctrl+D：删光标处一个字符（readline 惯例；Del 键等价，
                // 但纯键盘用户的手不在方向键区。空输入不做 EOF——TUI 不退出）
                KeyCode::Char('d') => {
                    self.input.delete();
                    return;
                }
                // 恒可用的换行键：crossterm 把 ⌃J 送成 Char('j')+CONTROL（⌃M
                // 在 unix 是裸 ⏎、在 Windows 是 Char('m')+CONTROL）。未协商
                // 增强键盘的终端里 ⇧⏎ 与 ⏎ 同字节，这两个是唯一稳的插行入口
                KeyCode::Char('j') | KeyCode::Char('m') => {
                    self.input.insert_newline();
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
                KeyCode::Char('d') => {
                    self.input.delete_word_forward();
                    return;
                }
                KeyCode::Backspace => {
                    self.input.delete_word_back();
                    return;
                }
                // Alt+↑：取回排队的输入（Pi 的 edit-queued 范式）
                KeyCode::Up => {
                    self.request_dequeue_all();
                    return;
                }
                _ => {}
            }
        }

        // 视图滚动键（Shift+↑/↓ / PgUp·PgDn / ⌃Home·End）：与提问面板放行
        // 那一路共用同一份实现；聚焦输入框时裸 ↑/↓ 归历史与光标，不算滚动
        if self.view_scroll_key(key, false) {
            return;
        }

        match key.code {
            // 回车带任意修饰都当换行（⇧⏎ + ⌃⏎/⌥⏎ 兜底）：只有裸 ⏎ 才是提交。
            // 终端能区分 ⇧⏎ 时它就是最顺手的换行键，区分不了时 ⌃J 恒可用
            KeyCode::Enter
                if key.modifiers.intersects(
                    KeyModifiers::SHIFT | KeyModifiers::CONTROL | KeyModifiers::ALT,
                ) =>
            {
                self.input.insert_newline()
            }
            KeyCode::Enter => self.submit_input(),
            // Esc 优先级链：运行中＝中断本轮；空闲有排队＝取回排队；
            // 空闲有草稿＝清空草稿（可 ↑ 找回）；空草稿＝不抢键
            KeyCode::Esc => self.handle_esc(),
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
            // ↑/↓：语义按输入状态分派，集中在 arrow_key
            KeyCode::Up => self.arrow_key(true),
            KeyCode::Down => self.arrow_key(false),
            _ => {}
        }
    }

    /// 视图滚动键（三处按键分发共用这一份）：Shift+↑/↓ 逐行、PgUp/PgDn 翻页、
    /// ⌃Home/End 跳首尾。返回是否已当作滚动处理。
    /// plain_arrows：裸 ↑/↓ 是否也算滚动——输入框失焦时为真（终端常把滚轮转成
    /// 方向键），聚焦与提问面板时为假（↑/↓ 归历史、光标与选项导航）
    fn view_scroll_key(&mut self, key: KeyEvent, plain_arrows: bool) -> bool {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let arrows_scroll = plain_arrows || key.modifiers.contains(KeyModifiers::SHIFT);
        // 页大小按当前视图的可视行数（此前三处都写死 10 行，与小窗口/大窗口
        // 的实际一屏不符）
        let page = self.view_page_rows();
        match key.code {
            KeyCode::Up if arrows_scroll => self.scroll_up_view(1),
            KeyCode::Down if arrows_scroll => self.scroll_down_view(1),
            KeyCode::PageUp => self.scroll_up_view(page),
            KeyCode::PageDown => self.scroll_down_view(page),
            // ⌃Home/End 归滚动，但 ⌃⌥ 组合仍留给输入框的行首尾（AltGr 报 Ctrl+Alt）
            KeyCode::Home if ctrl && !alt => self.scroll_to_top(),
            KeyCode::End if ctrl && !alt => self.scroll_to_bottom(),
            _ => return false,
        }
        true
    }

    /// 翻页步长 = 当前视图可视行数减 1（留一行重叠，与 ContextViewState::page_rows
    /// 同口径）。chat_area 由上一帧渲染回写；首帧前或空视图兜底 1 行
    fn view_page_rows(&self) -> u16 {
        self.active_scroll()
            .map_or(0, |scroll| scroll.chat_area.height)
            .saturating_sub(1)
            .max(1)
    }

    /// ↑/↓ 的语义由输入状态决定，一处集中：命令补全菜单 → 多行光标 → 视图滚动。
    /// 多行草稿内先跨行移动光标；到首 / 末行（或单行草稿）后滚视图：
    ///
    /// 一键一义：终端常把鼠标滚轮转成方向键（备用屏 alternate-scroll），
    /// 滚轮的意图永远是「看对话」不是「翻草稿」——所以 ↑/↓ 任何时候都滚视图，
    /// 不按草稿空不空分叉（分叉本身是补丁：同一按键的行为取决于看不看得见
    /// 的状态）。输入历史专归 Ctrl+P/N，Ctrl+R 另作搜索。
    /// 视图滚动另有 Shift+↑/↓、PgUp/PgDn 与滚轮事件
    fn arrow_key(&mut self, up: bool) {
        if !self.input_editable() {
            return;
        }
        // 命令补全有候选才归菜单；忙时候选恒空（cmd_candidates 在非 Idle
        // 直接返回），此时 '/' 草稿的 ↑/↓ 照常滚视图——此前无条件走近路，
        // 运行中打命令后 ↑/↓ 完全失效
        if self.input.text.starts_with('/') && !self.cmd_candidates().is_empty() {
            self.move_cmd_selection(up);
            return;
        }
        let moved = if up {
            self.input.move_up()
        } else {
            self.input.move_down()
        };
        if !moved {
            if up {
                self.scroll_up_view(1);
            } else {
                self.scroll_down_view(1);
            }
        }
    }

    /// 粘贴事件（bracketed paste 整块到达；多行原样进输入框，不自动执行）。
    ///
    /// 路由判据与按键共用同一份（App::modal）：**粘贴跟随此刻真正持有输入位
    /// 的那一处**。此前只特判配置表单、其余一律塞主输入框——提问答题、浮层
    /// 过滤时文本掉进看不见的缓冲，模态一关，草稿里凭空多出一段
    pub fn handle_paste(&mut self, text: &str) {
        if self.landing {
            self.landing_state.filter.push_str(&flatten_lines(text));
            return;
        }
        match self.modal() {
            Some(Modal::Picker) => self.paste_into_picker(text),
            Some(Modal::Context) => self.note_paste_ignored(),
            Some(Modal::Question) => self.paste_into_question(text),
            // 审批卡没有文本输入位：丢弃并明说（静默进隐藏缓冲最坏）
            Some(Modal::Approval) => self.note_paste_ignored(),
            None => self.input.insert_paste(text),
        }
    }

    /// 浮层内粘贴：进该浮层自己的输入位（配置编辑缓冲 / 选择层过滤词 /
    /// 会话与历史过滤词）。没有输入位的浮层（帮助、快照、模型列表）放弃并提示
    fn paste_into_picker(&mut self, text: &str) {
        let flat = flatten_lines(text);
        match self.picker.kind {
            OverlayKind::Config => {
                if let Some(buf) = self.config_form.editing.as_mut() {
                    buf.push_str(&flat); // 字段值单行语义：换行压成空格
                } else if matches!(
                    self.config_form.stage,
                    ConfigStage::PickModel | ConfigStage::PickDefault
                ) {
                    self.config_form.pick_filter.push_str(&flat);
                } else {
                    self.note_paste_ignored();
                }
            }
            OverlayKind::History => self.picker.history_filter.push_str(&flat),
            _ => self.note_paste_ignored(),
        }
    }

    /// 提问面板内粘贴：只在「其它…」自由文本输入态收（答案单行语义，换行压平）；
    /// 选项态没有输入位，提示后放弃
    fn paste_into_question(&mut self, text: &str) {
        let flat = flatten_lines(text);
        if let Some(q) = self.agent.pending_question.as_mut()
            && q.typing
        {
            // 粘贴也是交互：自动解决倒计时据此暂停（键盘路径已置位，
            // 唯独粘贴不置——长答案粘到一半被倒计时截断）
            q.interacted = true;
            let cur = q.current;
            if let Some(ft) = q.custom.get_mut(cur).and_then(|c| c.as_mut()) {
                for c in flat.chars() {
                    ft.insert_char(c);
                }
                return;
            }
        }
        self.note_paste_ignored();
    }

    /// 粘贴落到没有输入位的地方：轻提示（输入框标题），不静默吞掉
    fn note_paste_ignored(&mut self) {
        self.toast = Some(("此处不接受粘贴".into(), Instant::now()));
        self.needs_redraw = true;
    }

    /// 浮层按键路由（kind 决定行为）
    fn handle_picker_key(&mut self, key: KeyEvent) {
        match self.picker.kind {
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

    fn handle_context_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => self.context_view.close(),
            KeyCode::Tab | KeyCode::Right => self.context_view.next_section(),
            KeyCode::BackTab | KeyCode::Left => self.context_view.prev_section(),
            KeyCode::Char('1') => self
                .context_view
                .set_section(crate::app::ContextSection::Environment),
            KeyCode::Char('2') => self
                .context_view
                .set_section(crate::app::ContextSection::Messages),
            KeyCode::Up | KeyCode::Char('k') => self.context_view.scroll_by(-1),
            KeyCode::Down | KeyCode::Char('j') => self.context_view.scroll_by(1),
            KeyCode::PageUp => self
                .context_view
                .scroll_by(-(self.context_view.page_rows() as isize)),
            KeyCode::PageDown => self
                .context_view
                .scroll_by(self.context_view.page_rows() as isize),
            KeyCode::Home => self.context_view.scroll_to_top(),
            KeyCode::End => self.context_view.scroll_to_end(),
            KeyCode::Char('r') => self.request_context(),
            _ => {}
        }
        self.needs_redraw = true;
    }

    /// 执行单元环键：Alt+←/→ 循环切换观察视图、Ctrl+X 终止当前观察单元。
    /// Ctrl+←/→ 归还 readline 词间跳转（一键一义）：Ctrl 方向键在任何终端
    /// 里都是词移动的肌肉记忆，此前被观察环劫持——写长句时按一下整个视图
    /// 被切走、回车目标也跟着变。其余键照常路由
    fn handle_observe_key(&mut self, key: KeyEvent) -> bool {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        if !ctrl && !alt {
            return false;
        }
        match key.code {
            KeyCode::Left if ctrl => {
                self.input.move_word_left();
                true
            }
            KeyCode::Right if ctrl => {
                self.input.move_word_right();
                true
            }
            // Left/Right 走到这里只剩 Alt 组合（Ctrl 已被上面两个分支收走）
            KeyCode::Left => {
                self.cycle_observe(-1);
                true
            }
            KeyCode::Right => {
                self.cycle_observe(1);
                true
            }
            KeyCode::Char('x') => {
                self.request_stop();
                true
            }
            _ => false,
        }
    }

    /// /rewind 回退点列表：导航 + Enter 立即提交回退命令。
    /// 无过滤词，导航走公共实现
    fn handle_rewind_key(&mut self, key: KeyEvent) {
        let len = self.picker.rewind_points.len();
        if super::overlay::list_nav_key(key, &mut self.picker.selected, len, None, &[]) {
            return;
        }
        match key.code {
            KeyCode::Enter => {
                let point_id = self
                    .picker
                    .rewind_points
                    .get(self.picker.selected)
                    .map(|item| item.id.clone());
                if let Some(point_id) = point_id {
                    self.request_rewind(point_id);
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
    /// 导航 / 过滤 / 退格走公共实现（overlay::list_nav_key）
    fn handle_history_picker_key(&mut self, key: KeyEvent) {
        let len = self.picker.filtered_history(&self.input.history).len();
        if super::overlay::list_nav_key(
            key,
            &mut self.picker.selected,
            len,
            Some(&mut self.picker.history_filter),
            &[],
        ) {
            return;
        }
        match key.code {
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
            KeyCode::Esc => self.picker.close(),
            _ => {}
        }
    }

    /// 独立启动页：过滤输入 + 导航 + 进入/新建/删除（删除两段确认）。
    /// vim 键 j/k/d 只在未输入过滤、且不带修饰键时生效——过滤中它们是普通
    /// 字符（否则含这三个字母的标题永远无法输入）；带 ⌃/⌥ 的组合一律不进
    /// 动作也不进过滤词（对齐主输入框的既有守卫，此前 ⌃D 会直接删会话）
    fn handle_landing_key(&mut self, key: KeyEvent) {
        let bare = !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        let (resume, create, destroy, reload) = {
            let landing = &mut self.landing_state;
            if landing.confirm_delete && !matches!(key.code, KeyCode::Char('d') | KeyCode::Esc) {
                landing.confirm_delete = false;
            }
            let len = landing.filtered_sessions().len();
            let typing = !landing.filter.is_empty();
            if super::overlay::list_nav_key(
                key,
                &mut landing.selected,
                len,
                Some(&mut landing.filter),
                &['d', 'n'],
            ) {
                return;
            }
            let mut resume = None;
            let mut create = false;
            let mut destroy = None;
            let mut reload = false;
            match key.code {
                KeyCode::Enter => {
                    resume = landing
                        .filtered_sessions()
                        .get(landing.selected)
                        .map(|item| item.id.clone());
                }
                KeyCode::Char('n') if bare && !typing => create = true,
                KeyCode::Char('d') if bare && !typing => {
                    if landing.confirm_delete {
                        destroy = landing
                            .filtered_sessions()
                            .get(landing.selected)
                            .map(|item| item.id.clone());
                        landing.confirm_delete = false;
                    } else {
                        landing.confirm_delete = true;
                    }
                }
                KeyCode::Tab => {
                    landing.scope = match landing.scope {
                        crate::app::LandingScope::Project => crate::app::LandingScope::All,
                        crate::app::LandingScope::All => crate::app::LandingScope::Project,
                    };
                    reload = true;
                }
                _ => {}
            }
            (resume, create, destroy, reload)
        };
        if let Some(session_id) = resume {
            self.request_resume_session(session_id);
        }
        if create {
            self.request_new_session();
        }
        if let Some(session_id) = destroy {
            self.request_destroy_session(session_id);
        }
        if reload {
            self.request_reload_sessions();
        }
        self.needs_redraw = true;
    }

    /// Model 浮层：导航 + 切换（选中项立即提交会话模型命令）。
    /// 无过滤词（模型列表不接受过滤输入），导航走公共实现
    fn handle_model_picker_key(&mut self, key: KeyEvent) {
        let len = self.agent.models.len();
        if super::overlay::list_nav_key(key, &mut self.picker.selected, len, None, &[]) {
            return;
        }
        match key.code {
            KeyCode::Enter => {
                let picked = self.agent.models.get(self.picker.selected).cloned();
                if let Some(model) = picked {
                    self.request_session_model(model);
                    self.picker.close();
                }
            }
            KeyCode::Esc => self.picker.close(),
            _ => {}
        }
    }

    fn handle_approval_key(&mut self, key: KeyEvent) {
        // 防误触窗口：卡片刚弹出的一小段时间忽略按键——用户打字途中的回车
        // 若与弹卡同帧到达，会被当成「允许高危操作」。人的按键间隔 50-150ms
        if let Some(ctx) = self.agent.pending_permission_ctx.as_ref()
            && ctx.shown_at.elapsed() < APPROVAL_GRACE
        {
            return;
        }
        // ⌃O：展开/收起完整参数（安全审查要能看全待批的命令原文）
        if key.code == KeyCode::Char('o') && key.modifiers.contains(KeyModifiers::CONTROL) {
            if let Some(ctx) = self.agent.pending_permission_ctx.as_mut() {
                ctx.expanded = !ctx.expanded;
            }
            self.needs_redraw = true;
            return;
        }
        match key.code {
            KeyCode::Char('y') | KeyCode::Enter => {
                self.request_permission(ApprovalDecision::AllowOnce);
            }
            KeyCode::Char('a') => {
                // 没有可固化的规则时 a 键不动作：卡片本身就不显示这个键
                //（ui/approval.rs 按 has_always 过滤），静默降级成「允许一次」
                // 等于让用户按了个不存在的键却批准了高危操作
                let Some(rule) = self
                    .agent
                    .pending_permission_ctx
                    .as_ref()
                    .and_then(|c| c.suggested_rule())
                else {
                    self.toast = Some((
                        "该工具没有可固化的规则：按 y 允许一次".into(),
                        Instant::now(),
                    ));
                    self.needs_redraw = true;
                    return;
                };
                self.request_permission(ApprovalDecision::AllowAlways { rule });
            }
            // d：拒绝并始终（同一建议规则值，方向为 deny）
            KeyCode::Char('d') => {
                let Some(rule) = self
                    .agent
                    .pending_permission_ctx
                    .as_ref()
                    .and_then(|c| c.suggested_rule())
                else {
                    self.toast = Some((
                        "该工具没有可固化的规则：按 n 拒绝一次".into(),
                        Instant::now(),
                    ));
                    self.needs_redraw = true;
                    return;
                };
                self.request_permission(ApprovalDecision::DenyAlways { rule });
            }
            KeyCode::Char('n') | KeyCode::Esc => {
                self.request_permission(ApprovalDecision::Deny);
            }
            _ => {}
        }
    }

    /// 提问浮层的键处理。光标 0..=options.len()（== options.len() 是「其它…」项）。
    /// 单选：↑↓/jk 移动、数字直选、Enter 选中并进下一题；多选：空格/数字切换勾选、
    /// Enter 确认本题进下一题；光标落在「其它…」时 Enter 进入自由文本输入（Enter
    /// 确认文本、Esc 取消）。整批最后一题提交即回执；Esc 在选项态放弃整批。
    fn handle_question_key(&mut self, key: KeyEvent) {
        // take 出来在本地推进，最后按结果放回——避免嵌套借用
        let Some(mut q) = self.agent.pending_question.take() else {
            return;
        };
        // 已作答待发送：面板保持不接受编辑（发送失败会退回作答态，用户可再提交）
        if q.submitted.is_some() {
            self.agent.pending_question = Some(q);
            return;
        }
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
                // 题间切换：←/⇧⇥ 回上一题、→/⇥ 去下一题（多题提问能回头改答案）
                KeyCode::Left | KeyCode::BackTab => switch_question(&mut q, false),
                KeyCode::Right | KeyCode::Tab => switch_question(&mut q, true),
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
        // 提交不改数据结构：答案落进 ctx.submitted，面板存续到发送完成
        //（成功才清 ctx、失败退回作答态）——「面板消失但 phase 还等着」的空窗
        // 与「失败后无面板无输入框」的死态都从这一处消除
        if let Some(answer) = submit {
            q.submitted = Some(answer);
        }
        self.agent.pending_question = Some(q);
        self.request_question_answer();
    }

    fn handle_ctrl_c(&mut self) {
        // 有选区先复制——「当前视图」的选区，不是主视图的（观察子 agent 时
        // 选中了内容再按 Ctrl+C，此前落到下面的停止分支，把这个子 agent 杀了）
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
        // 待审批 / 待作答：清掉挂起的交互再取消（审批一并作废——abort 会让
        // 服务端把这条审批按拒绝收敛），不留半悬状态。判据用数据（modal）而
        // 非 phase——数据才是「此刻卡在等用户」的真相
        if matches!(self.modal(), Some(Modal::Approval | Modal::Question)) {
            self.agent.pending_permission_ctx = None;
            self.agent.pending_question = None;
            self.request_abort();
            return;
        }
        // 观察视图：看得见谁就停谁——Ctrl+C 与 Ctrl+X 同效，停当前观察的
        // 子 agent / 任务；主 agent 不受影响（回主视图再按才是停它）
        if self.units.observe != crate::app::ObserveTarget::Main {
            self.request_stop();
            return;
        }
        match self.phase {
            AppPhase::Idle => self.request_quit(),
            AppPhase::Cancelling => {
                self.phase = AppPhase::Idle;
                self.agent.cancel_started = None;
            }
            _ => self.request_abort(),
        }
    }

    /// Esc 优先级链（主对话视图）：运行中＝中断本轮；空闲有排队＝取回排队；
    /// 空闲有草稿＝清空草稿（可 ↑ 找回）；空草稿空闲＝返回启动页。
    ///
    /// 「停」与「退」分给两个键是参考产品的一致做法（Codex 的 Esc 默认就是
    /// interrupt_turn）——此前 Esc 无绑定，想中断只能按空闲会退出的 ⌃C
    fn handle_esc(&mut self) {
        // 选区是最浅层的「现场」：先清选区（Ctrl+C 已复制过内容）。此前没有
        // 这一层，流式中拖选文字后按 Esc 想取消选区，结果中断了整轮
        if let Some(view) = self.active_view_mut()
            && view.scroll.selection.has_selection()
        {
            view.scroll.selection.clear();
            self.needs_redraw = true;
            return;
        }
        // 观察视图（子 agent / 任务）的退一层语义：Esc = 回主对话。
        // 此前没有这一层，Esc 从观察视图一路穿透到「空草稿返回启动页」——
        // 在任务页按 Esc 直接被踢出会话（实拍「卡在任务视图」）
        if self.units.observe != crate::app::ObserveTarget::Main {
            self.request_observe(crate::app::ObserveTarget::Main);
            return;
        }
        if self.phase.is_busy() && self.phase != AppPhase::Cancelling {
            self.request_abort();
            return;
        }
        if !self.agent.queued_inputs.is_empty() {
            self.request_dequeue_all();
            return;
        }
        if !self.input.text.is_empty() {
            self.stash_draft("草稿已存入历史（↑ 可找回）");
            return;
        }
        self.return_to_landing();
    }

    /// 退出守卫（空闲态 ⌃C）：草稿非空先把草稿收进历史、不退出；草稿空则进入
    /// 武装态，窗口内第二击才真退出。参考产品都做两段式——退出是终端里最高频
    /// 的肌肉记忆键，而草稿与文档编辑丢了没有恢复途径
    fn request_quit(&mut self) {
        if !self.input.text.is_empty() {
            self.stash_draft("草稿已存入历史（再按 ⌃C 退出）");
            return;
        }
        let armed = self
            .quit_armed_at
            .is_some_and(|at| at.elapsed() < QUIT_ARM_WINDOW);
        if armed {
            self.running = false;
        } else {
            self.quit_armed_at = Some(Instant::now());
            self.toast = Some(("再按一次 ⌃C 退出".into(), Instant::now()));
            self.needs_redraw = true;
        }
    }

    /// 把输入框草稿收进历史并清空（↑/⌃R 可找回），输入框标题给一行回执
    fn stash_draft(&mut self, note: &str) {
        let text = std::mem::take(&mut self.input.text);
        self.input.cursor = 0;
        if !text.trim().is_empty() {
            self.input.push_history(&text);
        }
        self.input.history_index = 0;
        self.toast = Some((note.into(), Instant::now()));
        self.needs_redraw = true;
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
        // 目标 = 输入栏当前跟的视图：观察子 agent 时发给它（send_to_sub_agent 语义
        // ——运行中追加指令 / 待机派活 / 休眠唤醒），否则发给主 agent。斜杠命令
        // 不受影响（上面已返回）
        let outgoing = match &self.units.observe {
            ObserveTarget::Sub(id) => Outgoing::to_sub(id.clone(), text),
            _ => Outgoing::to_main(text),
        };
        // 主 agent 输入不本地回显：InputQueued / InputClaimed 是输入显示的
        // 唯一来源。这里只进入等待态；用户消息由 agent_events 在 InputClaimed
        // 时推进对话流。子 agent 输入进它自己的观察视图。
        if outgoing.agent.is_none() && self.phase == AppPhase::Idle {
            self.phase = AppPhase::Thinking;
            // 新一轮从这一刻起算静默：上一轮的最后一个事件可能已是几分钟前
            self.touch_activity();
            self.main.chat.streaming_text.clear();
            self.main.chat.streaming_thinking.clear();
            self.main.scroll.auto_follow = true;
        }
        self.request_outgoing(outgoing);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::ChatEntry;
    use crate::app::async_ops::BackendCommand;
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
        let command = app.drain_backend_commands().pop().expect("应提交后台命令");
        match command.command {
            BackendCommand::Chat { text, .. } => {
                assert_eq!(text, "排队消息", "应交给服务端排队");
            }
            _ => panic!("主输入应提交 Chat 命令"),
        }
    }

    /// 提交只进入等待态；用户消息等待 InputClaimed 事件，避免本地回显后
    /// 再被事件流重复插入一次。
    #[tokio::test]
    async fn idle_submit_waits_for_claimed_event() {
        let mut app = test_app().await;
        app.phase = AppPhase::Idle;
        app.input.text = "现在发".into();
        app.input.cursor = app.input.text.len();
        app.submit_input();
        assert!(
            !app.main
                .chat
                .entries
                .iter()
                .any(|e| matches!(e, ChatEntry::UserMessage { .. })),
            "空闲提交不应本地回显"
        );
        assert_eq!(app.phase, AppPhase::Thinking, "提交后进入等待态");
    }

    /// 观察子 agent 时，输入栏跟随视图：回车提交带子 agent 目标的命令，
    /// **不进**主对话流
    #[tokio::test]
    async fn submit_while_observing_sub_routes_to_that_agent() {
        let mut app = test_app().await;
        app.units.set_observe(ObserveTarget::Sub("s1".into()));
        app.input.text = "给子 agent 的指令".into();
        app.input.cursor = app.input.text.len();
        app.submit_input();
        let command = app.drain_backend_commands().pop().expect("应提交后台命令");
        match command.command {
            BackendCommand::SubAgentChat { agent_id, text, .. } => {
                assert_eq!(agent_id, "s1", "目标是该子 agent");
                assert_eq!(text, "给子 agent 的指令");
            }
            _ => panic!("观察子 agent 时应提交 SubAgentChat 命令"),
        }
        assert!(
            !app.main
                .chat
                .entries
                .iter()
                .any(|e| matches!(e, ChatEntry::UserMessage { .. })),
            "发给子 agent 的消息不应进主对话流"
        );
    }

    /// ↑/↓ 一键一义：任何时候都滚对话流（滚轮被终端转成方向键的主落点），
    /// 不分草稿空不空；历史专归 Ctrl+P/N
    #[tokio::test]
    async fn empty_draft_arrows_scroll_and_ctrl_p_recalls_history() {
        let mut app = test_app().await;
        app.input_focused = true;
        app.input.push_history("旧消息");
        // 空草稿：↑ 滚对话流（不翻历史——翻历史会把旧输入塞进框里）
        app.handle_key(key(KeyCode::Up));
        assert!(app.input.text.is_empty(), "空草稿 ↑ 不该翻历史");
        assert!(
            app.active_scroll().is_some_and(|s| !s.auto_follow),
            "空草稿 ↑ 应滚对话流"
        );
        // 有草稿：↑ 同样滚对话流，行为不随草稿状态分叉
        app.main.scroll.auto_follow = true;
        app.input.text = "草稿".into();
        app.handle_key(key(KeyCode::Up));
        assert_eq!(app.input.text, "草稿", "有草稿 ↑ 也不该动草稿");
        assert!(
            app.active_scroll().is_some_and(|s| !s.auto_follow),
            "有草稿 ↑ 仍应滚对话流"
        );
        // Ctrl+P：翻出历史（离开草稿时暂存）
        app.handle_key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL));
        assert_eq!(app.input.text, "旧消息", "Ctrl+P 应翻出历史");
        // Ctrl+N：翻回「现在」恢复草稿（不再是清空——草稿有暂存）
        app.handle_key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::CONTROL));
        assert_eq!(app.input.text, "草稿", "Ctrl+N 应恢复草稿");
    }

    /// 多行草稿 ↑/↓ 先跨行移动光标；到首 / 末行后滚视图（历史归 Ctrl+P/N）
    #[tokio::test]
    async fn multi_line_draft_arrows_move_cursor_then_scroll() {
        let mut app = test_app().await;
        app.input_focused = true;
        app.input.push_history("旧消息");
        // 多行草稿、光标在末行：↑ 上移到首行，不动内容
        app.input.text = "第一行\n第二行".into();
        app.input.cursor = app.input.text.len();
        app.handle_key(key(KeyCode::Up));
        assert_eq!(
            app.input.text, "第一行\n第二行",
            "多行草稿未到首行 ↑ 只移光标"
        );
        // 已在首行，再 ↑ 滚视图：内容不动、视图开始滚动
        app.handle_key(key(KeyCode::Up));
        assert_eq!(app.input.text, "第一行\n第二行", "到首行后 ↑ 不动内容");
        assert!(
            app.active_scroll().is_some_and(|s| !s.auto_follow),
            "到首行后 ↑ 应滚对话流"
        );
    }

    /// 翻页步长按当前视图的可视行数（减一行重叠），不是写死的 10 行：
    /// 视口高 21 → 一页 20 行；聚焦态（↑/↓ 归历史）与失焦态（裸 ↑/↓ 滚视图）
    /// 走同一份滚动实现
    #[tokio::test]
    async fn page_keys_scroll_by_viewport_height() {
        let mut app = test_app().await;
        app.input_focused = true;
        app.main.scroll.chat_area = ratatui::layout::Rect::new(0, 2, 80, 21);

        app.handle_key(key(KeyCode::PageDown));
        assert_eq!(app.main.scroll.offset, 20, "翻一页 = 视口 21 行 - 1");

        app.handle_key(key(KeyCode::PageUp));
        assert_eq!(app.main.scroll.offset, 0, "上翻同样按一页");

        // 失焦态：裸 ↓ 也算滚动（滚轮被终端转成方向键的场景）
        app.input_focused = false;
        app.handle_key(key(KeyCode::Down));
        assert_eq!(app.main.scroll.offset, 1, "失焦时裸 ↓ 滚一行");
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
            submitted: None,
        }
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::from(code)
    }

    fn context_snapshot() -> wem_protocol::context::ContextSnapshot {
        wem_protocol::context::ContextSnapshot {
            session_id: "session-1".into(),
            agent_id: "main".into(),
            model: "test".into(),
            entries: vec![
                wem_protocol::context::ContextEntry::System("system".into()),
                wem_protocol::context::ContextEntry::Message(wem_protocol::message::Message::user(
                    "问题",
                )),
            ],
            stats: wem_protocol::context::ContextEntryStats {
                environment_count: 1,
                message_count: 1,
                message_by_kind: vec![(wem_protocol::message::MessageKind::User, 1)],
                message_by_sender: vec![("user".into(), 1)],
            },
            tokens: wem_protocol::context::ContextTokenUsage {
                system: 2,
                tools: 0,
                runtime: 0,
                hooks: 0,
                messages: 8,
                total: 10,
                budget: 100,
                tools_over_budget: false,
            },
            compact: wem_protocol::context::CompactStatus::Idle,
            last_usage: Default::default(),
            recent_usage: Vec::new(),
        }
    }

    #[tokio::test]
    async fn context_page_closes_with_escape() {
        let mut app = test_app().await;
        app.context_view.open(context_snapshot());
        assert_eq!(app.modal(), Some(Modal::Context));

        app.handle_key(key(KeyCode::Esc));

        assert!(!app.context_view.open);
        assert_eq!(app.modal(), None);
    }

    #[tokio::test]
    async fn context_tabs_follow_model_input_order() {
        let mut app = test_app().await;
        app.context_view.open(context_snapshot());

        app.handle_key(key(KeyCode::Tab));
        assert_eq!(
            app.context_view.section,
            crate::app::ContextSection::Environment
        );
        app.handle_key(key(KeyCode::Tab));
        assert_eq!(
            app.context_view.section,
            crate::app::ContextSection::Messages
        );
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
        let submitted = app
            .agent
            .pending_question
            .as_ref()
            .and_then(|q| q.submitted.as_ref());
        match submitted {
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
        match app
            .agent
            .pending_question
            .as_ref()
            .and_then(|q| q.submitted.as_ref())
        {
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
        match app
            .agent
            .pending_question
            .as_ref()
            .and_then(|q| q.submitted.as_ref())
        {
            Some(QuestionAnswer::Picked(a)) => {
                assert_eq!(a.len(), 1);
                assert_eq!(a[0].custom.as_deref(), Some("自由答案"));
            }
            o => panic!("应提交: {o:?}"),
        }
        // 提交不再清 ctx：面板存续到发送完成（成功清、失败退回作答态）
        assert!(
            app.agent.pending_question.is_some(),
            "已作答待发时 ctx 仍在（面板里显示「正在提交」）"
        );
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

    // ─── 键位重排：Esc 链 / 退出守卫 / 恒可用换行 ─────────────

    fn ctrl(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
    }

    /// Esc 运行中＝中断本轮（此前 Esc 无绑定，想中断只能按空闲会退出的 ⌃C）
    #[tokio::test]
    async fn esc_interrupts_while_busy() {
        let mut app = test_app().await;
        app.phase = AppPhase::Streaming;
        app.handle_key(key(KeyCode::Esc));
        assert_eq!(app.phase, AppPhase::Cancelling, "运行中 Esc 应中断");
    }

    /// Esc 空闲有排队＝取回排队；空闲有草稿＝清草稿并进历史（可 ↑ 找回）
    #[tokio::test]
    async fn esc_requeues_or_stashes_draft() {
        let mut app = test_app().await;
        app.phase = AppPhase::Idle;
        app.agent
            .queued_inputs
            .push(crate::app::agent_comm::QueuedInput {
                id: "q1".into(),
                text: "排队消息".into(),
                source: wem_protocol::session::InboundSource::User,
                delivery: wem_protocol::session::DeliveryMode::Steer,
            });
        app.handle_key(key(KeyCode::Esc));
        assert_eq!(
            app.agent.queued_inputs.len(),
            1,
            "条目等取回结果回来再删（RPC 失败不能把用户的字弄丢）"
        );
        assert!(
            matches!(
                app.drain_backend_commands()
                    .pop()
                    .map(|command| command.command),
                Some(BackendCommand::Dequeue { .. })
            ),
            "有排队时 Esc 应提交取回命令"
        );

        let mut app = test_app().await;
        app.phase = AppPhase::Idle;
        app.input.text = "半截草稿".into();
        app.input.cursor = app.input.text.len();
        app.handle_key(key(KeyCode::Esc));
        assert!(app.input.text.is_empty(), "草稿被清空");
        assert_eq!(
            app.input.history.last().map(String::as_str),
            Some("半截草稿"),
            "草稿进历史可找回"
        );
    }

    /// 空闲 ⌃C 两段式：第一击只武装（提示再按一次），窗口内第二击才退出
    #[tokio::test]
    async fn ctrl_c_requires_two_presses() {
        let mut app = test_app().await;
        app.phase = AppPhase::Idle;
        app.handle_key(ctrl('c'));
        assert!(app.running, "第一次 ⌃C 不退出");
        assert!(app.quit_armed_at.is_some(), "进入退出武装态");
        assert!(app.toast.is_some(), "应提示再按一次");
        app.handle_key(ctrl('c'));
        assert!(!app.running, "窗口内第二击退出");
    }

    /// 空闲 ⌃C 有草稿：先存草稿不退出（丢草稿是参考产品都专门防住的一类）
    #[tokio::test]
    async fn ctrl_c_stashes_draft_before_quitting() {
        let mut app = test_app().await;
        app.phase = AppPhase::Idle;
        app.input.text = "正在写".into();
        app.input.cursor = app.input.text.len();
        app.handle_key(ctrl('c'));
        assert!(app.running, "有草稿不退出");
        assert!(app.input.text.is_empty(), "草稿被收起");
        assert_eq!(
            app.input.history.last().map(String::as_str),
            Some("正在写"),
            "草稿进历史"
        );
    }

    /// 恒可用换行：⌃J / 带修饰的 ⏎ 插行；裸 ⏎ 仍是提交
    #[tokio::test]
    async fn ctrl_j_and_modified_enter_insert_newline() {
        let mut app = test_app().await;
        app.input_focused = true;
        app.input.text = "第一行".into();
        app.input.cursor = app.input.text.len();
        app.handle_key(ctrl('j'));
        assert_eq!(app.input.text, "第一行\n", "⌃J 插行（终端无关的兜底）");
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT));
        assert_eq!(app.input.text, "第一行\n\n", "⌥⏎ 插行");
        app.handle_key(key(KeyCode::Enter)); // 裸 ⏎：提交
        assert!(app.input.text.is_empty(), "裸 ⏎ 提交并清空输入框");
    }

    /// 多题提问可回退：⇥/⇧⇥ 切题不丢已答（答案按题存），到边界不越界
    #[tokio::test]
    async fn question_navigates_between_questions() {
        let mut app = test_app().await;
        app.phase = AppPhase::WaitingQuestion;
        let mut c = qctx();
        c.selected[0] = vec![1]; // 题 1 已答
        app.agent.pending_question = Some(c);
        app.handle_question_key(key(KeyCode::Tab)); // 下一题
        assert_eq!(app.agent.pending_question.as_ref().unwrap().current, 1);
        app.handle_question_key(key(KeyCode::BackTab)); // 回上一题
        let q = app.agent.pending_question.as_ref().unwrap();
        assert_eq!(q.current, 0);
        assert_eq!(q.selected[0], vec![1], "回看时已答的题还在");
        app.handle_question_key(key(KeyCode::Left)); // 已在首题：不越界
        assert_eq!(app.agent.pending_question.as_ref().unwrap().current, 0);
    }

    /// 审批防误触：弹卡最初 200ms 内的按键不作数——打字途中的回车不等于允许
    #[tokio::test]
    async fn approval_ignores_keys_during_grace_window() {
        let mut app = test_app().await;
        app.agent.pending_permission_ctx = Some(crate::app::PendingPermissionCtx::new(
            "shell_exec".into(),
            serde_json::json!({}),
            "需要确认".into(),
            wem_protocol::permission::DecisionReason::Default,
            vec![],
        ));
        app.handle_approval_key(key(KeyCode::Enter));
        assert!(
            app.drain_backend_commands().is_empty(),
            "防误触窗口内的回车不判为「允许」"
        );
    }

    /// ⌃O 展开完整参数（安全审查看全待批原文的入口；窗口过后按键正常生效）
    #[tokio::test]
    async fn approval_ctrl_o_toggles_full_params() {
        let mut app = test_app().await;
        let mut ctx = crate::app::PendingPermissionCtx::new(
            "shell_exec".into(),
            serde_json::json!({"command": "rm -rf /tmp/x"}),
            "需要确认".into(),
            wem_protocol::permission::DecisionReason::Default,
            vec![],
        );
        ctx.shown_at = Instant::now() - std::time::Duration::from_secs(1);
        app.agent.pending_permission_ctx = Some(ctx);
        app.handle_approval_key(ctrl('o'));
        assert!(
            app.agent.pending_permission_ctx.as_ref().unwrap().expanded,
            "⌃O 应展开完整参数"
        );
        app.handle_approval_key(ctrl('o'));
        assert!(
            !app.agent.pending_permission_ctx.as_ref().unwrap().expanded,
            "再按收起"
        );
    }

    // ─── 会话删除两段确认 + 浮层修饰键守卫 ───────────────────

    fn session_picker_with_one_item(app: &mut App) {
        app.landing = true;
        app.landing_state
            .sessions
            .push(wem_protocol::session::SessionSummary {
                id: "s1".into(),
                title: "会话一".into(),
                updated_at: "2026-10-03".into(),
                message_count: 2,
                workspace: None,
            });
    }

    /// 删除两段确认：第一击只进确认态（不删），第二击才真删
    #[tokio::test]
    async fn session_delete_requires_confirmation() {
        let mut app = test_app().await;
        session_picker_with_one_item(&mut app);
        app.handle_key(key(KeyCode::Char('d')));
        assert!(app.landing_state.confirm_delete, "第一击进确认态");
        assert!(
            app.drain_backend_commands().is_empty(),
            "确认前不删（不可恢复）"
        );
        app.handle_key(key(KeyCode::Char('d')));
        assert!(
            matches!(
                app.drain_backend_commands().pop().map(|command| command.command),
                Some(BackendCommand::DestroySession { session_id }) if session_id == "s1"
            ),
            "第二击才提交删除"
        );
    }

    /// 确认态下按其它键＝取消，不会「下一个键就把会话删了」
    #[tokio::test]
    async fn session_delete_confirm_cancelled_by_other_keys() {
        let mut app = test_app().await;
        session_picker_with_one_item(&mut app);
        app.handle_key(key(KeyCode::Char('d')));
        app.handle_key(key(KeyCode::Down)); // 其它键：取消确认
        assert!(!app.landing_state.confirm_delete);
        assert!(app.drain_backend_commands().is_empty(), "取消后不删");
    }

    /// ⌃D 不删会话也不进过滤词（终端 EOF 习惯键；此前命中的正是裸 d 的删除分支）
    #[tokio::test]
    async fn ctrl_d_does_not_delete_session() {
        let mut app = test_app().await;
        session_picker_with_one_item(&mut app);
        app.handle_key(ctrl('d'));
        assert!(!app.landing_state.confirm_delete, "不进确认态");
        assert!(app.drain_backend_commands().is_empty(), "不删");
        assert!(app.landing_state.filter.is_empty(), "也不进过滤词");
    }

    // ─── 粘贴跟随输入位（与按键共用 modal 判据）──────────────

    /// 提问自由文本输入态：粘贴进当前编辑位，不掉进（此刻不可见的）主输入框
    #[tokio::test]
    async fn paste_routes_into_question_freetext() {
        let mut app = test_app().await;
        let mut c = qctx();
        c.typing = true;
        c.cursor = c.other_index();
        c.custom[0] = Some(FreeText::new());
        app.agent.pending_question = Some(c);
        app.handle_paste("贴进来的答案");
        let q = app.agent.pending_question.as_ref().unwrap();
        assert_eq!(
            q.custom[0].as_ref().map(|f| f.text.as_str()),
            Some("贴进来的答案"),
            "粘贴应进「其它」编辑位"
        );
        assert!(app.input.text.is_empty(), "不该掉进隐藏的主输入框");
    }

    /// 浮层过滤词收粘贴（历史浮层的过滤输入位）
    #[tokio::test]
    async fn paste_routes_into_overlay_filter() {
        let mut app = test_app().await;
        app.picker.open(OverlayKind::History);
        app.handle_paste("过滤词");
        assert_eq!(app.picker.history_filter, "过滤词");
        assert!(app.input.text.is_empty());
    }

    /// 审批卡没有输入位：粘贴被拒并轻提示，不静默落进隐藏缓冲
    #[tokio::test]
    async fn paste_during_approval_is_refused_with_toast() {
        let mut app = test_app().await;
        app.agent.pending_permission_ctx = Some(crate::app::PendingPermissionCtx::new(
            "shell_exec".into(),
            serde_json::json!({}),
            "需要确认".into(),
            wem_protocol::permission::DecisionReason::Default,
            vec![],
        ));
        app.handle_paste("x");
        assert!(app.input.text.is_empty(), "不掉进隐藏缓冲");
        assert!(app.toast.is_some(), "应给一行轻提示");
    }

    /// 已作答待发：面板不接受编辑（发送失败会退回作答态，用户可再提交）
    #[tokio::test]
    async fn submitted_question_ignores_keys() {
        let mut app = test_app().await;
        let mut c = qctx();
        c.submitted = Some(QuestionAnswer::Dismissed);
        app.agent.pending_question = Some(c);
        app.handle_question_key(key(KeyCode::Down));
        app.handle_question_key(key(KeyCode::Enter));
        let q = app.agent.pending_question.as_ref().unwrap();
        assert_eq!(q.cursor, 0, "提交后光标不动");
        assert!(
            matches!(q.submitted, Some(QuestionAnswer::Dismissed)),
            "答案不被改写"
        );
    }

    /// 聚焦（编辑态）下：运行中与空闲空草稿的 ↑（终端把滚轮转成的方向键）
    /// 都滚对话流；空闲有草稿才回 shell 习惯翻历史
    #[tokio::test]
    async fn busy_and_empty_draft_arrows_scroll_chat() {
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
        // 空闲空草稿：↑ 仍滚对话流
        app.phase = AppPhase::Idle;
        app.main.scroll.auto_follow = true;
        app.handle_key(key(KeyCode::Up));
        assert!(app.input.text.is_empty(), "空闲空草稿 ↑ 不该翻历史");
        assert!(
            app.active_scroll().is_some_and(|s| !s.auto_follow),
            "空闲空草稿 ↑ 应滚对话流"
        );
        // 空闲有草稿：↑ 仍滚对话流（一键一义，不随草稿状态分叉）
        app.main.scroll.auto_follow = true;
        app.input.text = "草稿".into();
        app.handle_key(key(KeyCode::Up));
        assert_eq!(app.input.text, "草稿", "空闲有草稿 ↑ 也不动草稿");
        assert!(
            app.active_scroll().is_some_and(|s| !s.auto_follow),
            "空闲有草稿 ↑ 仍应滚对话流"
        );
    }

    /// 历史导航（Ctrl+P/N）离开草稿再翻回「现在」：草稿原样恢复
    /// （此前直接清空，Esc/Ctrl+C 都有 stash，唯独这条路没有）
    #[tokio::test]
    async fn history_navigation_restores_draft() {
        let mut app = test_app().await;
        app.input_focused = true;
        app.input.push_history("旧消息");
        app.input.text = "写到一半".into();
        app.input.cursor = app.input.text.len();
        app.handle_key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL));
        assert_eq!(app.input.text, "旧消息", "Ctrl+P 翻出历史");
        app.handle_key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::CONTROL));
        assert_eq!(app.input.text, "写到一半", "翻回现在应恢复草稿");
    }

    /// 任务视图里 Esc 是出口：退回主对话。回归：只读闸曾把 Esc 一并吞掉，
    /// 观察键又改成了 Alt——用户在任务页里按什么都没反应，卡死
    #[tokio::test]
    async fn esc_exits_task_view_back_to_main() {
        let mut app = test_app().await;
        app.units.set_observe(ObserveTarget::Task("t1".into()));
        app.handle_key(key(KeyCode::Esc));
        assert!(
            matches!(app.units.observe, ObserveTarget::Main),
            "任务视图按 Esc 应退回主对话"
        );
    }

    /// Esc 语义栈最浅层是清选区：流式中拖选后按 Esc 不该中断整轮
    #[tokio::test]
    async fn esc_clears_selection_before_abort() {
        let mut app = test_app().await;
        app.phase = AppPhase::Streaming;
        app.main.scroll.selection.anchor = Some((0, 0));
        app.main.scroll.selection.focus = Some((1, 3));
        app.handle_key(key(KeyCode::Esc));
        assert!(
            !app.main.scroll.selection.has_selection(),
            "Esc 应先清选区"
        );
        assert!(
            app.phase != AppPhase::Cancelling,
            "清选区那一下不该触发中断"
        );
        // 再按一次才中断
        app.handle_key(key(KeyCode::Esc));
        assert!(app.phase == AppPhase::Cancelling, "选区清了之后 Esc 才中断");
    }

    /// 编辑中的 Ctrl+←/→ 是词间跳转，不再被观察环劫持
    #[tokio::test]
    async fn ctrl_arrows_move_words_while_editing() {
        let mut app = test_app().await;
        app.input_focused = true;
        app.input.text = "abc def".into();
        app.input.cursor = app.input.text.len();
        app.handle_key(KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL));
        assert_eq!(app.input.cursor, 4, "Ctrl+← 应跳到上一个词首");
        assert!(
            matches!(app.units.observe, ObserveTarget::Main),
            "编辑中 Ctrl+← 不该切观察视图"
        );
    }
}
