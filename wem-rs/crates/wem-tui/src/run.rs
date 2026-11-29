//! CLI — Terminal TUI 事件主循环
//!
//! crossterm 事件（键盘/鼠标/焦点）→ App 状态更新 → ratatui 绘制。
//! 启动由 main.rs 调用（连上 daemon 后进入循环，阻塞直到用户退出）。

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crossterm::event::{
    Event, KeyCode, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};

use crate::app::App;
use crate::app::async_ops::CommandBus;
use crate::ui;

// ── 时序表：主循环全部时间旋钮，一眼看全 ────────────────────────────────
//
// | 旋钮              | 值    | 防什么 / 管什么                                    |
// |-------------------|-------|----------------------------------------------------|
// | EVENT_POLL        | 50ms  | 事件线程的等待窗（事件到达即返回，非忙等）          |
// | TICK_ACTIVE       | 33ms  | 画面在动时的保底节拍（≈30fps，够顺又不白付 IPC）    |
// | TICK_IDLE         | 500ms | 空闲保底醒来看一眼（画面没变不重绘）                |
// | SPINNER_FRAME_MS  | 50ms  | spinner 换帧间隔（动画速度只看它，与 tick 解耦）    |
// | DRAW_MIN_INTERVAL | 16ms  | 帧距上限（≈60fps）：事件洪峰下合并重绘，防饿死输入  |
// | BURST_GAP         | 8ms   | 字符连发判歇：流歇了把攒的重绘一次出（见下）        |
// | BURST_MAX_HOLD    | 60ms  | 连发整股最长 hold：再长的流也定期出帧               |
//
// 流式匀速泵的节拍（PACE_MIN_INTERVAL）在 stream_pacer.rs，跟泵的速率常量住一起。

const EVENT_POLL: std::time::Duration = std::time::Duration::from_millis(50);
const TICK_ACTIVE: std::time::Duration = std::time::Duration::from_millis(33);
const TICK_IDLE: std::time::Duration = std::time::Duration::from_millis(500);
/// spinner 多少毫秒换一帧（20fps：一圈 8 帧 ≈ 400ms；比 12.5fps 顺）
const SPINNER_FRAME_MS: u128 = 50;
const DRAW_MIN_INTERVAL: std::time::Duration = std::time::Duration::from_millis(16);
// ── 字符流合并（学 Codex / CodeWhale 的 paste-burst）─────────────────────
//
// Windows 上粘贴没有「一次性的 Paste 事件」：crossterm 的 Windows 事件源读
// Win32 控制台记录，没有 bracketed paste 解析——粘贴就是一串逐字符的按键流。
// 按键流。Codex 的做法：字符即到即插（顺序天然正确、粘贴末尾没有
// 「等流结束」的尾巴延迟），只把重绘合并——连发期间推迟出帧，流歇
// 下来一次画掉。非 ASCII 一样参与合并：实测（WEM_TUI_TRACE_INPUT）
// 输入法一次上屏 3 个字，逐字各画一帧时第二、三帧要等 ConPTY 消化
// 上一帧（25–230ms 的反压停顿）——「拖泥带水」正是逐帧 flush 造成的，
// 合并成一帧反而最快。单字不受影响：间隔 >8ms 时 streak 恒为 1，立即画
/// 连发判定：两个字符间隔超过它，流就算歇了，把攒着的重绘出掉
const BURST_GAP: std::time::Duration = std::time::Duration::from_millis(8);
/// 连发期间整股最长 hold：再长的流也每 60ms 出一帧（Codex 的 Windows 值）
const BURST_MAX_HOLD: std::time::Duration = std::time::Duration::from_millis(60);
/// 终端状态守卫：run 的任何提前返回（draw 失败、渲染路径 panic）都要把
/// 终端还原——此前恢复逻辑只在主循环正常结束后顺序执行，一旦中途 ?
/// 或 panic，用户终端会留在 raw mode + 备用屏 + 鼠标捕获（Windows 下要
/// 手动 reset）。Drop 在 unwind 时同样执行
struct TerminalGuard;

/// 共享写缓冲：ratatui 后端与我们自己写的转义序列（同步输出块 / 光标）共用
/// 同一份内存缓冲。一帧的写入先攒在这里，draw 结尾 flush 一次——Windows 上
/// 每次 write 都是一次 ConPTY 往返，逐段写会把一帧拆成几十次 IPC
#[derive(Clone, Default)]
struct SharedWriter(Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for SharedWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        // 整帧一次写：取出缓冲、释放锁后再做 I/O，避免写磁盘期间占着锁
        let bytes = std::mem::take(&mut *self.0.lock().unwrap_or_else(|e| e.into_inner()));
        if bytes.is_empty() {
            return Ok(());
        }
        let mut out = std::io::stdout();
        out.write_all(&bytes)?;
        out.flush()
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        crate::terminal::restore();
    }
}

