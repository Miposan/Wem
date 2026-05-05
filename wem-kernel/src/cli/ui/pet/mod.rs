//! PetCat — 终端宠物猫（极简 ASCII）
//!
//! 顶部宠物栏：左侧猫咪（耳朵 + 胡须脸 + 小身体）+ 常驻气泡，右侧仪表盘。
//! 气泡随状态变化：idle 闲聊、thinking/responding 显示 spinner + 状态词。
//! 表情通过眼睛字符驱动，有眨眼和尾巴动画。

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
use sprite::{CatColorMap, PetMood};

pub use state::PetState;

const PET_BAR_HEIGHT: u16 = 5;
const CAT_W: u16 = 12;
const CONTENT_H: u16 = 4;

// 气泡区最大宽度（含边框 ╭──╮），仪表盘区起始位置固定
const BUBBLE_MAX_W: u16 = 21;

// ─── 渲染 ──────────────────────────────────────────────────

pub fn render(f: &mut Frame, area: Rect, app: &App) {
    let mood = app.pet.current_mood(&app.phase);
    let cat_lines = build_cat(mood, app.tick_frame, app.pet.color_map());

    let cat_rect = Rect {
        x: area.x,
        y: area.y,
        width: CAT_W.min(area.width),
        height: cat_lines.len() as u16,
    };
    f.render_widget(Paragraph::new(cat_lines), cat_rect);

    // ── 右侧区域：气泡区（固定宽） | 仪表盘区（自适应） ──
    let right_rect = Rect {
        x: area.x + CAT_W + 1,
        y: area.y,
        width: area.width.saturating_sub(CAT_W + 1),
        height: CONTENT_H,
    };
    let [bubble_area, dash_area] = Layout::horizontal([
        Constraint::Max(BUBBLE_MAX_W),
        Constraint::Min(0),
    ]).spacing(2).areas(right_rect);

    // 气泡
    let bubble = bubble_text(app);
    let border = Style::default().fg(Color::Cyan);
    let dash = "─".repeat(bubble.len());
    let bubble_lines = vec![
        Line::from(Span::styled(format!("╭{}╮", dash), border)),
        Line::from(vec![
            Span::styled("│", border),
            Span::styled(bubble, border),
            Span::styled("│", border),
        ]),
        Line::from(Span::styled(format!("╰{}╯", dash), border)),
        Line::raw(""),
    ];
    f.render_widget(Paragraph::new(bubble_lines), bubble_area);

    // 仪表盘
    let dash_lines: Vec<Line<'static>> = build_dashboard(app)
        .into_iter()
        .map(Line::from)
        .collect();
    f.render_widget(Paragraph::new(dash_lines), dash_area);

    // 分隔线
    let sep = Line::from(Span::styled(
        "─".repeat(area.width as usize),
        Style::default().fg(Color::DarkGray),
    ));
    let sep_area = Rect {
        x: area.x,
        y: area.y + CONTENT_H,
        width: area.width,
        height: 1,
    };
    f.render_widget(Paragraph::new(sep), sep_area);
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
//    (_/ \_)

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

// ─── 仪表盘（无 status 行，状态由气泡承担）──────────────────

fn build_dashboard(app: &App) -> Vec<Vec<Span<'static>>> {
    let mut rows: Vec<Vec<Span<'static>>> = Vec::new();

    rows.push(vec![
        Span::styled(" model ", Style::default().fg(Color::White).bg(Color::DarkGray)),
        Span::styled(format!(" {} ", app.model), Style::default().fg(Color::Cyan)),
    ]);

    if app.total_input_tokens > 0 || app.total_output_tokens > 0 {
        rows.push(vec![
            Span::styled(" tokens ", Style::default().fg(Color::White).bg(Color::DarkGray)),
            Span::styled(
                format!(" {}↓ {}↑ ", app.total_input_tokens, app.total_output_tokens),
                Style::default().fg(Color::DarkGray),
            ),
        ]);
    }

    if app.max_steps > 0 && app.phase != AppPhase::Idle {
        rows.push(vec![
            Span::styled(" step ", Style::default().fg(Color::White).bg(Color::DarkGray)),
            Span::styled(
                format!(" {}/{} ", app.step + 1, app.max_steps),
                Style::default().fg(Color::DarkGray),
            ),
        ]);
    }

    rows
}

pub fn bar_height() -> u16 {
    PET_BAR_HEIGHT
}
