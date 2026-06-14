//! CLI — Terminal TUI 入口
//!
//! 启动 ratatui 事件循环，通过 AgentRuntime 直接调库（不走 HTTP）。

pub mod app;
pub mod ui;

use std::sync::Arc;

use crate::agent::runtime::AgentRuntime;

pub async fn run(runtime: Arc<AgentRuntime>, model: String) -> Result<(), Box<dyn std::error::Error>> {
    crossterm::terminal::enable_raw_mode()?;
    let stdout = std::io::stdout();
    let backend = ratatui::backend::CrosstermBackend::new(stdout);
    let mut terminal = ratatui::Terminal::new(backend)?;
    crossterm::execute!(std::io::stdout(), crossterm::terminal::EnterAlternateScreen)?;
    terminal.clear()?;

    let mut app = app::App::new(runtime, model).await;

    let (key_tx, mut key_rx) = tokio::sync::mpsc::channel::<crossterm::event::KeyEvent>(100);
    tokio::task::spawn_blocking(move || {
        loop {
            if crossterm::event::poll(std::time::Duration::from_millis(50)).unwrap() {
                if let crossterm::event::Event::Key(key) = crossterm::event::read().unwrap() {
                    if key.kind == crossterm::event::KeyEventKind::Press {
                        let _ = key_tx.blocking_send(key);
                    }
                }
            }
        }
    });

    let tick = tokio::time::interval(std::time::Duration::from_millis(80));
    tokio::pin!(tick);

    // 光标可见性：仅 Idle（输入态）显示，其余模式隐藏（对标 Claude Code 非输入态无闪烁光标）。
    // 每帧只在状态翻转时发送 crossterm 命令，避免重复 IO。
    let mut cursor_visible = false;

    while app.running {
        terminal.draw(|f| ui::render(f, &mut app))?;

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
            _ = tick.tick() => {
                app.poll_agent_events();
                app.tick_frame = app.tick_frame.wrapping_add(1);
                app.pet.tick(&app.phase);
                // 每 ~2s 刷新 git 状态（分支 / 未提交改动数）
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

    crossterm::terminal::disable_raw_mode()?;
    crossterm::execute!(std::io::stdout(), crossterm::terminal::LeaveAlternateScreen)?;
    terminal.show_cursor()?;
    Ok(())
}
