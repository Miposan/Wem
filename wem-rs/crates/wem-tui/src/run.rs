//! CLI — Terminal TUI 事件主循环
//!
//! crossterm 事件（键盘/鼠标/焦点）→ App 状态更新 → ratatui 绘制。
//! 启动由 main.rs 调用（连上 daemon 后进入循环，阻塞直到用户退出）。

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crossterm::event::{Event, KeyCode, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};

use crate::app::{App, AppPhase, AppView};
use crate::ui;

/// 事件线程轮询间隔（crossterm poll 的等待窗；事件到达即返回，非忙等）
const EVENT_POLL: std::time::Duration = std::time::Duration::from_millis(50);
/// 活跃帧间隔（流式/工具执行的动画刷新）
const TICK_ACTIVE: std::time::Duration = std::time::Duration::from_millis(80);
/// 空闲帧间隔（只做事件轮询和保底刷新，不重绘）
const TICK_IDLE: std::time::Duration = std::time::Duration::from_millis(500);

pub async fn run(
    client: Arc<dyn crate::daemon_api::DaemonApi>,
    model: String,
    working_dir: std::path::PathBuf,
) -> Result<(), Box<dyn std::error::Error>> {
    crossterm::terminal::enable_raw_mode()?;
    let stdout = std::io::stdout();
    let backend = ratatui::backend::CrosstermBackend::new(stdout);
    let mut terminal = ratatui::Terminal::new(backend)?;
    crossterm::execute!(std::io::stdout(), crossterm::terminal::EnterAlternateScreen)?;
    crossterm::execute!(std::io::stdout(), crossterm::event::EnableMouseCapture)?;
    crossterm::execute!(std::io::stdout(), crossterm::event::EnableFocusChange)?;
    // bracketed paste：多行粘贴作为整块 Event::Paste 事件（否则逐字符进输入框碎裂）
    crossterm::execute!(std::io::stdout(), crossterm::event::EnableBracketedPaste)?;
    terminal.clear()?;

    let mut app = App::new(client, model, working_dir).await;

    let running = Arc::new(AtomicBool::new(true));
    let running_clone = running.clone();
    let (key_tx, mut key_rx) = tokio::sync::mpsc::channel::<crossterm::event::KeyEvent>(100);
    let (mouse_tx, mut mouse_rx) = tokio::sync::mpsc::channel::<MouseEvent>(100);
    let (focus_tx, mut focus_rx) = tokio::sync::mpsc::channel::<()>(16);
    let (paste_tx, mut paste_rx) = tokio::sync::mpsc::channel::<String>(16);
    let _event_thread = tokio::task::spawn_blocking(move || {
        // 粘贴兜底：bracketed paste 失效时（如 mintty/Git Bash 支持不完整），
        // 粘贴的多行 \n 变成 Enter 键，每按一次就触发一次 submit（回复中即
        // 「多次排队」）。检测「快速连续到达」的 Enter（粘贴特征：<30ms），
        // 降级为换行（伪装 Shift+Enter），保住「多行 = 一条消息」。
        // 人工按 Enter 距上一键 >100ms，不受影响。
        let mut last_key_at: Option<std::time::Instant> = None;
        while running_clone.load(Ordering::Relaxed) {
            if crossterm::event::poll(EVENT_POLL).unwrap_or(false) {
                match crossterm::event::read() {
                    Ok(Event::Key(mut key)) if key.kind == KeyEventKind::Press => {
                        let now = std::time::Instant::now();
                        let rapid = last_key_at
                            .map(|t| now.duration_since(t) < std::time::Duration::from_millis(30))
                            .unwrap_or(false);
                        last_key_at = Some(now);
                        if key.code == KeyCode::Enter && rapid {
                            key.modifiers.insert(KeyModifiers::SHIFT);
                        }
                        let _ = key_tx.blocking_send(key);
                    }
                    Ok(Event::Mouse(mouse)) => { let _ = mouse_tx.blocking_send(mouse); }
                    Ok(Event::Paste(text)) => { let _ = paste_tx.blocking_send(text); }
                    Ok(Event::FocusGained) => { let _ = focus_tx.blocking_send(()); }
                    _ => {}
                }
            }
        }
    });

    // 双速 tick：活跃（流式/工具执行中）80ms 保动画流畅；空闲降到 500ms
    // ——空闲时只做事件轮询和保底刷新，不再每秒 12 次全量重绘（长对话的
    // 渲染管线 O(n)，空闲空转是纯浪费）。Delay 策略：切换回来不补发积压 tick
    let mut fast_tick = tokio::time::interval(TICK_ACTIVE);
    fast_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    tokio::pin!(fast_tick);
    let mut idle_tick = tokio::time::interval(TICK_IDLE);
    idle_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    tokio::pin!(idle_tick);

    let mut cursor_visible = false;

    while app.running {
        let mut had_input = false;
        loop {
            let mut drained = false;
            while let Ok(key) = key_rx.try_recv() { app.handle_key(key); drained = true; had_input = true; }
            while let Ok(mouse) = mouse_rx.try_recv() { handle_mouse_event(&mut app, mouse); drained = true; had_input = true; }
            while let Ok(text) = paste_rx.try_recv() { app.handle_paste(&text); drained = true; had_input = true; }
            if focus_rx.try_recv().is_ok() {
                let _ = crossterm::execute!(std::io::stdout(), crossterm::event::EnableMouseCapture);
                drained = true; had_input = true;
            }
            if !drained { break; }
        }

        // 空闲判定：无回复在进行且无事件订阅（SystemNotice 等推送经 rx 到达，
        // rx 存在时保持快 tick 及时拉取）
        let idle = app.phase == AppPhase::Idle
            && app.agent.rx.is_none()
            && !app.sub_agents.has_running_sub();
        tokio::select! {
            Some(key) = key_rx.recv() => { app.handle_key(key); had_input = true; }
            Some(mouse) = mouse_rx.recv() => { handle_mouse_event(&mut app, mouse); had_input = true; }
            Some(text) = paste_rx.recv() => { app.handle_paste(&text); had_input = true; }
            Some(()) = focus_rx.recv() => {
                let _ = crossterm::execute!(std::io::stdout(), crossterm::event::EnableMouseCapture);
                had_input = true;
            }
            _ = fast_tick.tick(), if !idle => {}
            _ = idle_tick.tick(), if idle => {}
        }

        // ── Tick ──
        app.poll_agent_events();
        app.consume_compact_result();
        if !app.running { break; }
        app.tick_frame = app.tick_frame.wrapping_add(1);
        if app.tick_frame % 25 == 0 { app.refresh_git().await; }
        if app.agent.pending_message.is_some() { app.send_pending_message().await; }
        if app.agent.pending_approval.is_some() { app.send_pending_approval().await; }
        if app.agent.pending_question_answer.is_some() { app.send_pending_question().await; }
        if app.picker.pending_resume.is_some() { app.apply_pending_resume().await; }
        if app.picker.pending_rewind_picker { app.picker.pending_rewind_picker = false; app.open_rewind_picker().await; }
        if app.picker.pending_rewind.is_some() { app.apply_pending_rewind().await; }
        if app.sub_agents.pending_task_output.is_some() { app.apply_pending_task_output().await; }
        if app.pending_search.is_some() { app.apply_pending_search().await; }
        if app.sub_agents.pending_task_terminate.is_some() { app.apply_pending_task_terminate().await; }
        if app.picker.pending_destroy.is_some() { app.destroy_pending_session().await; }
        if app.picker.pending_scope_reload { app.picker.pending_scope_reload = false; app.reload_session_list().await; }
        if app.agent.pending_model.is_some() { app.apply_pending_model().await; }
        if app.picker.pending_resume_picker { app.picker.pending_resume_picker = false; app.open_session_picker().await; }
        if app.picker.pending_new_session { app.picker.pending_new_session = false; app.create_new_session().await; }
        if app.config_form.pending_open { app.config_form.pending_open = false; app.open_config_form().await; }
        if app.config_form.pending_save { app.config_form.pending_save = false; app.save_config_form().await; }
        if app.config_form.pending_fetch { app.config_form.pending_fetch = false; app.fetch_provider_models().await; }
        if app.picker.pending_stats { app.picker.pending_stats = false; app.show_stats().await; }
        if app.picker.pending_permissions { app.picker.pending_permissions = false; app.show_permissions().await; }
        if app.picker.pending_compact { app.picker.pending_compact = false; app.do_compact(); }
        if app.picker.pending_diff { app.picker.pending_diff = false; app.show_diff().await; }
        if app.sub_agents.pending_roster { app.sub_agents.pending_roster = false; app.open_agents().await; }
        if let Some(id) = app.sub_agents.pending_view.take() { app.enter_agent_detail(id).await; }
        if app.sub_agents.pending_cancel.is_some() { app.cancel_pending_agent().await; }
        if app.pending_docs_refresh {
            app.pending_docs_refresh = false;
            app.docs.refresh(app.agent.client.as_ref()).await;
        }
        if let Some(key) = app.pending_docs_key.take()
            && app.docs.handle_key(key, app.agent.client.as_ref()).await == crate::app::docs_state::DocsAction::ExitView {
                app.view = AppView::Chat;
            }

        // ── 绘制 ──（有输入 / 有人标记了 needs_redraw / 活跃中必画；
        // Docs 视图维持「只输入时画」的原语义；空闲 tick 只做轮询不重绘）
        let should_draw = if app.view == AppView::Docs {
            had_input
        } else {
            had_input || app.needs_redraw || !idle
        };
        if should_draw {
            app.needs_redraw = false;
            terminal.draw(|f| ui::render(f, &mut app))?;
            if app.view == AppView::Docs
                && let Some((x, y)) = app.docs_cursor
                    && let Ok(size) = terminal.size() {
                        let x = x.min(size.width.saturating_sub(1));
                        let y = y.min(size.height.saturating_sub(1));
                        let _ = terminal.set_cursor_position((x, y));
                    }
        }

        if let Some(text) = app.scroll.copied_text.take()
            && !text.trim().is_empty() { let _ = ui::selection::osc52_copy(&text); }

        let want_visible = app.phase == AppPhase::Idle;
        if want_visible != cursor_visible {
            cursor_visible = want_visible;
            if want_visible { let _ = crossterm::execute!(std::io::stdout(), crossterm::cursor::Show); }
            else { let _ = crossterm::execute!(std::io::stdout(), crossterm::cursor::Hide); }
        }
    }

    running.store(false, Ordering::Relaxed);
    // 退出前落盘（会话 id + 命令统计 + 输入历史；Ctrl+R 历史跨启动可用）
    app.save_state();
    crossterm::execute!(std::io::stdout(), crossterm::event::DisableMouseCapture)?;
    crossterm::execute!(std::io::stdout(), crossterm::event::DisableFocusChange)?;
    crossterm::execute!(std::io::stdout(), crossterm::event::DisableBracketedPaste)?;
    crossterm::terminal::disable_raw_mode()?;
    crossterm::execute!(std::io::stdout(), crossterm::terminal::LeaveAlternateScreen)?;
    terminal.show_cursor()?;
    Ok(())
}

