//! 启动页的键：过滤输入、导航、进入 / 新建 / 删除（删除两段确认）、切换范围。

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::app::App;

impl App {
    /// 独立启动页：过滤输入 + 导航 + 进入/新建/删除（删除两段确认）。
    /// vim 键 j/k/d 只在未输入过滤、且不带修饰键时生效——过滤中它们是普通
    /// 字符（否则含这三个字母的标题永远无法输入）；带 Ctrl+/Alt+ 的组合一律不进
    /// 动作也不进过滤词（对齐主输入框的既有守卫，此前 Ctrl+D 会直接删会话）
    pub(super) fn handle_landing_key(&mut self, key: KeyEvent) {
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
            if crate::app::overlay::list_nav_key(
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
                        crate::app::LandingScope::Folder => crate::app::LandingScope::All,
                        crate::app::LandingScope::All => crate::app::LandingScope::Folder,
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
}

#[cfg(test)]
mod tests {
    use crossterm::event::KeyCode;

    use crate::app::App;
    use crate::app::async_ops::BackendCommand;
    use crate::test_support::{ctrl, key, test_app};

    // ─── 会话删除两段确认 + 浮层修饰键守卫 ───

    fn session_picker_with_one_item(app: &mut App) {
        app.landing = true;
        app.landing_state
            .sessions
            .push(wem_protocol::wire::agent::session::SessionSummary {
                id: "s1".into(),
                title: "会话一".into(),
                updated_at: "2026-10-03".into(),
                message_count: 2,
                folder: None,
            });
    }

    #[tokio::test]
    async fn enter_loads_the_selected_session() {
        let mut app = test_app().await;
        session_picker_with_one_item(&mut app);

        app.handle_key(key(KeyCode::Enter));

        assert!(
            matches!(
                app.drain_backend_commands()
                    .pop()
                    .map(|command| command.command),
                Some(BackendCommand::LoadSession { session_id }) if session_id == "s1"
            ),
            "Enter 应加载启动页当前选中的会话"
        );
    }

    #[tokio::test]
    async fn enter_loads_session_through_command_bus_and_leaves_landing() {
        let mut app = test_app().await;
        let session_id = app.agent.session_id.clone();
        app.landing = true;
        app.landing_state
            .sessions
            .push(wem_protocol::wire::agent::session::SessionSummary {
                id: session_id.clone(),
                title: "现有会话".into(),
                updated_at: "2026-11-26".into(),
                message_count: 1,
                folder: Some(app.env.working_dir.to_string_lossy().into_owned()),
            });

        app.handle_key(key(KeyCode::Enter));
        let mut bus = crate::app::async_ops::CommandBus::spawn(app.agent.client.clone());
        for command in app.drain_backend_commands() {
            bus.send(command).expect("命令总线仍存活");
        }
        let result = bus.result().await.expect("会话加载结果");
        app.apply_backend_result(result);

        assert!(!app.landing, "加载成功后必须收起启动页");
        assert_eq!(app.agent.session_id, session_id);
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

    /// Ctrl+D 不删会话也不进过滤词（终端 EOF 习惯键；此前命中的正是裸 d 的删除分支）
    #[tokio::test]
    async fn ctrl_d_does_not_delete_session() {
        let mut app = test_app().await;
        session_picker_with_one_item(&mut app);
        app.handle_key(ctrl('d'));
        assert!(!app.landing_state.confirm_delete, "不进确认态");
        assert!(app.drain_backend_commands().is_empty(), "不删");
        assert!(app.landing_state.filter.is_empty(), "也不进过滤词");
    }
}
