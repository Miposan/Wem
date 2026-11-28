//! 提问面板的键处理：单选 / 多选 / 「其它」自由文本 / 题间切换。
//! 光标 0..=options.len()（== options.len() 是「其它…」项）。

use crossterm::event::{KeyCode, KeyEvent};

use crate::app::App;
use crate::app::root::agent_comm::{FreeText, PendingQuestionCtx, QuestionAnswer};

/// 切换某题的选中项（多选勾选/取消）
fn toggle_selected(sel: &mut Vec<usize>, idx: usize) {
    if let Some(pos) = sel.iter().position(|&x| x == idx) {
        sel.remove(pos);
    } else {
        sel.push(idx);
    }
}

/// 前进到下一题；已是最后一题则整批提交（None = 继续留浮层）
fn advance(q: &mut PendingQuestionCtx) -> Option<QuestionAnswer> {
    if q.current + 1 < q.questions.len() {
        q.current += 1;
        q.cursor = 0;
        q.typing = false;
        None
    } else {
        Some(QuestionAnswer::Picked(q.build_answers()))
    }
}

/// Enter 的提交语义：前面还有题就前进；最后一题要按第二次才真的发出去——
/// 第一次只锁定答案（面板提示「再按 Enter 提交」）。误发一次整个提问就没了，
/// 多按一键是便宜的保险
fn commit_or_arm(q: &mut PendingQuestionCtx, submit: &mut Option<QuestionAnswer>) {
    let last = q.current + 1 >= q.questions.len();
    if last && !q.confirm_armed {
        q.confirm_armed = true;
        return;
    }
    *submit = advance(q);
}

/// 切到相邻题：只动游标（答案本来就按题存在数组里，回看不丢任何一题）。
/// 到边界无操作——不回绕，避免「一路回车到底再回车又回第一题」的意外
fn switch_question(q: &mut crate::app::root::agent_comm::PendingQuestionCtx, next: bool) {
    let target = if next {
        q.current + 1
    } else {
        q.current.saturating_sub(1)
    };
    if target < q.questions.len() {
        q.current = target;
        q.cursor = 0;
        q.typing = false;
        q.confirm_armed = false;
    }
}

/// 进入「其它」自由文本输入态：建编辑位（没有则新建）、光标置尾（接着打字即
/// 追加），并置 typing。空格 / Enter 落在「其它…」项时调用
fn enter_free_text(q: &mut crate::app::root::agent_comm::PendingQuestionCtx, cur: usize) {
    let ft = q.custom[cur].get_or_insert_with(FreeText::new);
    ft.move_to_end();
    q.typing = true;
}

impl App {
    /// 提问浮层的键处理。光标 0..=options.len()（== options.len() 是「其它…」项）。
    /// 单选：↑↓/jk 移动、数字直选、Enter 选中并进下一题；多选：空格/数字切换勾选、
    /// Enter 确认本题进下一题；光标落在「其它…」时 Enter 进入自由文本输入（Enter
    /// 确认文本、Esc 取消）。整批最后一题提交即回执；Esc 在选项态放弃整批。
    pub(super) fn handle_question_key(&mut self, key: KeyEvent) {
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
        let mut submit: Option<QuestionAnswer> = None;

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
                // 任何移动/勾选都撤销上一题的「锁定」：改主意了就不该再被
                // 一次 Enter 直接发出去
                KeyCode::Up | KeyCode::Char('k') => {
                    q.cursor = q.cursor.saturating_sub(1);
                    q.confirm_armed = false;
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    q.cursor = (q.cursor + 1).min(other);
                    q.confirm_armed = false;
                }
                // 题间切换：←/Shift+Tab 回上一题、→/Tab 去下一题（多题提问能回头改答案）
                KeyCode::Left | KeyCode::BackTab => switch_question(&mut q, false),
                KeyCode::Right | KeyCode::Tab => switch_question(&mut q, true),
                // 空格：多选切换勾选；落在「其它…」进自由文本
                KeyCode::Char(' ') => {
                    if q.cursor == other {
                        enter_free_text(&mut q, cur);
                    } else if multi {
                        toggle_selected(&mut q.selected[cur], q.cursor);
                        q.confirm_armed = false;
                    }
                }
                // 数字键直选：单选选中并前进；多选切换勾选
                KeyCode::Char(c @ '1'..='9') => {
                    let idx = c as usize - '1' as usize;
                    let n_opts = q.questions.get(cur).map(|x| x.options.len()).unwrap_or(0);
                    if idx < n_opts {
                        if multi {
                            toggle_selected(&mut q.selected[cur], idx);
                            q.confirm_armed = false;
                        } else {
                            q.selected[cur] = vec![idx];
                            q.confirm_armed = false;
                            commit_or_arm(&mut q, &mut submit);
                        }
                    }
                }
                KeyCode::Enter => {
                    if q.cursor == other {
                        // 「其它…」：进自由文本输入
                        enter_free_text(&mut q, cur);
                    } else if multi {
                        // 多选已用空格/数字勾选；Enter 确认本题（最后一题按两次）
                        commit_or_arm(&mut q, &mut submit);
                    } else {
                        q.selected[cur] = vec![q.cursor];
                        commit_or_arm(&mut q, &mut submit);
                    }
                }
                KeyCode::Esc => submit = Some(QuestionAnswer::Dismissed),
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
}

#[cfg(test)]
mod tests {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    use crate::app::AppPhase;
    use crate::app::root::agent_comm::QuestionAnswer;
    use crate::test_support::{key, question_ctx, test_app};

    // ─── ask_user 升级：单选 / 多选 / 「其它」自由文本 / id 映射 ───

