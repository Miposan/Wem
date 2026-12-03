//! 观察视图 — 子 agent 对话流 / 后台任务输出的主区渲染
//!
//! 子 agent 视图与主对话同构：完整对话状态（ChatState + ScrollState）走
//! 同一渲染管线（ui::chat::render_view）——工具卡、markdown、折叠一视
//! 同仁。后台任务输出是进程文本（不是对话），保持纯文本流 + tail 刷新。
//! 两者的骨架（标题行 / 内容区 / 空态提示）共用同一份。

use ratatui::{
    Frame,
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
};

use crate::app::render_cache::{CacheKey, Layout};
use crate::app::{App, ObserveTarget};
use crate::ui::base::layout::wrap_line;
use crate::ui::base::text::{spinner_char, strip_ansi, truncate_width};
use crate::ui::base::theme;

pub fn render(f: &mut Frame, area: Rect, app: &mut App) {
    if area.height == 0 {
        return;
    }
    let running = app.units.observed_running();
    let tick = app.tick_frame;
    match app.units.observe.clone() {
        ObserveTarget::Sub(id) => render_sub(f, area, app, &id, running, tick),
        ObserveTarget::Task(id) => render_task(f, area, app, &id, running, tick),
        ObserveTarget::Main => {}
    }
}

/// 观察视图的公共骨架：标题行 + 内容区 + 空态提示（子 agent 与任务同构，
/// 只有正文渲染不同——不抽出来的话两段各复制一份）
fn observe_frame(
    f: &mut Frame,
    area: Rect,
    title: &str,
    running: bool,
    tick: u32,
    has_content: bool,
    body: impl FnOnce(&mut Frame, Rect),
) {
    render_title(f, Rect { height: 1, ..area }, title, running, tick);
    let content = Rect {
        y: area.y + 1,
        height: area.height.saturating_sub(1),
        ..area
    };
    if content.height == 0 {
        return;
    }
    if !has_content {
        let hint = if running {
            format!("（等待输出 {}）", spinner_char(tick))
        } else {
            "（暂无输出）".to_string()
        };
        f.render_widget(
            Paragraph::new(Line::from(Span::styled(
                hint,
                Style::default().fg(theme::subtle()),
            ))),
            content,
        );
        return;
    }
    body(f, content);
}

/// 标题行（子 agent / 任务共用）：类型 + 摘要 + 活动指示。
/// 快捷键提示由观察视图标题给出（同屏不重复）
fn render_title(f: &mut Frame, area: Rect, title: &str, running: bool, tick: u32) {
    let mut header: Vec<Span> = vec![Span::styled(
        format!("─ {title}"),
        Style::default()
            .fg(theme::accent())
            .add_modifier(Modifier::BOLD),
    )];
    if running {
        header.push(Span::styled(
            // 去掉尾随空格：spinner 与收尾 ─ 之间保持单空格（原先是两个）
            format!(" {}", spinner_char(tick)),
            Style::default().fg(theme::accent()),
        ));
    }
    header.push(Span::styled(" ─", Style::default().fg(theme::subtle())));
    f.render_widget(Paragraph::new(Line::from(header)), area);
}

/// 子 agent 视图：与主对话同款渲染（工具卡 / markdown / 折叠）
fn render_sub(f: &mut Frame, area: Rect, app: &mut App, id: &str, running: bool, tick: u32) {
    // 标题带派发摘要（比裸 id 有信息量；摘要取自名册）
    let summary = app
        .units
        .roster
        .as_ref()
        .and_then(|r| r.sub_agents.iter().find(|e| e.id == id))
        // 有名用名字（稳定身份，与单元条 / header 芯片同规则），无名回退摘要
        .map(|e| {
            let label: &str = if e.name.is_empty() {
                &e.summary
            } else {
                &e.name
            };
            truncate_width(label, 60)
        })
        .unwrap_or_else(|| id.to_string());
    let has_content = app
        .units
        .views
        .get(id)
        .is_some_and(|v| v.chat.has_content());
    observe_frame(
        f,
        area,
        &format!("🧩 {summary}"),
        running,
        tick,
        has_content,
        |f, content| {
            if let Some(view) = app.units.views.get_mut(id) {
                crate::ui::chat::render_view(f, view, tick, content);
            }
        },
    );
}

/// 任务视图：进程输出纯文本流（剥 ANSI；runtime 侧 tail 式续读），
/// 按当前任务的 ScrollState 取窗口（offset = 首行行号；auto_follow = 贴底）
fn render_task(f: &mut Frame, area: Rect, app: &mut App, id: &str, running: bool, tick: u32) {
    // 标题：命令摘要 + 结束状态（运行中由 spinner 表达，不重复状态词）
    let entry = app
        .units
        .roster
        .as_ref()
        .and_then(|r| r.tasks.iter().find(|e| e.id == id));
    let summary = entry
        .map(|e| truncate_width(&e.summary, 60))
        .unwrap_or_else(|| id.to_string());
    let title = if running {
        format!("💻 {summary}")
    } else {
        match entry {
            // 状态词说中文（与条上的 ✓/✗/⊘、观察标题同一套）；
            // 退出码这类括号信息原样保留
            Some(e) => {
                let word = crate::ui::shell::units::status_word(&e.status);
                let word = if word.is_empty() {
                    e.status.as_str()
                } else {
                    word
                };
                format!(
                    "💻 {summary} · {word}{}",
                    crate::ui::shell::units::status_detail(&e.status)
                )
            }
            None => format!("💻 {summary}"),
        }
    };
    // 视觉行缓存：内容版本或宽度变了才重建（帧级渲染绝大多数命中——剥 ANSI
    // 与 wrap 都是 O(n)，不能每帧跑）。与对话块共用同一套键，键里带主题名：
    // 换主题后颜色不会停在旧主题上
    let key = CacheKey::whole(
        Layout {
            width: area.width as usize,
            theme: theme::current_name_static(),
        },
        app.units.task_rev(),
    );
    if !app.units.task_cache.matches(&key) {
        let text = strip_ansi(&app.units.task_text);
        let mut visual: Vec<Line> = Vec::new();
        if !text.trim().is_empty() {
            for l in text.split('\n') {
                visual.extend(wrap_line(&Line::from(l.to_string()), area.width as usize));
            }
        }
        app.units.task_cache.set(key, visual);
    }
    let has_content = !app.units.task_cache.is_empty();
    observe_frame(f, area, &title, running, tick, has_content, |f, content| {
        let visual = app.units.task_cache.visual();
        let h = content.height as usize;
        let total = visual.len();
        let max_scroll = total.saturating_sub(h);
        // 与对话视图同一套：贴底跟随 / 手动滚动的钳制只有这一处
        let state = app.units.task_scrolls.entry(id.to_string()).or_default();
        if !state.auto_follow && max_scroll > 0 && state.offset >= max_scroll {
            state.auto_follow = true;
        }
        let offset = if state.auto_follow {
            max_scroll
        } else {
            state.offset.min(max_scroll)
        };
        state.offset = offset;
        // 回写内容区：拖选据此把终端 cell 映射成绝对视觉行（与对话视图
        // 的 scroll.chat_area 同义；任务视图的选区是最想复制的东西）
        state.chat_area = content;
        let end = (offset + h).min(total);
        f.render_widget(Paragraph::new(visual[offset..end].to_vec()), content);
    });
}
