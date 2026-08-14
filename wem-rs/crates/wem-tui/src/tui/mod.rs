//! CLI — Terminal TUI 入口
//!
//! 启动 ratatui 事件循环，通过 WS 连 daemon。

pub mod app;
pub mod commands;
pub mod docs;
pub mod ide_context;
pub mod ws_client;
pub mod daemon_api;
#[cfg(test)]
pub mod memory_daemon;
pub mod markdown_blocks;
pub mod ui;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crossterm::event::{Event, KeyEventKind, MouseButton, MouseEvent, MouseEventKind};

pub async fn run(
    client: Arc<dyn crate::tui::daemon_api::DaemonApi>,
    model: String,
) -> Result<(), Box<dyn std::error::Error>> {
    crossterm::terminal::enable_raw_mode()?;
    let stdout = std::io::stdout();
    let backend = ratatui::backend::CrosstermBackend::new(stdout);
    let mut terminal = ratatui::Terminal::new(backend)?;
    crossterm::execute!(std::io::stdout(), crossterm::terminal::EnterAlternateScreen)?;
    crossterm::execute!(std::io::stdout(), crossterm::event::EnableMouseCapture)?;
    crossterm::execute!(std::io::stdout(), crossterm::event::EnableFocusChange)?;
    terminal.clear()?;

    let mut app = app::App::new(client, model).await;

    let running = Arc::new(AtomicBool::new(true));
    let running_clone = running.clone();
    let (key_tx, mut key_rx) = tokio::sync::mpsc::channel::<crossterm::event::KeyEvent>(100);
    let (mouse_tx, mut mouse_rx) = tokio::sync::mpsc::channel::<MouseEvent>(100);
    let (focus_tx, mut focus_rx) = tokio::sync::mpsc::channel::<()>(16);
    let key_tx_signal = key_tx.clone();
    let _event_thread = tokio::task::spawn_blocking(move || {
        while running_clone.load(Ordering::Relaxed) {
            if crossterm::event::poll(std::time::Duration::from_millis(50)).unwrap_or(false) {
                match crossterm::event::read() {
                    Ok(Event::Key(key)) if key.kind == KeyEventKind::Press => {
                        let _ = key_tx.blocking_send(key);
                    }
                    Ok(Event::Mouse(mouse)) => { let _ = mouse_tx.blocking_send(mouse); }
                    Ok(Event::FocusGained) => { let _ = focus_tx.blocking_send(()); }
                    _ => {}
                }
            }
        }
    });

    let tick = tokio::time::interval(std::time::Duration::from_millis(80));
    tokio::pin!(tick);

    let mut cursor_visible = false;

    while app.running {
        let mut had_input = false;
        loop {
            let mut drained = false;
            while let Ok(key) = key_rx.try_recv() { app.handle_key(key); drained = true; had_input = true; }
            while let Ok(mouse) = mouse_rx.try_recv() { handle_mouse_event(&mut app, mouse); drained = true; had_input = true; }
            if focus_rx.try_recv().is_ok() {
                let _ = crossterm::execute!(std::io::stdout(), crossterm::event::EnableMouseCapture);
                drained = true; had_input = true;
            }
            if !drained { break; }
        }

        tokio::select! {
            Some(key) = key_rx.recv() => { app.handle_key(key); had_input = true; }
            Some(mouse) = mouse_rx.recv() => { handle_mouse_event(&mut app, mouse); had_input = true; }
            Some(()) = focus_rx.recv() => {
                let _ = crossterm::execute!(std::io::stdout(), crossterm::event::EnableMouseCapture);
                had_input = true;
            }
            _ = tick.tick() => {}
        }

        // ── Tick ──
        app.poll_agent_events();
        if !app.running { break; }
        app.tick_frame = app.tick_frame.wrapping_add(1);
        if app.tick_frame % 25 == 0 { app.refresh_git().await; }
        if app.agent.pending_message.is_some() { app.send_pending_message().await; }
        if app.agent.pending_approval.is_some() { app.send_pending_approval().await; }
        if app.picker.pending_resume.is_some() { app.apply_pending_resume().await; }
        if app.agent.pending_model.is_some() { app.apply_pending_model().await; }
        if app.picker.pending_resume_picker { app.picker.pending_resume_picker = false; app.open_session_picker().await; }
        if app.picker.pending_new_session { app.picker.pending_new_session = false; app.create_new_session().await; }
        if app.picker.pending_stats { app.picker.pending_stats = false; app.show_stats().await; }
        if app.pending_docs_refresh {
            app.pending_docs_refresh = false;
            app.docs.refresh(app.agent.client.as_ref()).await;
        }
        if let Some(key) = app.pending_docs_key.take() {
            if app.docs.handle_key(key, app.agent.client.as_ref()).await == crate::tui::docs::DocsAction::ExitView {
                app.view = app::AppView::Chat;
            }
        }

        // ── 绘制 ──
        if app.view != app::AppView::Docs || had_input {
            terminal.draw(|f| ui::render(f, &mut app))?;
            if app.view == app::AppView::Docs {
                if let Some((x, y)) = app.docs_cursor {
                    if let Ok(size) = terminal.size() {
                        let x = x.min(size.width.saturating_sub(1));
                        let y = y.min(size.height.saturating_sub(1));
                        let _ = terminal.set_cursor_position((x, y));
                    }
                }
            }
        }

        if let Some(text) = app.scroll.copied_text.take() {
            if !text.trim().is_empty() { let _ = ui::selection::osc52_copy(&text); }
        }

        let want_visible = app.phase == app::AppPhase::Idle;
        if want_visible != cursor_visible {
            cursor_visible = want_visible;
            if want_visible { let _ = crossterm::execute!(std::io::stdout(), crossterm::cursor::Show); }
            else { let _ = crossterm::execute!(std::io::stdout(), crossterm::cursor::Hide); }
        }
    }

    running.store(false, Ordering::Relaxed);
    let _ = key_tx_signal.send(crossterm::event::KeyEvent::new(
        crossterm::event::KeyCode::Null, crossterm::event::KeyModifiers::empty(),
    ));
    crossterm::execute!(std::io::stdout(), crossterm::event::DisableMouseCapture)?;
    crossterm::execute!(std::io::stdout(), crossterm::event::DisableFocusChange)?;
    crossterm::terminal::disable_raw_mode()?;
    crossterm::execute!(std::io::stdout(), crossterm::terminal::LeaveAlternateScreen)?;
    terminal.show_cursor()?;
    Ok(())
}

/// 鼠标事件分发
pub(crate) fn handle_mouse_event(app: &mut app::App, mouse: MouseEvent) {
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