    /// 单选：Enter 选当前项并进下一题；数字键直选；最后一题提交（按 id 映射）
    #[tokio::test]
    async fn question_single_select_advances() {
        let mut app = test_app().await;
        app.phase = AppPhase::WaitingQuestion;
        app.agent.pending_question = Some(question_ctx());
        app.handle_question_key(key(KeyCode::Enter)); // 题 1 选 o0 → 题 2
        assert_eq!(app.agent.pending_question.as_ref().unwrap().current, 1);
        app.handle_question_key(key(KeyCode::Char('2'))); // 题 2（多选）数字 2 → 勾 o1
        app.handle_question_key(key(KeyCode::Enter)); // 最后一题：先锁定答案
        assert!(
            app.agent
                .pending_question
                .as_ref()
                .unwrap()
                .submitted
                .is_none(),
            "第一次 Enter 只锁定，不发"
        );
        app.handle_question_key(key(KeyCode::Enter)); // 再按一次 → 提交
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
        let mut c = question_ctx();
        c.current = 1; // 直接到多选的题 2
        app.agent.pending_question = Some(c);
        app.handle_question_key(key(KeyCode::Char(' '))); // 勾 o0
        app.handle_question_key(key(KeyCode::Down)); // 移到 o1
        app.handle_question_key(key(KeyCode::Char(' '))); // 勾 o1
        app.handle_question_key(key(KeyCode::Enter)); // 最后一题：先锁定答案
        app.handle_question_key(key(KeyCode::Enter)); // 再按一次 → 提交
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

    /// 最后一题：第一次 Enter 只锁定答案、第二次才发出去——误发一次就丢掉整批
    /// 提问（实拍过），多按一键是便宜的保险
    #[tokio::test]
    async fn last_question_arms_then_submits() {
        let mut app = test_app().await;
        app.phase = AppPhase::WaitingQuestion;
        let mut c = question_ctx();
        c.questions.truncate(1);
        c.selected.truncate(1);
        c.custom.truncate(1);
        app.agent.pending_question = Some(c);

        app.handle_question_key(key(KeyCode::Enter));
        let q = app.agent.pending_question.as_ref().unwrap();
        assert!(q.submitted.is_none(), "第一次 Enter 不发出去");
        assert!(q.confirm_armed, "答案已锁定，等第二次 Enter");

        app.handle_question_key(key(KeyCode::Enter));
        assert!(
            matches!(
                app.agent.pending_question.as_ref().unwrap().submitted,
                Some(QuestionAnswer::Picked(_))
            ),
            "第二次 Enter 才提交"
        );
    }

    /// 锁定之后又改主意（移动光标）：撤销锁定，不能被下一下 Enter 直接发出去
    #[tokio::test]
    async fn moving_after_arming_cancels_the_pending_submit() {
        let mut app = test_app().await;
        app.phase = AppPhase::WaitingQuestion;
        let mut c = question_ctx();
        c.questions.truncate(1);
        c.selected.truncate(1);
        c.custom.truncate(1);
        app.agent.pending_question = Some(c);

        app.handle_question_key(key(KeyCode::Enter)); // 锁定
        app.handle_question_key(key(KeyCode::Down)); // 改主意
        app.handle_question_key(key(KeyCode::Enter)); // 只再锁定一次
        let q = app.agent.pending_question.as_ref().unwrap();
        assert!(q.submitted.is_none(), "移动之后不发");
        assert!(q.confirm_armed, "重新锁定");
    }

    /// 「其它」：光标移到「其它」项，Enter 进文本输入，打字后 Enter 确认
    #[tokio::test]
    async fn question_other_free_text() {
        let mut app = test_app().await;
        app.phase = AppPhase::WaitingQuestion;
        let mut c = question_ctx();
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
        app.agent.pending_question = Some(question_ctx()); // 题 0 单选，2 选项 → 「其它」下标 2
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
        app.agent.pending_question = Some(question_ctx()); // 两题，当前题 0（单选）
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
        let mut c = question_ctx();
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
        app.agent.pending_question = Some(question_ctx());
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
        app.agent.pending_question = Some(question_ctx()); // 题 0 单选，2 选项 → 「其它」下标 2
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

    /// 多题提问可回退：Tab/Shift+Tab 切题不丢已答（答案按题存），到边界不越界
    #[tokio::test]
    async fn question_navigates_between_questions() {
        let mut app = test_app().await;
        app.phase = AppPhase::WaitingQuestion;
        let mut c = question_ctx();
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

    /// 已作答待发：面板不接受编辑（发送失败会退回作答态，用户可再提交）
    #[tokio::test]
    async fn submitted_question_ignores_keys() {
        let mut app = test_app().await;
        let mut c = question_ctx();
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

    /// Esc 放弃：回执标 Dismissed 且不带任何答案——模型据此知道是用户主动放弃，
    /// 而不是「用户一题都没选」
    #[tokio::test]
    async fn dismiss_marks_reply_as_dismissed_without_answers() {
        use crate::app::async_ops::BackendCommand;
        use wem_protocol::wire::agent::event::QuestionResolution;

        let mut app = test_app().await;
        app.phase = AppPhase::WaitingQuestion;
        app.agent.pending_question = Some(question_ctx());
        app.handle_question_key(key(KeyCode::Esc));
        assert!(
            matches!(
                app.agent.pending_question.as_ref().unwrap().submitted,
                Some(QuestionAnswer::Dismissed)
            ),
            "Esc 是放弃"
        );
        let reply = app
            .drain_backend_commands()
            .into_iter()
            .find_map(|c| match c.command {
                BackendCommand::Question { reply, .. } => Some(reply),
                _ => None,
            })
            .expect("应发出提问回执");
        assert_eq!(reply.resolution, QuestionResolution::Dismissed);
        assert!(reply.answers.is_empty(), "放弃不带答案");
    }
}
