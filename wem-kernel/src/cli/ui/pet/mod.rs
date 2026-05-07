//! PetCat — 终端宠物猫（极简 ASCII）
//!
//! 顶部宠物栏布局：
//! ┌──────────────────────┬──────────────────┐
//! │  cat  bubble         │  WORKSPACE       │
//! │  ───────────────     │  ◉ soul  ◉ user  │
//! │  dashboard           │  ◉ daily  ◉ lt   │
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

use crate::cli::app::App;
use crate::cli::app::AppPhase;
use sprite::{CatColorMap, PetMood};

pub use state::PetState;

const PET_BAR_HEIGHT: u16 = 7;
const CONTENT_H: u16 = 6;
const LEFT_W: u16 = 38;
const CAT_COL: usize = 14;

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
    let bw = bubble.chars().count();
    let dash = "─".repeat(bw);

    let mut lines: Vec<Line<'static>> = Vec::new();

    for row in 0..CONTENT_H as usize {
        let mut spans: Vec<Span<'static>> = Vec::new();

        if row < cat_lines.len() {
            let cat_display_w = cat_lines[row].spans.iter()
                .map(|s| s.content.chars().count())
                .sum::<usize>();
            spans.extend(cat_lines[row].spans.iter().cloned());
            if cat_display_w < CAT_COL {
                spans.push(Span::raw(" ".repeat(CAT_COL - cat_display_w)));
            }
        } else {
            spans.push(Span::raw(" ".repeat(CAT_COL)));
        }

        match row {
            0 => spans.push(Span::styled(format!("╭{}╮", dash), border)),
            1 => {
                spans.push(Span::styled("│", border));
                spans.push(Span::styled(bubble.clone(), border));
                spans.push(Span::styled("│", border));
            }
            2 => spans.push(Span::styled(format!("╰{}╯", dash), border)),
            3 => {}
            4 => {
                spans.clear();
                spans.push(Span::styled(
                    "─".repeat(area.width as usize),
                    Style::default().fg(Color::DarkGray),
                ));
            }
            5 => {
                spans.clear();
                spans.extend(build_dashboard(app));
            }
            _ => {}
        }

        lines.push(Line::from(spans));
    }

    f.render_widget(Paragraph::new(lines), area);
}

// ─── 右列：Workspace 面板 ──────────────────────────────────────

fn render_right(f: &mut Frame, area: Rect, app: &App) {
    let mut lines: Vec<Line<'static>> = Vec::new();

    let title = " WORKSPACE ";
    let max_w = area.width.saturating_sub(2) as usize;
    let title_displayed = if title.len() > max_w {
        title[..title.floor_char_boundary(max_w)].to_string()
    } else {
        title.to_string()
    };
    let inner_w = title_displayed.len();

    lines.push(Line::from(vec![
        Span::styled(
            format!("┌{:─^width$}┐", title_displayed, width = inner_w),
            Style::default().fg(Color::DarkGray),
        ),
    ]));

    // Workspace 文档状态
    let today = chrono::Local::now().format("%Y-%m-%d").to_string();
    let today_path = format!("wem/daily/{}", today);
    let items: &[(&str, &str)] = &[
        ("soul", "wem/soul"),
        ("user", "wem/user"),
        ("agents", "wem/agents"),
        ("longterm", "wem/longterm/global"),
    ];

    let db = app.runtime.db();

    // 固定条目
    for (label, path) in items {
        let has_content = db.map_or(false, |db| {
            crate::block_system::service::document::read_doc_markdown(db, path)
                .map(|c| !c.trim().is_empty())
                .unwrap_or(false)
        });

        let (mark, color) = if has_content {
            ("◉", Color::Green)
        } else {
            ("○", Color::DarkGray)
        };

        let mut spans = vec![
            Span::styled("│ ", Style::default().fg(Color::DarkGray)),
            Span::styled(format!("{} ", mark), Style::default().fg(color)),
            Span::styled(label.to_string(), Style::default().fg(Color::White)),
        ];

        let used = 2 + mark.len() + 1 + label.len();
        if used < inner_w {
            spans.push(Span::styled(" ".repeat(inner_w - used), Style::default().fg(Color::DarkGray)));
        }
        spans.push(Span::styled("│", Style::default().fg(Color::DarkGray)));

        lines.push(Line::from(spans));
    }

    // daily note（today_path 是 String，单独处理）
    {
        let has_content = db.map_or(false, |db| {
            crate::block_system::service::document::read_doc_markdown(db, &today_path)
                .map(|c| !c.trim().is_empty())
                .unwrap_or(false)
        });
        let (mark, color) = if has_content { ("◉", Color::Green) } else { ("○", Color::DarkGray) };
        let label = "daily";
        let mut spans = vec![
            Span::styled("│ ", Style::default().fg(Color::DarkGray)),
            Span::styled(format!("{} ", mark), Style::default().fg(color)),
            Span::styled(label.to_string(), Style::default().fg(Color::White)),
        ];
        let used = 2 + mark.len() + 1 + label.len();
        if used < inner_w {
            spans.push(Span::styled(" ".repeat(inner_w - used), Style::default().fg(Color::DarkGray)));
        }
        spans.push(Span::styled("│", Style::default().fg(Color::DarkGray)));
        lines.push(Line::from(spans));
    }

    while lines.len() < CONTENT_H as usize - 1 {
        lines.push(Line::from(vec![
            Span::styled(format!("│{}", " ".repeat(inner_w)), Style::default().fg(Color::DarkGray)),
            Span::styled("│", Style::default().fg(Color::DarkGray)),
        ]));
    }

    lines.push(Line::from(Span::styled(
        format!("└{}┘", "─".repeat(inner_w)),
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
    if let Some(text) = app.pet.activity_text() {
        return text.to_string();
    }

    if app.pet.current_mood(&app.phase) == PetMood::Sleepy {
        return " zzz... ".into();
    }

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

fn mood_extra(mood: PetMood, _tick: u32) -> String {
    match mood {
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
