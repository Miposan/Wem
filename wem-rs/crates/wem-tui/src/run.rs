//! CLI — Terminal TUI 事件主循环
//!
//! crossterm 事件（键盘/鼠标/焦点）→ App 状态更新 → ratatui 绘制。
//! 启动由 main.rs 调用（连上 daemon 后进入循环，阻塞直到用户退出）。

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crossterm::event::{
    Event, KeyCode, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};

use crate::app::{App, AppView};
use crate::ui;

/// 事件线程轮询间隔（crossterm poll 的等待窗；事件到达即返回，非忙等）
const EVENT_POLL: std::time::Duration = std::time::Duration::from_millis(50);
/// 活跃帧间隔（流式/工具执行的动画刷新）
const TICK_ACTIVE: std::time::Duration = std::time::Duration::from_millis(80);
/// 空闲帧间隔（只做事件轮询和保底刷新，不重绘）
const TICK_IDLE: std::time::Duration = std::time::Duration::from_millis(500);

/// 终端状态守卫：run 的任何提前返回（draw 失败、渲染路径 panic）都要把
/// 终端还原——此前恢复逻辑只在主循环正常结束后顺序执行，一旦中途 `?`
/// 或 panic，用户终端会留在 raw mode + 备用屏 + 鼠标捕获（Windows 下要
/// 手动 reset）。Drop 在 unwind 时同样执行
struct TerminalGuard;

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = crossterm::terminal::disable_raw_mode();
        let _ = crossterm::execute!(
            std::io::stdout(),
            crossterm::event::DisableMouseCapture,
            crossterm::event::DisableFocusChange,
            crossterm::event::DisableBracketedPaste,
            crossterm::terminal::LeaveAlternateScreen,
            crossterm::cursor::Show
        );
    }
}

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
    // 从这里起终端进入特殊状态：守卫接管恢复（正常退出与异常路径同一份）
    let _terminal_guard = TerminalGuard;

    let mut app = App::new(client, model, working_dir).await;

    let running = Arc::new(AtomicBool::new(true));
    let running_clone = running.clone();
    let (key_tx, mut key_rx) = tokio::sync::mpsc::channel::<crossterm::event::KeyEvent>(100);
    let (mouse_tx, mut mouse_rx) = tokio::sync::mpsc::channel::<MouseEvent>(100);
    let (focus_tx, mut focus_rx) = tokio::sync::mpsc::channel::<()>(16);
    let (paste_tx, mut paste_rx) = tokio::sync::mpsc::channel::<String>(16);
    let (resize_tx, mut resize_rx) = tokio::sync::mpsc::channel::<()>(16);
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
                    Ok(Event::Mouse(mouse)) => {
                        let _ = mouse_tx.blocking_send(mouse);
                    }
                    Ok(Event::Paste(text)) => {
                        let _ = paste_tx.blocking_send(text);
                    }
                    Ok(Event::FocusGained) => {
                        let _ = focus_tx.blocking_send(());
                    }
                    // 窗口缩放：必须触发一次重绘。终端自己回流会把整屏打乱，
                    // 而按需帧调度下空闲时不重绘——此前 resize 事件在这里被
                    // 丢掉，空闲时拖窗口就是花屏，直到用户随便按一个键
                    Ok(Event::Resize(_, _)) => {
                        let _ = resize_tx.blocking_send(());
                    }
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

    // 光标显隐不在这里管：ratatui 每帧按 Frame 里有没有光标位置来决定
    // Show/Hide，位置由渲染层给（输入框写可编辑时的光标、文档视图写编辑
    // 光标）。此前这里另有一套 phase 驱动的 Show/Hide，与帧里那套是同一个
    // 事实的两份判断——运行中输入框其实可编辑（回车入队），两套判据分叉，
    // 光标就"没了"
    while app.running {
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
            while let Ok(text) = paste_rx.try_recv() {
                app.handle_paste(&text);
                drained = true;
                had_input = true;
            }
            if focus_rx.try_recv().is_ok() {
                let _ =
                    crossterm::execute!(std::io::stdout(), crossterm::event::EnableMouseCapture);
                drained = true;
                had_input = true;
            }
            if !drained {
                break;
            }
        }

        // 按需帧调度（对标 Codex 的帧请求合并）：只有「画面在动」才需要
        // 节拍——spinner（条上运行单元 / 工具卡）与状态词点点（进行中的
        // 几个阶段）在动才算；纯挂起等待（审批 / 提问是静态画面）与空闲
        // 一样降慢 tick、不重绘，不再 80ms 空转
        // has_running_unit 已覆盖「子 agent 或后台任务在跑」（名册口径），
        // 不必再问一遍事件流自己的 spawned 集合——那是同一事实的第二份来源
        // 提问的自动解决倒计时也算「画面在动」（倒计时数字每秒变，要持续重绘）
        let animating = app.units.has_running_unit()
            || app.main.chat.tools_running
            || app.phase.is_busy()
            || app.question_auto_counting();
        let idle = !animating;
        tokio::select! {
            Some(key) = key_rx.recv() => { app.handle_key(key); had_input = true; }
            Some(mouse) = mouse_rx.recv() => { handle_mouse_event(&mut app, mouse); had_input = true; }
            Some(text) = paste_rx.recv() => { app.handle_paste(&text); had_input = true; }
            Some(()) = focus_rx.recv() => {
                let _ = crossterm::execute!(std::io::stdout(), crossterm::event::EnableMouseCapture);
                had_input = true;
            }
            Some(()) = resize_rx.recv() => { app.needs_redraw = true; }
            _ = fast_tick.tick(), if !idle => {}
            _ = idle_tick.tick(), if idle => {}
        }

        // ── Tick ──
        app.poll_agent_events();
        app.consume_compact_result();
        if !app.running {
            break;
        }
        app.tick_frame = app.tick_frame.wrapping_add(1);
        // git 状态：空闲时每 5 秒刷一次——git status 是子进程 + 仓库 IO，
        // 干活中的交互潮里不抢（帧计数受双速 tick 影响，用时间戳限频）
        if idle
            && app.git_rx.is_none()
            && app
                .git_refreshed_at
                .is_none_or(|t| t.elapsed() >= std::time::Duration::from_secs(5))
        {
            app.git_refreshed_at = Some(std::time::Instant::now());
            app.spawn_git_refresh();
        }
        app.poll_git_refresh();
        if app.agent.pending_outgoing.is_some() {
            app.send_pending_outgoing().await;
        }
        if app.agent.pending_approval.is_some() {
            app.send_pending_approval().await;
        }
        // 自动解决窗口到点（用户未答）：按下标 0 自动提交，再走下面统一发送
        app.maybe_auto_resolve_question();
        // 已作答待发：判据是 ctx 自己的 submitted（答案与面板同一份数据）
        if app
            .agent
            .pending_question
            .as_ref()
            .is_some_and(|q| q.submitted.is_some())
        {
            app.send_pending_question().await;
        }
        if app.picker.pending_resume.is_some() {
            app.apply_pending_resume().await;
        }
        if app.picker.pending_rewind_picker {
            app.picker.pending_rewind_picker = false;
            app.open_rewind_picker().await;
        }
        if app.picker.pending_rewind.is_some() {
            app.apply_pending_rewind().await;
        }
        if app.pending_search.is_some() {
            app.apply_pending_search().await;
        }
        if app.picker.pending_destroy.is_some() {
            app.destroy_pending_session().await;
        }
        if app.picker.pending_scope_reload {
            app.picker.pending_scope_reload = false;
            app.reload_session_list().await;
        }
        if app.agent.pending_model.is_some() {
            app.apply_pending_model().await;
        }
        if app.agent.pending_default_model {
            app.apply_pending_default_model().await;
        }
        if app.agent.pending_dequeue_all {
            app.apply_pending_dequeue().await;
        }
        if app.pending_clear_session {
            app.apply_pending_clear_session().await;
        }
        if app.picker.pending_resume_picker {
            app.picker.pending_resume_picker = false;
            app.open_session_picker().await;
        }
        if app.picker.pending_new_session {
            app.picker.pending_new_session = false;
            app.create_new_session().await;
        }
        if app.config_form.pending_open {
            app.config_form.pending_open = false;
            app.open_config_form().await;
        }
        if app.config_form.pending_save {
            app.config_form.pending_save = false;
            app.save_config_form().await;
        }
        if app.config_form.pending_fetch {
            app.config_form.pending_fetch = false;
            app.fetch_provider_models().await;
        }
        if app.picker.pending_stats {
            app.picker.pending_stats = false;
            app.show_stats().await;
        }
        if app.picker.pending_permissions {
            app.picker.pending_permissions = false;
            app.show_permissions().await;
        }
        if app.picker.pending_compact {
            app.picker.pending_compact = false;
            app.do_compact();
        }
        if app.picker.pending_diff {
            app.picker.pending_diff = false;
            app.show_diff().await;
        }
        // 执行单元条与观察视图：初始拉取 / 存档 / 任务输出 / 终止
        if app.units.pending_roster {
            app.units.pending_roster = false;
            app.fetch_initial_roster().await;
        }
        if let Some(id) = app.units.pending_archive.take() {
            app.fetch_agent_archive(id).await;
        }
        if app.units.pending_task_fetch {
            app.units.pending_task_fetch = false;
            app.fetch_task_output().await;
        }
        if app.units.pending_stop.is_some() {
            app.apply_pending_stop().await;
        }
        app.maybe_refresh_task_view();
        if app.pending_docs_refresh {
            app.pending_docs_refresh = false;
            app.docs.refresh(app.agent.client.as_ref()).await;
        }
        while let Some(key) = app.pending_docs_keys.pop_front() {
            if app.docs.handle_key(key, app.agent.client.as_ref()).await
                == crate::app::docs_state::DocsAction::ExitView
            {
                app.view = AppView::Chat;
                break;
            }
        }

        // ── 绘制 ──（有输入 / 有人标记了 needs_redraw / 画面在动必画；
        // Docs 视图维持「只输入时画」的原语义）
        let should_draw = if app.view == AppView::Docs {
            had_input
        } else {
            had_input || app.needs_redraw || animating
        };
        if should_draw {
            app.needs_redraw = false;
            // synchronized output（BSU/ESU）：整帧原子提交防撕裂；
            // 不识别这两个私有序列的老终端会直接忽略（安全）
            let mut out = std::io::stdout();
            let _ = std::io::Write::write_all(&mut out, b"\x1b[?2026h");
            terminal.draw(|f| ui::render(f, &mut app))?;
            let _ = std::io::Write::write_all(&mut out, b"\x1b[?2026l");
            let _ = std::io::Write::flush(&mut out);

            // 光标在同步更新块**之外**落位：ratatui 把「显示 + 定位」放在块内
            // （draw 内部），而部分终端的同步输出实现里块内的光标指令不生效——
            // 症状正是「输入框有焦点却看不到光标」。这里拿渲染层记下的同一份
            // 落点在 ESU 之后再落一次（越界钳到屏幕内）
            let pos = app.cursor_pos.map(|(x, y)| match terminal.size() {
                Ok(size) => (
                    x.min(size.width.saturating_sub(1)),
                    y.min(size.height.saturating_sub(1)),
                ),
                Err(_) => (x, y),
            });
            match pos {
                Some((x, y)) => {
                    let _ = terminal.show_cursor();
                    let _ = terminal.set_cursor_position((x, y));
                }
                None => {
                    let _ = terminal.hide_cursor();
                }
            }
        }

        // 选区复制的消费：主对话或当前观察视图（各写各自的 copied_text；
        // 此前只读主对话——子 agent 视图里复制会静默失效）。结果回显：
        // 失败必须说（剪贴板不可用），成功给一行回执
        let copied = app
            .main
            .scroll
            .copied_text
            .take()
            .or_else(|| app.active_scroll_mut().and_then(|s| s.copied_text.take()));
        if let Some(text) = copied
            && !text.trim().is_empty()
        {
            let lines = text.lines().count();
            if let Err(e) = ui::selection::osc52_copy(&text) {
                // 失败要留痕（少见且重要）——进主对话流
                app.main.chat.push_entry(crate::app::ChatEntry::SystemInfo {
                    text: format!("复制失败：{e}"),
                });
                app.needs_redraw = true;
            } else if lines > 1 {
                // 成功是高频轻反馈——底部短暂提示，不刷主对话流
                app.toast = Some((format!("已复制 {lines} 行"), std::time::Instant::now()));
                app.needs_redraw = true;
            }
        }

        // toast 过期清理（2.5 秒自灭；渲染侧只读，清理在 tick）
        if let Some((_, at)) = &app.toast
            && at.elapsed() > std::time::Duration::from_millis(2500)
        {
            app.toast = None;
            app.needs_redraw = true;
        }
    }

    running.store(false, Ordering::Relaxed);
    // 退出前落盘（会话 id + 命令统计 + 输入历史；Ctrl+R 历史跨启动可用）
    app.save_state();
    // 终端恢复由 TerminalGuard（drop 时）统一执行——正常退出与异常同一份
    Ok(())
}

/// 鼠标事件分发（语义在 app::mouse_ops——模态归属、选区边界、命中判定
/// 都在那里，这里只做事件到动作的翻译）
pub(crate) fn handle_mouse_event(app: &mut App, mouse: MouseEvent) {
    match mouse.kind {
        MouseEventKind::ScrollUp => app.wheel_scroll(true),
        MouseEventKind::ScrollDown => app.wheel_scroll(false),
        MouseEventKind::Down(MouseButton::Left) => app.mouse_press(mouse.column, mouse.row),
        MouseEventKind::Drag(MouseButton::Left) => app.mouse_drag(mouse.column, mouse.row),
        MouseEventKind::Up(MouseButton::Left) => {
            app.mouse_release(mouse.column, mouse.row);
        }
        _ => {}
    }
}
