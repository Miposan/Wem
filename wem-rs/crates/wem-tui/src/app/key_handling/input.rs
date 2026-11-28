//! 主输入框的按键：行编辑快捷键、字符插入、回车提交、粘贴路由、↑/↓ 语义。

use std::time::Instant;

use crate::app::overlay::config_form::ConfigStage;
use crate::app::root::agent_comm::{FreeText, Outgoing};
use crate::app::{App, AppPhase, Modal, ObserveTarget, OverlayKind};

/// 单行语义的文本归一：换行与回车压成空格（过滤词 / 字段值 / 单行答案共用）
fn flatten_lines(text: &str) -> String {
    text.replace("\r\n", " ").replace(['\n', '\r'], " ")
}

impl App {
    /// ↑/↓ 的语义由输入状态决定，一处集中：命令补全菜单 → 多行光标 → 历史。
    ///
    /// 箭头是箭头、滚动是滚动：↑/↓ 只管输入——多行草稿先跨行移动光标，到
    /// 首/末行即翻历史（离开草稿时暂存、翻回「现在」原样恢复）；视图滚动
    /// 归滚轮、PgUp/PgDn、Shift+↑/↓ 与 Ctrl+Home/End。两套语义不互相借用
    /// （此前把 ↑/↓ 借给滚动，输入框里想翻历史却滚了对话）。Ctrl+P/N 仍是
    /// 历史快捷键，Ctrl+R 是历史搜索
    pub(super) fn arrow_key(&mut self, up: bool) {
        if !self.input_editable() {
            return;
        }
        // 命令补全有候选才归菜单（运行中也一样）：没有候选时 '/' 草稿的 ↑/↓
        // 照常翻历史——此前无条件走近路，运行中打命令后 ↑/↓ 完全失效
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
                self.input.history_prev();
            } else {
                self.input.history_next();
            }
            self.needs_redraw = true;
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
                    ConfigStage::PickModel | ConfigStage::PickMcpShape | ConfigStage::PickDefault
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

    /// 提问面板内粘贴：写进「其它…」自由文本（答案单行语义，换行压平）。
    /// 选项态粘贴自动进入自由文本——与「在选项上直接打字就跳进其它」
    /// 是同一条规则：想写备注时不必先把光标挪进「其它」再粘
    fn paste_into_question(&mut self, text: &str) {
        let flat = flatten_lines(text);
        if let Some(q) = self.agent.pending_question.as_mut()
            && q.submitted.is_none()
        {
            // 粘贴也是交互：自动解决倒计时据此暂停（键盘路径已置位，
            // 唯独粘贴不置——长答案粘到一半被倒计时截断）
            q.interacted = true;
            let cur = q.current;
            // 还在选项态：先落到「其它」项并进输入态，再写入（粘贴即回答）
            if !q.typing {
                q.typing = true;
                q.cursor = q.other_index();
            }
            let ft = q.custom[cur].get_or_insert_with(FreeText::new);
            ft.move_to_end();
            for c in flat.chars() {
                ft.insert_char(c);
            }
            self.needs_redraw = true;
            return;
        }
        self.note_paste_ignored();
    }

    /// 粘贴落到没有输入位的地方：轻提示（输入框标题），不静默吞掉
    fn note_paste_ignored(&mut self) {
        self.toast = Some(("此处不接受粘贴".into(), Instant::now()));
        self.needs_redraw = true;
    }

