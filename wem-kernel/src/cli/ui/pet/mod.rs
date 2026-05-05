//! PetCat — 终端宠物猫（极简 ASCII）
//!
//! 顶部宠物栏布局：
//! ┌──────────────────────┬──────────────────┐
//! │  cat  bubble         │  TASK list       │
//! │  ───────────────     │  ● task 1        │
//! │  dashboard           │  ● task 2        │
//! └──────────────────────┴──────────────────┘

pub mod sprite;
mod state;

use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Color, Style},
    text::{Line, Span},
    widgets::Paragraph,
};

use crate::cli::app::{App, AppPhase};
use crate::agent::task_context::ContextLoader;
use crate::agent::tools::todo_ops::{TodoItem, TodoStatus};
use sprite::{CatColorMap, PetMood};

pub use state::PetState;

const PET_BAR_HEIGHT: u16 = 7;
const CONTENT_H: u16 = 6; // cat(4) + sep(1) + dash(1)
const LEFT_W: u16 = 38;

// ─── 渲染 ──────────────────────────────────────────────────

pub fn render(f: &mut Frame, area: Rect, app: &App) {
    if area.width < 20 || area.height < CONTENT_H + 1 { return; }

    let content = Rect { x: area.x, y: area.y, width: area.width, height: CONTENT_H };
    let [left, right] = Layout::horizontal([
        Constraint::Max(LEFT_W),
        Constraint::Min(0),
    ]).spacing(1).areas(content);

    render_left(f, left, app);
    render_right(f, right, app);

    // 底部分隔线
    let sep = Line::from(Span::styled(
        "─".repeat(area.width as usize),
        Style::default().fg(Color::DarkGray),
    ));
    f.render_widget(Paragraph::new(sep), Rect {
        x: area.x, y: area.y + CONTENT_H, width: area.width, height: 1,
    });
}

// ─── 左列：猫 + 气泡 + 仪表盘 ──────────────────────────────

fn render_left(f: &mut Frame, area: Rect, app: &App) {
    let mood = app.pet.current_mood(&app.phase);
    let cat_lines = build_cat(mood, app.tick_frame, app.pet.color_map());
    let bubble = bubble_text(app);

    let border = Style::default().fg(Color::Cyan);

    // Row 0: cat ears + bubble top
    // Row 1: cat face + bubble mid
    // Row 2: cat body + bubble bottom
    // Row 3: separator
    // Row 4: dashboard

    let dash = "─".repeat(bubble.len());

    let mut lines: Vec<Line<'static>> = Vec::new();

    for row in 0..CONTENT_H as usize {
        let mut spans: Vec<Span<'static>> = Vec::new();

        // Row 0-3: cat lines
        if row < cat_lines.len() {
            spans.extend(cat_lines[row].spans.iter().cloned());
        }

        // Bubble next to cat on rows 0-2
        match row {
            0 => {
                if !spans.is_empty() { spans.push(Span::raw(" ")); }
                spans.push(Span::styled(format!("╭{}╮", dash), border));
            }
            1 => {
                if !spans.is_empty() { spans.push(Span::raw(" ")); }
                spans.push(Span::styled("│", border));
                spans.push(Span::styled(bubble.clone(), border));
                spans.push(Span::styled("│", border));
            }
            2 => {
                if !spans.is_empty() { spans.push(Span::raw(" ")); }
                spans.push(Span::styled(format!("╰{}╯", dash), border));
            }
            3 => {} // cat paws, no bubble
            4 => {
                // 分隔线（仪表盘上方）
                spans.push(Span::styled(
                    "─".repeat(area.width as usize),
                    Style::default().fg(Color::DarkGray),
                ));
            }
            5 => {
                // 仪表盘
                let dash_spans = build_dashboard(app);
                spans.extend(dash_spans);
            }
            _ => {}
        }

        lines.push(Line::from(spans));
    }

    f.render_widget(Paragraph::new(lines), area);
}

// ─── 右列：Free 模式显示 Tasks，Task 模式显示 Todos ───────

fn render_right(f: &mut Frame, area: Rect, app: &App) {
    if app.active_task_id.is_some() {
        render_todos(f, area, app);
    } else {
        render_tasks(f, area, app);
    }
}