pub async fn run(
    client: Arc<dyn crate::daemon_api::DaemonApi>,
    model: String,
    working_dir: std::path::PathBuf,
) -> Result<(), Box<dyn std::error::Error>> {
    // 进入终端：先复位上一实例可能留下的模式（悬空的同步更新块会把我们
    // 的帧一直攒着不画——同终端 Ctrl+C 后重启回显发粘的根因；另有双推的
    // kitty 档、残留的鼠标捕获等），再启用本实例需要的。见 terminal.rs
    crate::terminal::enter()?;
    // 共享写缓冲：后端与我们自己写的转义序列（同步输出块 / 光标）共用一份，
    // 一帧只在最后 flush 一次。Windows 上每次 write 都是一次 ConPTY 往返，
    // 逐段写会把一帧拆成几十次 IPC
    let writer = SharedWriter::default();
    let backend = ratatui::backend::CrosstermBackend::new(writer.clone());
    let mut terminal = ratatui::Terminal::new(backend)?;
    terminal.clear()?;
    std::io::Write::flush(&mut writer.clone())?;
    // 从这里起终端进入特殊状态：守卫接管恢复（正常退出与异常路径同一份）
    let _terminal_guard = TerminalGuard;

    let mut app = App::new(client, model, working_dir, true).await;
    let mut command_bus = CommandBus::spawn_with_epochs(
        app.agent.client.clone(),
        app.session_generation_handle(),
        app.cancel_epoch_handle(),
    );

    let running = Arc::new(AtomicBool::new(true));
    let running_clone = running.clone();
    // 按键带上「读到时刻」：输入延迟追踪（WEM_TUI_TRACE_INPUT=1）据此拆段
    let (key_tx, mut key_rx) =
        tokio::sync::mpsc::channel::<(std::time::Instant, crossterm::event::KeyEvent)>(100);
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
                        let _ = key_tx.blocking_send((now, key));
                    }
                    // 纯移动事件不消费：终端会把鼠标划过也报上来，逐条入队
                    // 会挤占有界通道（阻塞发送）→ 键盘读取被反压卡住
                    Ok(Event::Mouse(mouse)) if mouse.kind == MouseEventKind::Moved => {}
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

    // 双速 tick：画面在动时 33ms 保底节拍，空闲降到 500ms 只做保底刷新
    // （画面没变不重绘，长对话空闲空转是纯浪费）。Delay 策略：切换回来
    // 不补发积压 tick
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
    let mut last_draw: Option<std::time::Instant> = None;
    // 动画帧基准：帧序号 = 启动以来的毫秒 ÷ SPINNER_FRAME_MS（见 Tick 段）
    let anim_started = std::time::Instant::now();
    // 光标写入去重：位置/显隐没变就不再发转义序列（conpty 上每次写都是
    // 一次 IPC；高频按键时这些冗余写会直接叠进输入延迟）
    let mut cursor_shown = false;
    let mut last_cursor: Option<(u16, u16)> = None;
    // 本帧是否由输入触发（决定要不要包同步输出块）；合并进同一帧后仍算输入帧
    let mut input_frame = false;
    // 最近一次泵放字时刻（泵里还有字时据此到点唤醒，见 pace_stream）
    let mut last_pace: Option<std::time::Instant> = None;
    // ASCII 连发计数与最后一个的到达时刻（重绘合并判定，见 BURST_GAP）
    let mut char_streak = 0usize;
    let mut last_plain_at: Option<std::time::Instant> = None;
    let mut burst_hold_since: Option<std::time::Instant> = None;
    // 输入延迟追踪（opt-in）：read → 主循环处理 → 帧提交三段各自多长。
    // 用来区分「终端/输入法慢」还是「我们处理慢」
    let trace_input = std::env::var("WEM_TUI_TRACE_INPUT").is_ok_and(|v| v == "1");
    // 运行期产物，落系统临时目录且不清：留给人事后分析。文件名带启动时刻与
    // 进程号，一次运行一份——两次运行的按键延迟不会串进同一份日志
    let trace_path = trace_input.then(|| {
        std::env::temp_dir().join(format!(
            "wem-input-trace-{}-{}.log",
            chrono::Local::now().format("%Y%m%d-%H%M%S"),
            std::process::id()
        ))
    });
    let mut pending_key_at: Option<std::time::Instant> = None;
    let mut key_handled_at: Option<std::time::Instant> = None;
    let mut prev_key_read_at: Option<std::time::Instant> = None;
    while app.running {
        let mut had_input = false;
        while let Some(result) = command_bus.try_result() {
            app.apply_backend_result(result);
        }
        loop {
            let mut drained = false;
            while let Ok((read_at, key)) = key_rx.try_recv() {
                handle_key_event(
                    &mut app,
                    key,
                    read_at,
                    &mut pending_key_at,
                    &mut key_handled_at,
                    &mut char_streak,
                    &mut last_plain_at,
                );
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
                // 走共享写缓冲：直写 stdout 是一次独立的 ConPTY 往返，
                // 焦点事件连发时会直接叠进输入延迟
                let mut w = writer.clone();
                let _ = crossterm::execute!(w, crossterm::event::EnableMouseCapture);
                drained = true;
                had_input = true;
            }
            if !drained {
                break;
            }
        }
        if !app.running || !dispatch_backend_commands(&mut app, &command_bus) {
            break;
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
        // 有一帧在等（输入被合并到下一帧）：到点必须醒来把它画掉。否则主循环
        // 回到 select 空等，要等下一个 tick（空闲 500ms）才画——表现正是
        // 「第一个字立刻出现，后面的字要等一会儿」。
        // 对标 Codex 的 frame_requester：帧请求带截止时刻，到点唤醒
        let frame_wait = if burst_holding(char_streak, last_plain_at) {
            // 连发 hold 中：到歇流点（距最后一个字符 8ms）醒来，把攒着的
            // 重绘一次出掉——等 16ms 帧距会白等一倍
            Some(BURST_GAP.saturating_sub(last_plain_at.map(|t| t.elapsed()).unwrap_or_default()))
        } else if app.needs_redraw {
            Some(
                last_draw
                    .map(|t| DRAW_MIN_INTERVAL.saturating_sub(t.elapsed()))
                    .unwrap_or_default(),
            )
        } else if app.stream_backlog() {
            // 泵里还有字但未到放字节拍：到下一拍醒来（不靠 needs_redraw 常置
            // 来维持唤醒——那会退化成整条消息期间 60fps 全屏重绘）
            Some(
                crate::app::chat::stream_pacer::PACE_MIN_INTERVAL.saturating_sub(
                    last_pace
                        .map(|t| t.elapsed())
                        .unwrap_or(crate::app::chat::stream_pacer::PACE_MIN_INTERVAL),
                ),
            )
        } else {
            None
        };
        tokio::select! {
            Some((read_at, key)) = key_rx.recv() => {
                handle_key_event(
                    &mut app,
                    key,
                    read_at,
                    &mut pending_key_at,
                    &mut key_handled_at,
                    &mut char_streak,
                    &mut last_plain_at,
                );
                had_input = true;
            }
            Some(mouse) = mouse_rx.recv() => {
                handle_mouse_event(&mut app, mouse); had_input = true;
            }
            Some(text) = paste_rx.recv() => {
                app.handle_paste(&text); had_input = true;
            }
            Some(()) = focus_rx.recv() => {
                let mut w = writer.clone();
                let _ = crossterm::execute!(w, crossterm::event::EnableMouseCapture);
                had_input = true;
            }
            Some(result) = command_bus.result() => {
                app.apply_backend_result(result);
            }
            Some(()) = resize_rx.recv() => { app.needs_redraw = true; }
            _ = tokio::time::sleep(frame_wait.unwrap_or(DRAW_MIN_INTERVAL)), if frame_wait.is_some() => {}
            _ = fast_tick.tick(), if !idle => {}
            _ = idle_tick.tick(), if idle => {}
        }

        // ── Tick ──
        app.poll_agent_events();
        if !app.running {
            break;
        }
        // 帧序号按时间算：调 tick 只影响重绘频率，不影响动画速度
        app.tick_frame = (anim_started.elapsed().as_millis() / SPINNER_FRAME_MS) as u32;
        // 事件 / 输入推进出的命令在这里一次性交给后台总线。发送本身不做 I/O，
        // 主循环不再等待任何 daemon RPC。
        app.maybe_auto_resolve_question();
        app.request_question_answer();
        app.maybe_refresh_task_view();
        if !dispatch_backend_commands(&mut app, &command_bus) {
            break;
        }

        // 流式匀速显形：本帧该放出的字符先进 streaming_text
        if app.pace_stream(std::time::Instant::now()) {
            last_pace = Some(std::time::Instant::now());
        }

        // ── 绘制 ──（输入立即画；动画帧按最小间隔合并）
        //
        // 实测：一帧渲染约 2.3ms（160×50、200 条正文），输入帧含终端 IPC
        // 也在 20–30ms 内。所以「按键即画」不再有帧堆积风险——反倒是把输入
        // 也塞进 16ms 合并窗口，会让每个字多等一个窗口（表现为「第一个字
        // 立刻出现、后面的字慢半拍」）。合并只留给动画帧
        // 字符流还在涌（≥2 个字符、最后一个 8ms 内到、整股 hold 未超 60ms）
        // → 推迟这一帧，流歇下来一次画掉。字符本身已经插入（即到即插），
        // 推迟的只是画面；中文同样参与合并（逐字各画一帧会被终端反压）
        let stream_incoming = burst_holding(char_streak, last_plain_at)
            && burst_hold_since.is_none_or(|t| t.elapsed() < BURST_MAX_HOLD);
        if had_input && stream_incoming {
            app.needs_redraw = true;
            burst_hold_since.get_or_insert(std::time::Instant::now());
        } else if had_input {
            burst_hold_since = None;
            app.needs_redraw = true;
            input_frame = true;
        }
        let frame_due = last_draw.is_none_or(|t| t.elapsed() >= DRAW_MIN_INTERVAL);
        let should_draw =
            (had_input && !stream_incoming) || ((app.needs_redraw || animating) && frame_due);
        if should_draw {
            last_draw = Some(std::time::Instant::now());
            app.needs_redraw = false;
            // 输入帧与动画帧的差别只在「要不要包同步输出块」：输入帧只改输入区
            // 几格，包起来反而要多一次 flush（见下）
            if input_frame {
                input_frame = false;
                // 输入帧只改输入区几格：直接画。不包同步输出块——那要把
                // 一帧拆成「BSU / 帧 / ESU」两次 flush，按键回显因此被推迟到
                // 第二次提交（体感就是「输入有缓冲」）。撕裂风险也只在大面积
                // 重绘的动画帧上才值得防
                terminal.draw(|f| ui::render(f, &mut app))?;
            } else {
                // 动画/状态帧：整帧原子提交防撕裂；不识别这两个私有序列的
                // 老终端会直接忽略（安全）
                let mut w = writer.clone();
                let _ = std::io::Write::write_all(&mut w, b"\x1b[?2026h");
                terminal.draw(|f| ui::render(f, &mut app))?;
                let _ = std::io::Write::write_all(&mut w, b"\x1b[?2026l");
                let _ = std::io::Write::flush(&mut w);
            }

            // 光标在同步更新块之外落位：ratatui 把「显示 + 定位」放在块内
            // （draw 内部），而部分终端的同步输出实现里块内的光标指令不生效——
            // 症状正是「输入框有焦点却看不到光标」。这里拿渲染层记下的同一份
            // 落点在 ESU 之后再落一次（越界钳到屏幕内）
            // 位置没变时连 terminal.size() 都不必查（Windows 上是每次一次
            // 控制台 API 调用，落在按键回显的路径上）
            let pos = app.cursor_pos.map(|(x, y)| {
                if last_cursor == Some((x, y)) {
                    return (x, y);
                }
                match terminal.size() {
                    Ok(size) => (
                        x.min(size.width.saturating_sub(1)),
                        y.min(size.height.saturating_sub(1)),
                    ),
                    Err(_) => (x, y),
                }
            });
            match pos {
                Some((x, y)) => {
                    // 去重：显隐/位置没变就不重复发转义序列（高频按键时
                    // 这些冗余写直接叠进输入延迟）
                    if !cursor_shown {
                        let _ = terminal.show_cursor();
                        cursor_shown = true;
                    }
                    if last_cursor != Some((x, y)) {
                        let _ = terminal.set_cursor_position((x, y));
                        last_cursor = Some((x, y));
                    }
                }
                None => {
                    if cursor_shown {
                        let _ = terminal.hide_cursor();
                        cursor_shown = false;
                    }
                }
            }
            // 光标指令也走同一个写缓冲：这里一次 flush 把整帧 + 光标落点
            // 交给终端（Windows 上就是一次 ConPTY 往返，而不是每次写入一次）
            let _ = std::io::Write::flush(&mut writer.clone());
            // 输入延迟追踪：read → 处理完 → 帧提交（含光标落位）三段耗时，
            // 外加「距上一键到达的间隔」（gap）——输入法一次上屏多个字时，
            // gap 大 = 字是终端/输入法侧一个个送来的（代码无解）；gap 小
            // 而 total 大 = 我们自己慢
            if let Some(trace_path) = &trace_path
                && let Some(read_at) = pending_key_at.take()
            {
                let now = std::time::Instant::now();
                let handle_at = key_handled_at.take().unwrap_or(now);
                let gap = prev_key_read_at
                    .replace(read_at)
                    .map(|prev| (read_at.duration_since(prev)).as_secs_f64() * 1000.0);
                let line = format!(
                    "key: gap {} read->handle {:.1}ms, handle->frame {:.1}ms, total {:.1}ms\n",
                    gap.map(|g| format!("{g:.1}ms"))
                        .unwrap_or_else(|| "  -  ".into()),
                    (handle_at - read_at).as_secs_f64() * 1000.0,
                    (now - handle_at).as_secs_f64() * 1000.0,
                    (now - read_at).as_secs_f64() * 1000.0,
                );
                if let Ok(mut f) = std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(trace_path)
                {
                    let _ = std::io::Write::write_all(&mut f, line.as_bytes());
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
            if let Err(e) = ui::base::selection::osc52_copy(&text) {
                // 失败要留痕（少见且重要）——进主对话流
                app.main.chat.push_entry(crate::app::ChatEntry::SystemInfo {
                    text: format!("复制失败：{e}"),
                });
                app.needs_redraw = true;
            } else {
                // 成功一律给回执（单行也回）——没有回执时用户无从判断
                // 剪贴板到底写没写进去；轻提示不刷主对话流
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

    command_bus.shutdown();
    running.store(false, Ordering::Relaxed);
    // 退出前落盘（会话 id + 命令统计 + 输入历史；Ctrl+R 历史跨启动可用）
    app.save_state();
    // 终端恢复由 TerminalGuard（drop 时）统一执行——正常退出与异常同一份
    Ok(())
}

/// 把 UI 线程刚产生的命令交给后台总线；发送是纯内存操作，不等待 RPC。
fn dispatch_backend_commands(app: &mut App, command_bus: &CommandBus) -> bool {
    for command in app.drain_backend_commands() {
        if command_bus.send(command).is_err() {
            app.main.chat.push_entry(crate::app::ChatEntry::Error {
                text: "后台命令总线已停止".into(),
            });
            app.needs_redraw = true;
            return false;
        }
    }
    true
}

/// 连发 hold 是否生效。绘制前的推迟判定与 select 的到点唤醒共用这一份判据——
/// 两处各写一遍时改一处漏一处，会退化成「合并了但不醒」或「醒了但不合并」
fn burst_holding(streak: usize, last_at: Option<std::time::Instant>) -> bool {
    streak >= 2 && last_at.is_some_and(|t| t.elapsed() < BURST_GAP)
}

/// 重绘合并的连发计数（见 BURST_GAP 的规则块）：纯字符键（无修饰或仅
/// Shift，含中文）计入，且距上一个字符 ≤ BURST_GAP 才算同一股——
/// 正常打字键间隔几十上百毫秒，永远是第 1 个，不触发 hold；粘贴流和
/// 输入法一次上屏（毫秒级间隔）才会累加。其余键清零
/// 不按时间衰减的版本是个 bug：streak 跨按键累积，打字时从第二个字起
/// 每个键都被判成「流还在涌」，各吃一个 16ms 帧周期——间歇性卡顿
fn track_burst(
    key: &crossterm::event::KeyEvent,
    read_at: std::time::Instant,
    char_streak: &mut usize,
    last_plain_at: &mut Option<std::time::Instant>,
) {
    let plain = matches!(key.code, KeyCode::Char(_))
        && (key.modifiers.is_empty() || key.modifiers == KeyModifiers::SHIFT);
    if plain {
        let same_burst = last_plain_at.is_some_and(|t| read_at.duration_since(t) <= BURST_GAP);
        *char_streak = if same_burst { *char_streak + 1 } else { 1 };
        *last_plain_at = Some(read_at);
    } else {
        *char_streak = 0;
        *last_plain_at = None;
    }
}

/// 按键的统一入口（drain 批取与 select 单取两处同一份）：连发计数 → 交给
/// App 处理 → 记追踪时间戳。两处各写一份迟早漂移（track_burst 的调用顺序、
/// 时间戳的记法都可能被改散），收成一个函数
#[allow(clippy::too_many_arguments)]
fn handle_key_event(
    app: &mut App,
    key: crossterm::event::KeyEvent,
    read_at: std::time::Instant,
    pending_key_at: &mut Option<std::time::Instant>,
    key_handled_at: &mut Option<std::time::Instant>,
    char_streak: &mut usize,
    last_plain_at: &mut Option<std::time::Instant>,
) {
    track_burst(&key, read_at, char_streak, last_plain_at);
    app.handle_key(key);
    *pending_key_at = Some(read_at);
    *key_handled_at = Some(std::time::Instant::now());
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
