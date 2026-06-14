//! CLI — Terminal TUI 入口
//!
//! 启动 ratatui 事件循环，通过 AgentRuntime 直接调库（不走 HTTP）。
//!
//! 鼠标：启用 capture 接收滚轮 + 左键拖拽自建文本选择。

pub mod app;
pub mod ui;
pub mod frame_rate_limiter;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use crossterm::event::{Event, KeyEventKind, MouseButton, MouseEvent, MouseEventKind};
use crate::agent::runtime::AgentRuntime;

use frame_rate_limiter::FrameRateLimiter;

pub async fn run(runtime: Arc<AgentRuntime>, model: String) -> Result<(), Box<dyn std::error::Error>> {
    crossterm::terminal::enable_raw_mode()?;
    let stdout = std::io::stdout();
    let backend = ratatui::backend::CrosstermBackend::new(stdout);
    let mut terminal = ratatui::Terminal::new(backend)?;
    crossterm::execute!(std::io::stdout(), crossterm::terminal::EnterAlternateScreen)?;
    crossterm::execute!(std::io::stdout(), crossterm::event::EnableMouseCapture)?;
    terminal.clear()?;

    let mut app = app::App::new(runtime, model).await;

    let running = Arc::new(AtomicBool::new(true));
    let running_clone = running.clone();

    let (key_tx, mut key_rx) = tokio::sync::mpsc::channel::<crossterm::event::KeyEvent>(100);
    let (mouse_tx, mut mouse_rx) = tokio::sync::mpsc::channel::<MouseEvent>(100);
    let key_tx_for_signal = key_tx.clone();
    let _event_thread = tokio::task::spawn_blocking(move || {
        while running_clone.load(Ordering::Relaxed) {
            if crossterm::event::poll(std::time::Duration::from_millis(50)).unwrap() {
                match crossterm::event::read().unwrap() {
                    Event::Key(key) if key.kind == KeyEventKind::Press => {
                        let _ = key_tx.blocking_send(key);
                    }
                    Event::Mouse(mouse) => {
                        let _ = mouse_tx.blocking_send(mouse);
                    }
                    _ => {}
                }
            }
        }
    });

    let tick = tokio::time::interval(std::time::Duration::from_millis(80));
    tokio::pin!(tick);

    let mut frame_limiter = FrameRateLimiter::default();
    let mut cursor_visible = false;

    while app.running {
        // ── 批量 drain 输入事件（多个 mouse drag 只画一次）──
        loop {
            let mut drained = false;
            while let Ok(key) = key_rx.try_recv() {
                app.handle_key(key);
                app.needs_redraw = true;
                drained = true;
            }
            while let Ok(mouse) = mouse_rx.try_recv() {
                handle_mouse_event(&mut app, mouse);
                app.needs_redraw = true;
                drained = true;
            }
            if !drained {
                break;
            }
        }

        // ── 等 tick 或新事件 ──
        tokio::select! {
            Some(key) = key_rx.recv() => {
                app.handle_key(key);
                app.needs_redraw = true;
            }
            Some(mouse) = mouse_rx.recv() => {
                handle_mouse_event(&mut app, mouse);
                app.needs_redraw = true;
            }
            _ = tick.tick() => {}
        }

        // ── Tick 逻辑 ──
        app.poll_agent_events();
        if !app.running { break; }
        app.tick_frame = app.tick_frame.wrapping_add(1);
        if app.tick_frame % 25 == 0 {
            app.refresh_git().await;
        }
        if app.pending_message.is_some() {
            app.send_pending_message().await;
        }
        if app.pending_approval.is_some() {
            app.send_pending_approval().await;
        }
        if app.pending_mode_change.is_some() {
            app.apply_pending_mode_change().await;
        }
        if app.pending_resume.is_some() {
            app.apply_pending_resume().await;
        }

        // tick 每轮都触发绘制（驱动动画 + 确保 poll_agent_events 产生的帧不丢）
        app.needs_redraw = true;

        // ── 绘制（帧率限制 120fps）──
        let now = Instant::now();
        if app.needs_redraw && frame_limiter.time_until_next_draw(now).is_none() {
            terminal.draw(|f| ui::render(f, &mut app))?;
            frame_limiter.mark_emitted(Instant::now());
            app.needs_redraw = false;

            if let Some(text) = app.copied_text.take() {
                if !text.trim().is_empty() {
                    let _ = ui::selection::osc52_copy(&text);
                }
            }

            let want_visible = app.phase == app::AppPhase::Idle;
            if want_visible != cursor_visible {
                cursor_visible = want_visible;
                if want_visible {
                    let _ = crossterm::execute!(std::io::stdout(), crossterm::cursor::Show);
                } else {
                    let _ = crossterm::execute!(std::io::stdout(), crossterm::cursor::Hide);
                }
            }
        }
    }

    // 通知 event reader 线程退出
    running.store(false, Ordering::Relaxed);
    // 往 channel 发一条假消息以解除 poll 阻塞（如果正在 poll）
    let _ = key_tx_for_signal.send(crossterm::event::KeyEvent::new(
        crossterm::event::KeyCode::Null,
        crossterm::event::KeyModifiers::empty(),
    ));

    crossterm::execute!(std::io::stdout(), crossterm::event::DisableMouseCapture)?;
    crossterm::terminal::disable_raw_mode()?;
    crossterm::execute!(std::io::stdout(), crossterm::terminal::LeaveAlternateScreen)?;
    terminal.show_cursor()?;
    Ok(())
}

/// 鼠标事件分发
fn handle_mouse_event(app: &mut app::App, mouse: MouseEvent) {
    match mouse.kind {
        MouseEventKind::ScrollUp => app.wheel_scroll(true),
        MouseEventKind::ScrollDown => app.wheel_scroll(false),
        MouseEventKind::Down(MouseButton::Left) => app.selection_start(mouse.column, mouse.row),
        MouseEventKind::Drag(MouseButton::Left) => app.selection_update(mouse.column, mouse.row),
        MouseEventKind::Up(MouseButton::Left) => app.selection_finish(),
        _ => {}
    }
}