/// Free 模式：显示 block_system 中的 Tasks
fn render_tasks(f: &mut Frame, area: Rect, app: &App) {
    let tasks: Vec<crate::agent::task_context::TaskSummary> = app.runtime.db()
        .and_then(|db| ContextLoader::list_tasks(db).ok())
        .unwrap_or_default();

    let mut lines: Vec<Line<'static>> = Vec::new();

    let title = if tasks.is_empty() {
        " TASKS ".to_string()
    } else {
        format!(" TASKS ({}) ", tasks.len())
    };

    lines.push(Line::from(vec![
        Span::styled(
            format!("┌{:─^width$}┐", title, width = title.len()),
            Style::default().fg(Color::DarkGray),
        ),
    ]));

    let visible = CONTENT_H as usize - 2;
    let start = if tasks.len() > visible {
        tasks.len() - visible
    } else {
        0
    };

    for task in tasks.iter().skip(start).take(visible) {
        let text = if task.title.len() > area.width as usize - 6 {
            format!("{}…", &task.title[..task.title.floor_char_boundary(area.width as usize - 6)])
        } else {
            task.title.clone()
        };
        lines.push(Line::from(vec![
            Span::styled("│ ", Style::default().fg(Color::DarkGray)),
            Span::styled("● ", Style::default().fg(Color::Cyan)),
            Span::styled(text, Style::default().fg(Color::White)),
        ]));
    }

    while lines.len() < CONTENT_H as usize - 1 {
        lines.push(Line::from(Span::styled("│", Style::default().fg(Color::DarkGray))));
    }

    lines.push(Line::from(Span::styled(
        format!("└{}┘", "─".repeat(title.len().max(6))),
        Style::default().fg(Color::DarkGray),
    )));

    f.render_widget(Paragraph::new(lines), area);
}

/// Task 模式：显示当前 task 的 Todo 步骤
fn render_todos(f: &mut Frame, area: Rect, app: &App) {
    let store = app.todo_store.lock().unwrap();
    let todos: Vec<TodoItem> = store
        .get(&app.session_id)
        .cloned()
        .unwrap_or_default();
    drop(store);

    let mut lines: Vec<Line<'static>> = Vec::new();

    let title = if todos.is_empty() {
        " TODO ".to_string()
    } else {
        let done = todos.iter().filter(|t| matches!(t.status, TodoStatus::Completed)).count();
        format!(" TODO ({}/{}) ", done, todos.len())
    };

    lines.push(Line::from(vec![
        Span::styled(
            format!("┌{:─^width$}┐", title, width = title.len()),
            Style::default().fg(Color::DarkGray),
        ),
    ]));

    let visible = CONTENT_H as usize - 2;
    let start = if todos.len() > visible {
        todos.len() - visible
    } else {
        0
    };

    for item in todos.iter().skip(start).take(visible) {
        let (mark, color) = match item.status {
            TodoStatus::Pending => ("☐", Color::DarkGray),
            TodoStatus::InProgress => ("►", Color::Yellow),
            TodoStatus::Completed => ("☑", Color::Green),
        };
        let text = if item.text.len() > area.width as usize - 8 {
            format!("{}…", &item.text[..item.text.floor_char_boundary(area.width as usize - 8)])
        } else {
            item.text.clone()
        };
        lines.push(Line::from(vec![
            Span::styled("│ ", Style::default().fg(Color::DarkGray)),
            Span::styled(format!("{} ", mark), Style::default().fg(color)),
            Span::styled(text, Style::default().fg(Color::White)),
        ]));
    }

    while lines.len() < CONTENT_H as usize - 1 {
        lines.push(Line::from(Span::styled("│", Style::default().fg(Color::DarkGray))));
    }

    lines.push(Line::from(Span::styled(
        format!("└{}┘", "─".repeat(title.len().max(6))),
        Style::default().fg(Color::DarkGray),
    )));

    f.render_widget(Paragraph::new(lines), area);
}

// ─── 气泡文字 ──────────────────────────────────────────────

fn spinner(frame: u32) -> &'static str {
    const FRAMES: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
    FRAMES[frame as usize % FRAMES.len()]
}