    pub(super) fn submit_input(&mut self) {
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
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    use crate::app::async_ops::BackendCommand;
    use crate::app::root::agent_comm::FreeText;
    use crate::app::{AppPhase, ChatEntry, ObserveTarget, OverlayKind};
    use crate::test_support::{ctrl, key, question_ctx, test_app};

    // ─── ↑/↓ 一键一义、翻页按视口、失焦滚对话流 ───

    /// 忙时提交的消息不进对话流（只排队，由排队区显示）——回归：此前提交即推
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
    /// 不进主对话流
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

    /// 箭头是箭头：聚焦输入框时 ↑/↓ 翻历史（离开草稿暂存、翻回恢复），
    /// 不滚对话流；滚动归滚轮/PgUp/PgDn/Shift+↑↓。Ctrl+P/N 仍是历史快捷键
    #[tokio::test]
    async fn focused_arrows_recall_history_not_scroll() {
        let mut app = test_app().await;
        app.input_focused = true;
        app.input.push_history("旧消息");
        // 空草稿：↑ 直接翻出上一条
        app.handle_key(key(KeyCode::Up));
        assert_eq!(app.input.text, "旧消息", "空草稿 ↑ 应翻历史");
        assert!(
            app.active_scroll().is_some_and(|s| s.auto_follow),
            "↑ 不该滚对话流"
        );
        // ↓ 翻回「现在」：草稿（此处为空）恢复
        app.handle_key(key(KeyCode::Down));
        assert!(app.input.text.is_empty(), "↓ 翻回现在");
        // 有草稿：↑ 先暂存草稿再翻历史；↓ 恢复草稿
        app.input.text = "草稿".into();
        app.input.cursor = app.input.text.len();
        app.handle_key(key(KeyCode::Up));
        assert_eq!(app.input.text, "旧消息", "有草稿 ↑ 应翻历史");
        app.handle_key(key(KeyCode::Down));
        assert_eq!(app.input.text, "草稿", "↓ 应恢复离开时的草稿");
        // 没在翻历史时 ↓ 不动草稿（不能把正在打的字清掉）
        app.input.history_index = 0;
        app.input.text = "继续打".into();
        app.handle_key(key(KeyCode::Down));
        assert_eq!(app.input.text, "继续打", "↓ 在非历史浏览态不动草稿");
        // Ctrl+P / Ctrl+N 仍可用
        app.handle_key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL));
        assert_eq!(app.input.text, "旧消息", "Ctrl+P 应翻出历史");
        app.handle_key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::CONTROL));
        assert_eq!(app.input.text, "继续打", "Ctrl+N 应恢复草稿");
    }

    /// 多行草稿 ↑/↓ 先跨行移动光标；到首 / 末行后翻历史（不再滚视图）
    #[tokio::test]
    async fn multi_line_draft_arrows_move_cursor_then_history() {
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
        // 已在首行，再 ↑ 翻历史
        app.handle_key(key(KeyCode::Up));
        assert_eq!(app.input.text, "旧消息", "到首行后 ↑ 翻历史");
        assert!(
            app.active_scroll().is_some_and(|s| s.auto_follow),
            "到首行后 ↑ 不滚对话流"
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

    /// 换行：Shift+Enter 是主入口；Ctrl+J / Alt+Enter 兜底（终端忽略键盘增强协议时）；裸 Enter 仍是提交
    #[tokio::test]
    async fn shift_enter_inserts_newline_with_fallbacks() {
        let mut app = test_app().await;
        app.input_focused = true;
        app.input.text = "第一行".into();
        app.input.cursor = app.input.text.len();
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT));
        assert_eq!(app.input.text, "第一行\n", "Shift+Enter 插行（主入口）");
        app.handle_key(ctrl('j'));
        assert_eq!(
            app.input.text, "第一行\n\n",
            "Ctrl+J 插行（终端无关的兜底）"
        );
        app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT));
        assert_eq!(app.input.text, "第一行\n\n\n", "Alt+Enter 插行");
        app.handle_key(key(KeyCode::Enter)); // 裸 Enter：提交
        assert!(app.input.text.is_empty(), "裸 Enter 提交并清空输入框");
    }

    /// 翻历史不随阶段分叉：运行中、空闲都翻历史（草稿暂存语义一致）
    #[tokio::test]
    async fn arrows_recall_history_in_any_phase() {
        let mut app = test_app().await;
        app.input_focused = true;
        app.input.push_history("旧消息");
        app.phase = AppPhase::Streaming;
        app.handle_key(key(KeyCode::Up));
        assert_eq!(app.input.text, "旧消息", "运行中 ↑ 同样翻历史");
        app.handle_key(key(KeyCode::Down));
        app.phase = AppPhase::Idle;
        app.handle_key(key(KeyCode::Up));
        assert_eq!(app.input.text, "旧消息", "空闲 ↑ 翻历史");
        assert!(
            app.active_scroll().is_some_and(|s| s.auto_follow),
            "两态都不滚对话流"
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

    /// 提问自由文本输入态：粘贴进当前编辑位，不掉进（此刻不可见的）主输入框
    #[tokio::test]
    async fn paste_routes_into_question_freetext() {
        let mut app = test_app().await;
        let mut c = question_ctx();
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

    /// 选项态粘贴：自动进入「其它」自由文本并写入——与「在选项上直接打字
    /// 就跳进其它」是同一条规则，不再提示「此处不接受粘贴」
    #[tokio::test]
    async fn paste_in_option_mode_jumps_into_freetext() {
        let mut app = test_app().await;
        app.agent.pending_question = Some(question_ctx());
        app.handle_paste("备注内容");
        let q = app.agent.pending_question.as_ref().unwrap();
        assert!(q.typing, "粘贴应把面板带进输入态");
        assert_eq!(q.cursor, q.other_index(), "光标落到「其它」项");
        assert_eq!(
            q.custom[0].as_ref().map(|f| f.text.as_str()),
            Some("备注内容"),
            "文本写进当前题的「其它」编辑位"
        );
        assert!(app.toast.is_none(), "不该再提示「此处不接受粘贴」");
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
            wem_protocol::wire::agent::permission::DecisionReason::Default,
            vec![],
        ));
        app.handle_paste("x");
        assert!(app.input.text.is_empty(), "不掉进隐藏缓冲");
        assert!(app.toast.is_some(), "应给一行轻提示");
    }
}
