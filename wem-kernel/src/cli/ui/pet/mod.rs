//! 顶部状态栏（3 行）—— ASCII 猫 + 气泡 + 状态信息
//!
//! 对标 Claude Code 极简：原 7 行宠物栏精简为 3 行（猫 2 行 + 分隔线），
//! 状态信息内联在猫右侧。猫 ASCII 保留（`/\_/\` + `=(eyes)=`），眼睛随 mood。

pub mod sprite;
mod state;

use ratatui::{
    Frame,
    layout::Rect,
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
};

use crate::agent::permission::PermissionMode;
use crate::cli::app::{App, AppPhase, fmt_tokens};
use sprite::PetMood;
use super::theme;

pub use state::PetState;

/// 状态栏高度：猫 2 行 + 分隔线 1 行
const STATUS_BAR_HEIGHT: u16 = 3;

pub fn render(f: &mut Frame, area: Rect, app: &App) {
    if area.height < 3 { return; }

    let mood = app.pet.current_mood(&app.phase);
    let cc = app.pet.color_map();
    let cat_body = Style::default().fg(Color::Rgb(cc.primary.0, cc.primary.1, cc.primary.2));
    let cat_eye = Style::default().fg(Color::Rgb(100, 220, 120));
    let cat_whisker = Style::default().fg(Color::Rgb(cc.secondary.0, cc.secondary.1, cc.secondary.2));
    let (le, re) = eyes(mood, app.tick_frame);

    // 状态信息
    let bubble = bubble_text(app);
    let (ctx_txt, ctx_style) = context_display(app);
    let (git_txt, git_style) = git_display(app);
    let tokens = format!(
        "{}↓ {}↑",
        fmt_tokens(app.total_input_tokens),
        fmt_tokens(app.total_output_tokens)
    );

    // 行 1：猫上 + 气泡 + model + ctx + git
    let mut row1: Vec<Span> = vec![Span::styled("   /\\_/\\", cat_body)];
    row1.push(Span::raw("    "));
    row1.push(Span::styled(bubble, Style::default().fg(theme::SUBTLE)));
    row1.push(Span::raw("  "));
    row1.push(Span::styled(app.model.clone(), Style::default().fg(theme::ACCENT)));
    row1.push(Span::raw("  ctx "));
    row1.push(Span::styled(ctx_txt, ctx_style));
    row1.push(Span::raw("  "));
    row1.push(Span::styled(git_txt, git_style));

    // 行 2：猫下 + tokens + 权限模式
    let mut row2: Vec<Span> = vec![
        Span::styled("= ( ", cat_whisker),
        Span::styled(le, cat_eye),
        Span::styled(".", cat_body),
        Span::styled(re, cat_eye),
        Span::styled(" ) =", cat_whisker),
    ];
    row2.push(Span::raw("    "));
    row2.push(Span::styled(tokens, Style::default().fg(theme::INACTIVE)));
    if app.permission_mode != PermissionMode::Default {
        row2.push(Span::raw("  "));
        match app.permission_mode {
            PermissionMode::AcceptEdits => row2.push(Span::styled(
                "»auto-edits",
                Style::default().fg(theme::WARNING).add_modifier(Modifier::BOLD),
            )),
            PermissionMode::Bypass => row2.push(Span::styled(
                "»bypass",
                Style::default().fg(theme::ERROR).add_modifier(Modifier::BOLD),
            )),
            PermissionMode::Plan => row2.push(Span::styled(
                "»plan",
                Style::default().fg(theme::ACCENT).add_modifier(Modifier::BOLD),
            )),
            PermissionMode::Default => {}
        }
    }

    f.render_widget(
        Paragraph::new(Line::from(row1)),
        Rect { x: area.x, y: area.y, width: area.width, height: 1 },
    );
    f.render_widget(
        Paragraph::new(Line::from(row2)),
        Rect { x: area.x, y: area.y + 1, width: area.width, height: 1 },
    );
    f.render_widget(
        Paragraph::new(Line::from(Span::styled(
            "─".repeat(area.width as usize),
            Style::default().fg(theme::BORDER),
        ))),
        Rect { x: area.x, y: area.y + 2, width: area.width, height: 1 },
    );
}

// ─── 猫眼睛（随 mood）─────────────────────────────────────────

fn eyes(mood: PetMood, tick: u32) -> (String, String) {
    match mood {
        PetMood::Idle => {
            if tick % 20 < 17 { ("o".into(), "o".into()) } else { ("-".into(), "-".into()) }
        }
        PetMood::Happy => ("^".into(), "^".into()),
        PetMood::Curious => ("O".into(), "O".into()),
        PetMood::Focused => {
            if tick % 16 < 12 { ("-".into(), "-".into()) } else { ("o".into(), "o".into()) }
        }
        PetMood::Alert => ("O".into(), "O".into()),
        PetMood::Scared => (">".into(), "<".into()),
        PetMood::Sleepy => ("-".into(), "-".into()),
    }
}

// ─── 气泡文字（精简，体现 pet 状态）──────────────────────────

fn bubble_text(app: &App) -> String {
    if let Some(text) = app.pet.activity_text() {
        return format!(" {} ", text);
    }
    if app.pet.current_mood(&app.phase) == PetMood::Sleepy {
        return " zzz… ".into();
    }
    match &app.phase {
        AppPhase::Idle => " meow~ ".into(),
        AppPhase::Thinking => format!(" {} hmm… ", spinner(app.tick_frame)),
        AppPhase::Streaming => format!(" {} responding… ", spinner(app.tick_frame)),
        AppPhase::ExecutingTools => format!(" {} tools… ", spinner(app.tick_frame)),
        AppPhase::WaitingPermission => " meow? ".into(),
        AppPhase::PickingSession => " resume? ".into(),
    }
}

fn spinner(frame: u32) -> &'static str {
    const FRAMES: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
    FRAMES[frame as usize % FRAMES.len()]
}

// ─── 状态值显示 ──────────────────────────────────────────────

fn context_display(app: &App) -> (String, Style) {
    if app.context_max == 0 {
        return ("—".into(), Style::default().fg(theme::INACTIVE));
    }
    let pct = app.context_used * 100 / app.context_max;
    let style = if pct >= 80 {
        Style::default().fg(theme::WARNING)
    } else {
        Style::default().fg(theme::TEXT)
    };
    (format!("{}%", pct), style)
}

fn git_display(app: &App) -> (String, Style) {
    match &app.git_branch {
        Some(b) => {
            let txt = if app.git_dirty > 0 {
                format!("{} ✱{}", b, app.git_dirty)
            } else {
                b.clone()
            };
            let style = if app.git_dirty > 0 {
                Style::default().fg(theme::WARNING)
            } else {
                Style::default().fg(theme::TEXT)
            };
            (txt, style)
        }
        None => ("—".into(), Style::default().fg(theme::INACTIVE)),
    }
}

pub fn bar_height() -> u16 {
    STATUS_BAR_HEIGHT
}
