//! 中断与退出语义：Esc 语义栈（选区 → 观察视图 → 中断 → 取回排队 → 草稿 → 启动页）、
//! Ctrl+C 的复制 / 关浮层 / 停单元 / 两段式退出，以及草稿暂存。

use std::time::Instant;

use crate::app::{App, AppPhase, Modal};

/// 退出武装窗口：空闲时第一次 Ctrl+C 只进入武装态（提示再按一次），窗口内第二击
/// 才真退出。与 Claude Code 的 800ms 双击、Codex/CodeWhale 的武装窗口同量级
const QUIT_ARM_WINDOW: std::time::Duration = std::time::Duration::from_secs(1);

impl App {
    pub(super) fn handle_ctrl_c(&mut self) {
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
    /// interrupt_turn）——此前 Esc 无绑定，想中断只能按空闲会退出的 Ctrl+C
    pub(super) fn handle_esc(&mut self) {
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

    /// 退出守卫（空闲态 Ctrl+C）：草稿非空先把草稿收进历史、不退出；草稿空则进入
    /// 武装态，窗口内第二击才真退出。参考产品都做两段式——退出是终端里最高频
    /// 的肌肉记忆键，而草稿与文档编辑丢了没有恢复途径
    fn request_quit(&mut self) {
        if !self.input.text.is_empty() {
            self.stash_draft("草稿已存入历史（再按 Ctrl+C 退出）");
            return;
        }
        let armed = self
            .quit_armed_at
            .is_some_and(|at| at.elapsed() < QUIT_ARM_WINDOW);
        if armed {
            self.running = false;
        } else {
            self.quit_armed_at = Some(Instant::now());
            self.toast = Some(("再按一次 Ctrl+C 退出".into(), Instant::now()));
            self.needs_redraw = true;
        }
    }

    /// 把输入框草稿收进历史并清空（↑/Ctrl+R 可找回），输入框标题给一行回执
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
}

#[cfg(test)]
mod tests {
    use crossterm::event::KeyCode;

    use crate::app::async_ops::BackendCommand;
    use crate::app::{AppPhase, ObserveTarget};
    use crate::test_support::{ctrl, key, test_app};

    // ─── Esc 链 / Ctrl+C 退出守卫 ───

    /// Esc 运行中＝中断本轮（此前 Esc 无绑定，想中断只能按空闲会退出的 Ctrl+C）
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
            .push(crate::app::root::agent_comm::QueuedInput {
                id: "q1".into(),
                text: "排队消息".into(),
                source: wem_protocol::wire::agent::run::InboundSource::User,
                delivery: wem_protocol::wire::agent::run::DeliveryMode::Steer,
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

    /// 空闲 Ctrl+C 两段式：第一击只武装（提示再按一次），窗口内第二击才退出
    #[tokio::test]
    async fn ctrl_c_requires_two_presses() {
        let mut app = test_app().await;
        app.phase = AppPhase::Idle;
        app.handle_key(ctrl('c'));
        assert!(app.running, "第一次 Ctrl+C 不退出");
        assert!(app.quit_armed_at.is_some(), "进入退出武装态");
        assert!(app.toast.is_some(), "应提示再按一次");
        app.handle_key(ctrl('c'));
        assert!(!app.running, "窗口内第二击退出");
    }

    /// 运行中按 Ctrl+C 必须是中断，不能退出。退出只在空闲才有（那里还是两段式），
    /// 而「忙/闲」靠 phase 判断——phase 一旦落后于真实状态，用户想中断就会
    /// 把整个界面关掉，这是最难回收的一类误操作
    #[tokio::test]
    async fn ctrl_c_while_busy_aborts_not_quits() {
        for phase in [
            AppPhase::Thinking,
            AppPhase::Streaming,
            AppPhase::ExecutingTools,
            AppPhase::WaitingPermission,
        ] {
            let mut app = test_app().await;
            app.phase = phase;
            app.handle_key(ctrl('c'));
            assert!(app.running, "{phase:?} 下 Ctrl+C 不该退出");
            assert_eq!(app.phase, AppPhase::Cancelling, "{phase:?} 下应进入取消态");
            assert!(
                app.drain_backend_commands()
                    .iter()
                    .any(|c| matches!(c.command, BackendCommand::Abort { .. })),
                "{phase:?} 下应真的把中断命令发出去（只改本地状态等于没中断）"
            );
        }
    }

    /// 空闲 Ctrl+C 有草稿：先存草稿不退出（丢草稿是参考产品都专门防住的一类）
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
        assert!(!app.main.scroll.selection.has_selection(), "Esc 应先清选区");
        assert!(
            app.phase != AppPhase::Cancelling,
            "清选区那一下不该触发中断"
        );
        // 再按一次才中断
        app.handle_key(key(KeyCode::Esc));
        assert!(app.phase == AppPhase::Cancelling, "选区清了之后 Esc 才中断");
    }
}
