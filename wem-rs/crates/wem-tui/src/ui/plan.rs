//! 计划行 — 输入框上方一行的任务进度（update_plan 的渲染）
//!
//! 全量计划由 AgentEvent::PlanUpdated 更新（App.plan）；本区块只做投影：
//! 完成计数 + 当前步。不进消息流、不参与滚动。

use ratatui::{
    Frame,
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
};

use super::theme;
use crate::app::App;

/// 渲染计划进度行（调用方仅在 app.plan 存在时分配高度）
pub fn render(f: &mut Frame, area: Rect, app: &App) {
    let Some(plan) = &app.plan else { return };
    let total = plan.len();
    let done = plan.iter().filter(|s| s.status == "completed").count();
    let current = plan
        .iter()
        .find(|s| s.status == "in_progress")
        .map(|s| s.step.as_str());

    let mut spans = vec![
        Span::styled(" ⊞ ", Style::default().fg(theme::accent())),
        Span::styled(
            format!("计划 {done}/{total}"),
            Style::default()
                .fg(theme::text())
                .add_modifier(Modifier::BOLD),
        ),
    ];
    // 三态：有 in_progress → 当前步（按列宽截断）；全部 done → 完成；
    // 否则（0 个 in_progress 且未全完，update_plan 允许）→ 中性「待推进」。
    // 此前无 in_progress 一律报「全部完成」——把未完成显示成完成
    match current {
        Some(step) => {
            spans.push(Span::styled(" — ", Style::default().fg(theme::inactive())));
            let budget = (area.width as usize).saturating_sub(24).max(8);
            spans.push(Span::styled(
                super::text::truncate_width(step, budget),
                Style::default().fg(theme::accent()),
            ));
        }
        None if done == total => {
            spans.push(Span::styled(
                "（全部完成）",
                Style::default().fg(theme::success()),
            ));
        }
        None => {
            spans.push(Span::styled(
                "（待推进）",
                Style::default().fg(theme::inactive()),
            ));
        }
    }
    f.render_widget(Paragraph::new(Line::from(spans)), area);
}
