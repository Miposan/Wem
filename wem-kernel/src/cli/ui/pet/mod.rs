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

use crate::agent::permission::PermissionMode;
use crate::cli::app::{App, AppPhase, fmt_tokens};
use sprite::{CatColorMap, PetMood};

use super::theme;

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
        Style::default().fg(theme::SUBTLE),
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

    let border = Style::default().fg(theme::BRAND);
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
            3 => {
                spans.clear();
                spans.extend(build_dashboard(app));
            }
            _ => {}
        }

        lines.push(Line::from(spans));
    }

    f.render_widget(Paragraph::new(lines), area);
}

// ─── 右列：STATUS 面板（model / context / tokens / git） ───────

fn render_right(f: &mut Frame, area: Rect, app: &App) {
    let gray = Style::default().fg(theme::INACTIVE);
    let white = Style::default().fg(theme::TEXT);
    let cyan = Style::default().fg(theme::ACCENT);
    let yellow = Style::default().fg(theme::WARNING);

    // ── 构建状态行 (label, value, value_style) ──
    let pct = if app.context_max > 0 {
        app.context_used * 100 / app.context_max
    } else {
        0
    };
    let ctx_val = if app.context_max > 0 {
        format!("{} / {}  {}%", fmt_tokens(app.context_used as u64), fmt_tokens(app.context_max as u64), pct)
    } else {
        "—".into()
    };
    let ctx_style = if pct >= 80 { yellow } else { white };

    let git_val = match &app.git_branch {
        Some(b) => {
            if app.git_dirty > 0 {
                format!("{} ✱{}", b, app.git_dirty)
            } else {
                b.clone()
            }
        }
        None => "—".into(),
    };
    let git_style = if app.git_dirty > 0 { yellow } else { white };

    let rows: Vec<(&str, String, Style)> = vec![
        ("model", app.model.clone(), cyan),
        ("context", ctx_val, ctx_style),
        ("tokens", format!("{}↓ {}↑", fmt_tokens(app.total_input_tokens), fmt_tokens(app.total_output_tokens)), gray),
        ("git", git_val, git_style),
    ];

    // 面板内宽：取最长内容行与标题的较大值，不超过区域宽度
    let label_w = rows.iter().map(|(l, _, _)| l.len()).max().unwrap_or(0);
    let max_content = rows.iter()
        .map(|(l, v, _)| 1 + l.len() + 2 + v.chars().count())
        .max()
        .unwrap_or(0);
    let title = " STATUS ";
    let inner_w = max_content.max(title.len()).min((area.width as usize).saturating_sub(2));

    let mut lines: Vec<Line<'static>> = Vec::new();
    lines.push(Line::from(vec![
        Span::styled(format!("┌{:─^width$}┐", title, width = inner_w), gray),
    ]));

    for (label, value, val_style) in &rows {
        let mut spans = vec![Span::styled("│", gray)];
        spans.push(Span::styled(format!(" {:<width$}  ", label, width = label_w), gray));
        spans.push(Span::styled(value.clone(), *val_style));
        let used = 1 + 1 + label_w + 2 + value.chars().count();
        if used < inner_w {
            spans.push(Span::raw(" ".repeat(inner_w - used)));
        }
        spans.push(Span::styled("│", gray));
        lines.push(Line::from(spans));
    }

    while lines.len() < CONTENT_H as usize - 1 {
        lines.push(Line::from(vec![
            Span::styled(format!("│{}", " ".repeat(inner_w)), gray),
            Span::styled("│", gray),
        ]));
    }
    lines.push(Line::from(Span::styled(
        format!("└{}┘", "─".repeat(inner_w)),
        gray,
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
        AppPhase::PickingSession => " resume? ".into(),
    }
}

// ─── 猫咪字符画 ────────────────────────────────────────────

fn build_cat(mood: PetMood, tick: u32, colors: &CatColorMap) -> Vec<Line<'static>> {
    let body = Style::default().fg(Color::Rgb(colors.primary.0, colors.primary.1, colors.primary.2));
    let eye = Style::default().fg(Color::Rgb(100, 220, 120));
    let whisker = Style::default().fg(Color::Rgb(colors.secondary.0, colors.secondary.1, colors.secondary.2));

    let (le, re) = eyes(mood, tick);
    let extra = mood_extra(mood, tick);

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

fn mood_extra(mood: PetMood, _tick: u32) -> String {
    match mood {
        PetMood::Alert => " !".into(),
        _ => String::new(),
    }
}

// ─── 仪表盘（单行紧凑）──────────────────────────────────────

fn build_dashboard(app: &App) -> Vec<Span<'static>> {
    let mut spans: Vec<Span<'static>> = Vec::new();

    // 权限模式标记（非 default 时在猫下方警示，与输入框提示符呼应）
    match app.permission_mode {
        PermissionMode::Bypass => {
            spans.push(Span::raw(" "));
            spans.push(Span::styled(" ⏵⏵⏵ bypass ", Style::default().fg(theme::ERROR).bg(theme::BORDER)));
        }
        PermissionMode::AcceptEdits => {
            spans.push(Span::raw(" "));
            spans.push(Span::styled(" ⏵⏵ auto-edits ", Style::default().fg(theme::WARNING).bg(theme::BORDER)));
        }
        PermissionMode::Default => {}
    }

    // 循环进度（执行时）
    if app.max_steps > 0 && app.phase != AppPhase::Idle {
        spans.push(Span::raw(" "));
        spans.push(Span::styled(" step ", Style::default().fg(theme::TEXT).bg(theme::BORDER)));
        spans.push(Span::styled(
            format!(" {}/{} ", app.step + 1, app.max_steps),
            Style::default().fg(theme::SUBTLE),
        ));
    }

    spans
}

pub fn bar_height() -> u16 {
    PET_BAR_HEIGHT
}
