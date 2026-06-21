//! Header 状态栏（1 行）—— 对标 Claude Code / CodeWhale HeaderWidget
//!
//! 职责：**你在哪** — 品牌 + 环境（model / context% / git）
//! 动态状态（mode / status / tokens / hints）在 footer，不在此重复。

use ratatui::{
    Frame,
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
};

use super::theme;
use crate::cli::app::App;

pub fn render_header(f: &mut Frame, area: Rect, app: &App) {
    if area.height < 1 || area.width < 20 {
        return;
    }
    let w = area.width as usize;

    // 左侧：品牌名 wem（锚点）
    let mut spans: Vec<Span> = vec![
        Span::styled(" wem", Style::default().fg(theme::ACCENT).add_modifier(Modifier::BOLD)),
    ];

    // 右侧环境芯片：model / context% / git
    let sep = Span::raw("  ");
    let mut right: Vec<Span> = Vec::new();

    // model
    right.push(Span::styled(app.model.clone(), Style::default().fg(theme::ACCENT)));

    // context%（≥80% 黄预警，≥95% 红）
    if app.context_max > 0 {
        let pct = app.context_used * 100 / app.context_max;
        let color = if pct >= 95 { theme::ERROR }
            else if pct >= 80 { theme::WARNING }
            else { theme::TEXT };
        right.push(sep.clone());
        right.push(Span::styled(format!("ctx {}%", pct), Style::default().fg(color)));
    }

    // git 分支 + 改动数
    if let Some(ref branch) = app.git_branch {
        right.push(sep.clone());
        right.push(Span::styled(branch.clone(), Style::default().fg(theme::TEXT)));
        if app.git_dirty > 0 {
            right.push(Span::styled(format!(" ✱{}", app.git_dirty), Style::default().fg(theme::WARNING)));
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
