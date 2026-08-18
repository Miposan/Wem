//! Header 状态栏（1 行）—— 对标 Claude Code / CodeWhale HeaderWidget
//!
//! 职责：你在哪 + 用什么 — 品牌 + 权限模式 + 环境（model / context% / git）。
//! 权限模式（bypass 等）是环境级常驻信息，放上方一眼可见；
//! 动态状态（status / tokens / hints）在 footer，不在此重复。

use ratatui::{
    Frame,
    layout::Rect,
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
};

use super::theme;
use crate::app::App;

pub fn render_header(f: &mut Frame, area: Rect, app: &App) {
    if area.height < 1 || area.width < 20 {
        return;
    }
    let w = area.width as usize;

    // 左侧：品牌名 wem + 连接状态点 + 权限模式 chip
    // Wem 只有 bypass 模式（全自动；deny 规则/危险路径仍拦），红色 chip 提示"自动模式"
    let (dot, dot_color) = if app.agent.client.connected() {
        ("●", theme::success())
    } else {
        ("○", theme::error())
    };
    let mut spans: Vec<Span> = vec![
        Span::styled(" wem", Style::default().fg(theme::accent()).add_modifier(Modifier::BOLD)),
        Span::styled(dot, Style::default().fg(dot_color)),
        Span::raw(" "),
        // 项目名 chip（项目根 basename；Codex project-name 同款）
        Span::styled(
            format!(" {} ", wem_protocol::project::project_name(&app.env.working_dir)),
            Style::default().fg(theme::select_fg()).bg(theme::accent()),
        ),
        Span::raw(" "),
        // mode chip：彩色背景 + 黑字（最显眼，一眼看出当前权限模式）
        Span::styled(
            " bypass ",
            Style::default().fg(Color::Black).bg(theme::error()).add_modifier(Modifier::BOLD),
        ),
    ];
    // 断线时给明确文案（状态点 + reconnecting 提示）
    if !app.agent.client.connected() {
        spans.push(Span::styled(" reconnecting…", Style::default().fg(theme::error())));
    }

    // 右侧环境芯片：model / context% / git
    let sep = Span::raw("  ");
    let mut right: Vec<Span> = Vec::new();

    // model
    right.push(Span::styled(app.env.model.clone(), Style::default().fg(theme::accent())));

    // context%（≥80% 黄预警，≥95% 红）
    if app.env.context_max > 0 {
        let pct = app.env.context_used * 100 / app.env.context_max;
        let color = if pct >= 95 { theme::error() }
            else if pct >= 80 { theme::warning() }
            else { theme::text() };
        right.push(sep.clone());
        right.push(Span::styled(format!("ctx {}%", pct), Style::default().fg(color)));
    }

    // git 分支 + 改动数
    if let Some(ref branch) = app.env.git_branch {
        right.push(sep.clone());
        right.push(Span::styled(branch.clone(), Style::default().fg(theme::text())));
        if app.env.git_dirty > 0 {
            right.push(Span::styled(format!(" ✱{}", app.env.git_dirty), Style::default().fg(theme::warning())));
        }
    }

    // 弹性空白 + 右侧（宽度不足时省略部分芯片）
    let left_w: usize = spans.iter().map(|s| s.width()).sum();
    let right_w: usize = right.iter().map(|s| s.width()).sum();
    let padding = w.saturating_sub(left_w + right_w);
    if padding > 2 {
        spans.push(Span::raw(" ".repeat(padding)));
        spans.extend(right);
    } else if padding > 0 {
        // 宽度勉强：只放 model
        if let Some(first) = right.first() {
            spans.push(Span::raw(" ".repeat(padding)));
            spans.push(first.clone());
        }
    }

    f.render_widget(Paragraph::new(Line::from(spans)), area);
}