fn bubble_text(app: &App) -> String {
    // 互动优先（被摸、喂食、惊吓）
    if let Some(text) = app.pet.activity_text() {
        return text.to_string();
    }

    // 睡眠
    if app.pet.current_mood(&app.phase) == PetMood::Sleepy {
        return " zzz... ".into();
    }

    // 按阶段生成状态文本
    match &app.phase {
        AppPhase::Idle => {
            let phrases = [" meow~ ", " ... ", " grooming~ "];
            let idx = (app.tick_frame / 120) as usize % phrases.len();
            phrases[idx].to_string()
        }
        AppPhase::Thinking => format!(" {} hmm... ", spinner(app.tick_frame)),
        AppPhase::Streaming => format!(" {} responding... ", spinner(app.tick_frame)),
        AppPhase::ExecutingTools => format!(" {} tools... ", spinner(app.tick_frame)),
        AppPhase::WaitingPermission => " meow? ".into(),
    }
}

// ─── 猫咪字符画 ────────────────────────────────────────────
//
//     /\_/\
//  = ( o.o ) =
//     / | \   ~

fn build_cat(mood: PetMood, tick: u32, colors: &CatColorMap) -> Vec<Line<'static>> {
    let body = Style::default().fg(Color::Rgb(colors.primary.0, colors.primary.1, colors.primary.2));
    let eye = Style::default().fg(Color::Rgb(100, 220, 120));
    let whisker = Style::default().fg(Color::Rgb(colors.secondary.0, colors.secondary.1, colors.secondary.2));

    let (le, re) = eyes(mood, tick);
    let extra = mood_extra(mood, tick);
    let tail = tail_pos(tick);

    vec![
        Line::from(vec![
            Span::styled("   /\\_/\\", body),
        ]),
        Line::from(vec![
            Span::styled("= ( ", whisker),
            Span::styled(le, eye),
            Span::styled(".", body),
            Span::styled(re, eye),
            Span::styled(" ) =", whisker),
            Span::raw(extra),
        ]),
        Line::from(vec![
            Span::styled("   / | \\ ", body),
            Span::styled(tail, body),
        ]),
        Line::from(vec![
            Span::styled("  (_/ \\_)", body),
        ]),
    ]
}

fn eyes(mood: PetMood, tick: u32) -> (String, String) {
    match mood {
        PetMood::Idle => {
            if tick % 20 < 17 { ("o".into(), "o".into()) }
            else { ("-".into(), "-".into()) }
        }
        PetMood::Happy => ("^".into(), "^".into()),
        PetMood::Curious => ("O".into(), "O".into()),
        PetMood::Focused => {
            if tick % 16 < 12 { ("-".into(), "-".into()) }
            else { ("o".into(), "o".into()) }
        }
        PetMood::Alert => ("O".into(), "O".into()),
        PetMood::Scared => (">".into(), "<".into()),
        PetMood::Sleepy => ("-".into(), "-".into()),
    }
}

fn tail_pos(tick: u32) -> String {
    match tick % 8 {
        0..=1 => " ~".into(),
        2..=3 => "~".into(),
        4..=5 => "  ~".into(),
        _ => " ~".into(),
    }
}

fn mood_extra(mood: PetMood, tick: u32) -> String {
    match mood {
        PetMood::Sleepy => {
            if tick % 30 < 15 { " zzz".into() } else { "  z".into() }
        }
        PetMood::Alert => " !".into(),
        _ => String::new(),
    }
}

// ─── 仪表盘（单行紧凑）──────────────────────────────────────

fn build_dashboard(app: &App) -> Vec<Span<'static>> {
    let mut spans: Vec<Span<'static>> = Vec::new();

    spans.push(Span::styled(" model ", Style::default().fg(Color::White).bg(Color::DarkGray)));
    spans.push(Span::styled(format!(" {} ", app.model), Style::default().fg(Color::Cyan)));

    if app.total_input_tokens > 0 || app.total_output_tokens > 0 {
        spans.push(Span::raw(" "));
        spans.push(Span::styled(" tokens ", Style::default().fg(Color::White).bg(Color::DarkGray)));
        spans.push(Span::styled(
            format!(" {}↓ {}↑ ", app.total_input_tokens, app.total_output_tokens),
            Style::default().fg(Color::DarkGray),
        ));
    }

    if app.max_steps > 0 && app.phase != AppPhase::Idle {
        spans.push(Span::raw(" "));
        spans.push(Span::styled(" step ", Style::default().fg(Color::White).bg(Color::DarkGray)));
        spans.push(Span::styled(
            format!(" {}/{} ", app.step + 1, app.max_steps),
            Style::default().fg(Color::DarkGray),
        ));
    }

    spans
}

pub fn bar_height() -> u16 {
    PET_BAR_HEIGHT
}