/// 鼠标事件分发
pub(crate) fn handle_mouse_event(app: &mut App, mouse: MouseEvent) {
    match mouse.kind {
        MouseEventKind::ScrollUp => app.wheel_scroll(true),
        MouseEventKind::ScrollDown => app.wheel_scroll(false),
        MouseEventKind::Down(MouseButton::Left) => {
            app.scroll.mouse_down = Some((mouse.column, mouse.row));
            app.selection_start(mouse.column, mouse.row);
        }
        MouseEventKind::Drag(MouseButton::Left) => app.selection_update(mouse.column, mouse.row),
        MouseEventKind::Up(MouseButton::Left) => {
            let down = app.scroll.mouse_down.take();
            let is_click = down
                .map(|(dc, dr)| {
                    (dc as isize - mouse.column as isize).abs() <= 2
                        && (dr as isize - mouse.row as isize).abs() <= 2
                })
                .unwrap_or(false);
            if is_click { app.scroll.selection.clear(); }
            app.selection_finish();
            if is_click {
                let hit_jump = app.scroll.jump_to_bottom_btn.is_some_and(|btn| {
                    mouse.column >= btn.x && mouse.column < btn.x + btn.width
                        && mouse.row >= btn.y && mouse.row < btn.y + btn.height
                });
                if hit_jump {
                    app.scroll.auto_follow = true;
                    app.needs_redraw = true;
                } else {
                    app.handle_thinking_click(mouse.row);
                    app.handle_tool_click(mouse.row);
                }
            }
        }
        _ => {}
    }
}
