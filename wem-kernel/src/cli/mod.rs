//! CLI — Terminal TUI 入口
//!
//! 启动 ratatui 事件循环，通过 AgentRuntime 直接调库（不走 HTTP）。
//!
//! 鼠标：启用 capture 接收滚轮（聊天区上下滚动）。
//! 文本选择：按住 **Shift + 拖拽**（终端原生选择，绕过 capture ——
//!   Windows Terminal / iTerm2 / Alacritty / kitty 等现代终端均支持）。
//! 若终端不支持 Shift 选中，需自建坐标映射（后续 L3）。

pub mod app;
pub mod ui;

use std::sync::Arc;

use crossterm::event::{Event, KeyEventKind, MouseButton, MouseEvent, MouseEventKind};
use crate::agent::runtime::AgentRuntime;

pub async fn run(runtime: Arc<AgentRuntime>, model: String) -> Result<(), Box<dyn std::error::Error>> {
    crossterm::terminal::enable_raw_mode()?;
    let stdout = std::io::stdout();
    let backend = ratatui::backend::CrosstermBackend::new(stdout);
    let mut terminal = ratatui::Terminal::new(backend)?;
    crossterm::execute!(std::io::stdout(), crossterm::terminal::EnterAlternateScreen)?;
    crossterm::execute!(std::io::stdout(), crossterm::event::EnableMouseCapture)?;
    terminal.clear()?;

    let mut app = app::App::new(runtime, model).await;

    let (key_tx, mut key_rx) = tokio::sync::mpsc::channel::<crossterm::event::KeyEvent>(100);
    let (mouse_tx, mut mouse_rx) = tokio::sync::mpsc::channel::<MouseEvent>(100);
    tokio::task::spawn_blocking(move || {
        loop {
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

    // 光标可见性：仅 Idle（输入态）显示，其余模式隐藏（对标 Claude Code 非输入态无闪烁光标）。
    let mut cursor_visible = false;

    while app.running {
        terminal.draw(|f| ui::render(f, &mut app))?;

        // OSC 52 复制选区文本到系统剪贴板（draw 已提取到 app.copied_text）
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

        tokio::select! {
            Some(key) = key_rx.recv() => {
                app.handle_key(key);
            }
            Some(mouse) = mouse_rx.recv() => {
                match mouse.kind {
                    MouseEventKind::ScrollUp => app.wheel_scroll(true),
                    MouseEventKind::ScrollDown => app.wheel_scroll(false),
                    // 左键拖拽 = 自建文本选择（mouse capture 下原生选择失效）
                    MouseEventKind::Down(MouseButton::Left) => app.selection_start(mouse.column, mouse.row),
                    MouseEventKind::Drag(MouseButton::Left) => app.selection_update(mouse.column, mouse.row),
                    MouseEventKind::Up(MouseButton::Left) => app.selection_finish(),
                    _ => {}
                }
            }
            _ = tick.tick() => {
                app.poll_agent_events();
                app.tick_frame = app.tick_frame.wrapping_add(1);
                app.pet.tick(&app.phase);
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
            }
        }
    }

    crossterm::execute!(std::io::stdout(), crossterm::event::DisableMouseCapture)?;
    crossterm::terminal::disable_raw_mode()?;
    crossterm::execute!(std::io::stdout(), crossterm::terminal::LeaveAlternateScreen)?;
    terminal.show_cursor()?;
    Ok(())
}
