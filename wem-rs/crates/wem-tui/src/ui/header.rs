//! Header 状态栏（1 行）—— 对标 Claude Code / CodeWhale HeaderWidget
//!
//! 职责：你在哪 + 用什么 — 品牌 + 项目名 + 环境（model / context% / git）。
//! 动态状态（status / tokens / hints）在 footer，不在此重复。

use ratatui::{
    Frame,
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
};

use unicode_width::UnicodeWidthStr;

use super::theme;
use crate::app::App;

pub fn render_header(f: &mut Frame, area: Rect, app: &App) {
    if area.height < 1 || area.width < 20 {
        return;
    }
    let w = area.width as usize;

    // 左侧：品牌名 wem + 连接状态点 + 项目名
    let (dot, dot_color) = if app.agent.client.connected() {
        ("●", theme::success())
    } else {
        ("○", theme::error())
    };
    let mut spans: Vec<Span> = vec![
        Span::styled(
            " wem",
            Style::default()
                .fg(theme::accent())
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(dot, Style::default().fg(dot_color)),
        Span::raw(" "),
        // 项目名 chip（项目根 basename；Codex project-name 同款）
        Span::styled(
            format!(" {} ", app.env.project_name),
            Style::default().fg(theme::on_accent()).bg(theme::accent()),
        ),
    ];
    // 断线时给明确文案（状态点 + reconnecting 提示）
    if !app.agent.client.connected() {
        spans.push(Span::styled(
            " reconnecting…",
            Style::default().fg(theme::error()),
        ));
    }

    // 右侧环境芯片：model / context% / git，按**显示顺序**建表
    // 每项带优先级（数值小 = 重要）：宽度不够时从最不重要的开始丢，而不是
    // 整组不画——此前 60 列上一个长分支名就能把 model 和红色 ctx 预警一起
    // 吞掉，屏幕上只剩项目名
    //   0 = ctx 预警（≥80%，越界风险最该看见）、1 = model、
    //   2 = 普通 ctx%、3 = 分支、4 = 改动数
    let mut chips: Vec<(u8, String, Style)> = Vec::new();
    if app.env.context_max > 0 {
        let pct = (app.env.context_used * 100)
            .checked_div(app.env.context_max)
            .unwrap_or(0);
        let (color, prio) = if pct >= 95 {
            (theme::error(), 0)
        } else if pct >= 80 {
            (theme::warning(), 0)
        } else {
            (theme::text(), 2)
        };
        chips.push((prio, format!("ctx {pct}%"), Style::default().fg(color)));
    }
    chips.push((
        1,
        app.env.model.clone(),
        Style::default().fg(theme::accent()),
    ));
    if let Some(branch) = app.env.git_branch.clone() {
        if app.env.git_dirty > 0 {
            chips.push((
                4,
                format!("●{}", app.env.git_dirty),
                Style::default().fg(theme::warning()),
            ));
        }
        chips.push((3, branch, Style::default().fg(theme::text())));
    }

    // 取舍：先丢优先级最低的，至少留一项
    let left_w: usize = spans.iter().map(|s| s.width()).sum();
    let budget = w.saturating_sub(left_w + 1); // 至少 1 空格间隔
    const SEP_W: usize = 2;
    let mut keep = vec![true; chips.len()];
    let used = |keep: &Vec<bool>| -> usize {
        let n = keep.iter().filter(|k| **k).count();
        if n == 0 {
            return 0;
        }
        let sum: usize = chips
            .iter()
            .zip(keep)
            .filter(|(_, k)| **k)
            .map(|((_, text, _), _)| UnicodeWidthStr::width(text.as_str()))
            .sum();
        sum + SEP_W * (n - 1)
    };
    let mut by_priority: Vec<usize> = (0..chips.len()).collect();
    by_priority.sort_by_key(|&i| std::cmp::Reverse(chips[i].0));
    for &i in &by_priority {
        if used(&keep) <= budget || keep.iter().filter(|k| **k).count() <= 1 {
            break;
        }
        keep[i] = false;
    }

    // 装配（唯一幸存者还超宽时按列截断——超长分支名不该撑破 header）
    let survivors = keep.iter().filter(|k| **k).count();
    let mut right: Vec<Span> = Vec::new();
    for (i, (_, text, style)) in chips.iter().enumerate() {
        if !keep[i] {
            continue;
        }
        let text = if survivors == 1 {
            super::text::truncate_width(text, budget)
        } else {
            text.clone()
        };
        if !right.is_empty() {
            right.push(Span::raw("  "));
        }
        right.push(Span::styled(text, *style));
    }

    // 弹性空白 + 右侧
    let padding = w.saturating_sub(left_w + used(&keep));
    if padding > 0 {
        spans.push(Span::raw(" ".repeat(padding)));
        spans.extend(right);
    }

    // 整行铺面板背景（span 未指定 bg 的地方继承，chip 类自带 bg 不受影响）
    f.render_widget(
        Paragraph::new(Line::from(spans)).style(Style::default().bg(theme::header_bg())),
        area,
    );
}
