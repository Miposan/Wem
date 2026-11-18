//! 键盘事件处理（impl App 扩展，子模块入口）
//!
//! 本文件只有顶层的按键路由和它专用的视图滚动判定——收到一个按键先判「归谁」，
//! 具体语义住在各兄弟文件里，一个文件一个变化理由：
//! - input：主输入框的编辑键、粘贴路由、回车提交、↑/↓ 语义
//! - esc：Esc 语义栈、Ctrl+C 退出守卫、草稿暂存
//! - observe：执行单元环（Alt+←/→ 循环观察视图、Ctrl+X 终止单元）
//! - question：提问面板（单选 / 多选 / 「其它」自由文本）
//! - landing：启动页（过滤、进入、新建、删除两段确认）
//! - overlay：浮层分发（picker / context / rewind / history / model / approval）
//!
//! 所有文件都是同一个模块里的 impl App 块，私有方法互通。

mod esc;
mod input;
mod landing;
mod observe;
mod overlay;
mod question;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::app::{App, Modal};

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
                // 换行兜底键：Windows Terminal 在 VT 输入模式下只发 \r，Shift+ 修饰位
                // 送不出来（Shift+Enter 会直接提交）。通用入口是 Alt+Enter（ESC+CR）；Shift+Enter 只在
                // 支持键盘增强协议的终端（Kitty / WezTerm / Ghostty）可用。
                // crossterm 把 Ctrl+J 送成 Char('j')+CONTROL、Ctrl+M 是 Char('m')+CONTROL
                KeyCode::Char('j') | KeyCode::Char('m') => {
                    self.input.insert_newline();
                    return;
                }
                KeyCode::Char('r') => {
                    self.open_history_search();
                    return;
                }
                KeyCode::Char('o') => {
                    // 展开 / 收起最新一批工具卡（键盘用户看最新结果的通路）
                    if let Some(chat) = self.active_chat_mut() {
                        chat.toggle_latest_group();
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

        // 视图滚动键（Shift+↑/↓ / PgUp·PgDn / Ctrl+Home·End）：与提问面板放行
        // 那一路共用同一份实现；聚焦输入框时裸 ↑/↓ 归历史与光标，不算滚动
        if self.view_scroll_key(key, false) {
            return;
        }

        match key.code {
            // 回车带任意修饰都当换行（Shift+Enter + Ctrl+Enter/Alt+Enter 兜底）：只有裸 Enter 才是提交。
            // 终端能区分 Shift+Enter 时它就是最顺手的换行键，区分不了时 Ctrl+J 恒可用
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
    /// Ctrl+Home/End 跳首尾。返回是否已当作滚动处理。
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
            // Ctrl+Home/End 归滚动，但 Ctrl+Alt+ 组合仍留给输入框的行首尾（AltGr 报 Ctrl+Alt）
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
}
