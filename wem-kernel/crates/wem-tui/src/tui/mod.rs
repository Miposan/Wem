//! CLI — Terminal TUI 入口
//!
//! 启动 ratatui 事件循环，通过 AgentRuntime 直接调库（不走 HTTP）。
//!
//! 鼠标：启用 capture 接收滚轮 + 左键拖拽自建文本选择。

pub mod app;
pub mod commands;
pub mod agent_events;
pub mod docs;
pub mod ide_context;
pub mod ws_client;
pub mod daemon_api;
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
    // 开启 focus 事件报告 —— 用于 FocusGained 时重新激活 mouse capture
    // （对标 CodeWhale recover_terminal_modes：某些终端首次 mouse tracking 不激活，
    //   focus 切换后重 enable 才稳定）
    crossterm::execute!(std::io::stdout(), crossterm::event::EnableFocusChange)?;
    terminal.clear()?;

    let mut app = app::App::new(client, model).await;

    // event reader 线程：阻塞 poll + read，把 key/mouse 事件送入 channel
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
                    Ok(Event::Mouse(mouse)) => {
                        let _ = mouse_tx.blocking_send(mouse);
                    }
                    // FocusGained：终端重获焦点 → 通知主循环重新激活 mouse capture
                    // （对标 CodeWhale recover_terminal_modes on FocusGained）
                    Ok(Event::FocusGained) => {
                        let _ = focus_tx.blocking_send(());
                    }
                    _ => {}
                }
            }
        }
    });

    let tick = tokio::time::interval(std::time::Duration::from_millis(80));
    tokio::pin!(tick);

    let mut cursor_visible = false;

    while app.running {
        // ── 批量 drain 所有待处理输入事件（多个 mouse drag 合并处理）──
        // had_input：本轮是否有真实输入（文档视图下只按需重绘，避免无动画的 80ms 空转重绘）
        let mut had_input = false;
        loop {
            let mut drained = false;
            while let Ok(key) = key_rx.try_recv() {
                app.handle_key(key);
                drained = true;
                had_input = true;
            }
            while let Ok(mouse) = mouse_rx.try_recv() {
                handle_mouse_event(&mut app, mouse);
                drained = true;
                had_input = true;
            }
            // FocusGained：重新激活 mouse capture（对标 CodeWhale recover）
            if focus_rx.try_recv().is_ok() {
                let _ = crossterm::execute!(std::io::stdout(), crossterm::event::EnableMouseCapture);
                drained = true;
                had_input = true;
            }
            if !drained {
                break;
            }
        }

        // ── 阻塞等下一个事件或 tick ──
        tokio::select! {
            Some(key) = key_rx.recv() => {
                app.handle_key(key);
                had_input = true;
            }
            Some(mouse) = mouse_rx.recv() => {
                handle_mouse_event(&mut app, mouse);
                had_input = true;
            }
            // 焦点恢复：终端重获焦点时重新激活 mouse capture
            Some(()) = focus_rx.recv() => {
                let _ = crossterm::execute!(std::io::stdout(), crossterm::event::EnableMouseCapture);
                had_input = true;
            }
            _ = tick.tick() => {}
        }

        // ── Tick 逻辑（每轮执行）──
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
        if app.pending_resume.is_some() {
            app.apply_pending_resume().await;
        }
        if app.pending_model.is_some() {
            app.apply_pending_model().await;
        }
        if app.pending_resume_picker {
            app.pending_resume_picker = false;
            app.open_session_picker().await;
        }
        if app.pending_new_session {
            app.pending_new_session = false;
            app.create_new_session().await;
        }
        if app.pending_stats {
            app.pending_stats = false;
            app.show_stats().await;
        }
        if app.pending_docs_refresh {
            app.pending_docs_refresh = false;
            app.docs.refresh(app.client.as_ref()).await;
        }
        if let Some(key) = app.pending_docs_key.take() {
            if app.docs.handle_key(key, app.client.as_ref()).await == crate::tui::docs::DocsAction::ExitView {
                app.view = app::AppView::Chat;
            }
        }

        // ── 绘制 ──
        // 对话视图：保持每 tick 无条件（spinner/流式动画需要）；文档视图：仅输入时重绘
        // （无动画场景，跳过 80ms 空转全屏重绘，编辑不再卡顿）
        if app.view != app::AppView::Docs || had_input {
            terminal.draw(|f| ui::render(f, &mut app))?;

            // 文档视图：draw 后把真实终端光标移到编辑位置（编辑器"无感"体验）。
            // 仅在光标坐标有效时设置；不做 hide（避免误隐藏），坐标 clamp 到可视区。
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

        // OSC 52 复制选区文本（draw 已提取到 app.copied_text）
        if let Some(text) = app.copied_text.take() {
            if !text.trim().is_empty() {
                let _ = ui::selection::osc52_copy(&text);
            }
        }

        // 光标可见性：仅 Idle（输入态）显示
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

    // 通知 event reader 线程退出
    running.store(false, Ordering::Relaxed);
    let _ = key_tx_signal.send(crossterm::event::KeyEvent::new(
        crossterm::event::KeyCode::Null,
        crossterm::event::KeyModifiers::empty(),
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
            app.mouse_down_terminal = Some((mouse.column, mouse.row));
            app.selection_start(mouse.column, mouse.row);
        }
        MouseEventKind::Drag(MouseButton::Left) => app.selection_update(mouse.column, mouse.row),
        MouseEventKind::Up(MouseButton::Left) => {
            // 单击判定：按下与抬起位置接近（容差 2 cell）视为点击，否则视为拖选结束。
            // 不依赖 selection.has_selection——残留选区 / 点击时微小移动（触发 Drag 设 focus）
            // 会让旧的"无选区即点击"判定失效，折叠行点了不展开。
            let down = app.mouse_down_terminal.take();
            let is_click = down
                .map(|(dc, dr)| {
                    (dc as isize - mouse.column as isize).abs() <= 2
                        && (dr as isize - mouse.row as isize).abs() <= 2
                })
                .unwrap_or(false);
            if is_click {
                app.selection.clear();
            }
            app.selection_finish();
            if is_click {
                // Jump to bottom 按钮优先：命中后跳回最新，不继续处理折叠点击
                // （按钮浮在内容上方，该区域无其他可点目标）
                let hit_jump = app.jump_to_bottom_btn.is_some_and(|btn| {
                    mouse.column >= btn.x
                        && mouse.column < btn.x + btn.width
                        && mouse.row >= btn.y
                        && mouse.row < btn.y + btn.height
                });
                if hit_jump {
                    app.auto_scroll = true;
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
