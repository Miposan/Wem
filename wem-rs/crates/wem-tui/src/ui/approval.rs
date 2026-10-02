//! 审批覆盖层 —— 对标 CodeWhale ApprovalView
//!
//! 当工具需要用户审批时，显示全屏覆盖卡片（而非简单 y/a/n 提示）。
//! 卡片居中渲染，显示工具名 / 参数 / 影响摘要 / 意图说明。
//!
//! 风险分级（对标 CodeWhale RiskLevel）：
//! - Benign（只读/MCP发现）：绿色边框，Enter/y 一次批准
//! - Destructive（写文件/Shell/网络）：红色边框，需明确按 y/a/n
//!
//! 快捷键：
//!   y / Enter → 允许一次
//!   a       → 允许本次会话（如果有 allow_rule）
//!   n / Esc → 拒绝
//!   Ctrl+C  → 中止整个 loop

use ratatui::{
    Frame,
    layout::Rect,
    prelude::Widget,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Clear, Padding, Paragraph, Wrap},
};

use super::theme;

/// 审批覆盖层入口（由 mod.rs 在 WaitingPermission 阶段调用）
pub fn render_approval_modal(f: &mut Frame, app: &crate::app::App, area: Rect) {
    let Some(ctx) = app.agent.pending_permission_ctx.as_ref() else {
        return;
    };

    // 工具名直取事件字段；说明文案首行作 action、其余行作 details
    let tool_name = ctx.tool_name.clone();
    let mut msg_lines = ctx.message.lines();
    let action = msg_lines.next().unwrap_or("").to_string();
    let details = msg_lines.collect::<Vec<_>>().join("\n");

    // 关键参数（命令 / 路径 / 补丁头）：用户盲批的最小信息——
    // 审计的「弹窗只显示一句说明、看不到要跑什么」缺口的补齐
    let key_arg: Option<(&'static str, String)> = ctx
        .args
        .get("command")
        .and_then(|v| v.as_str())
        .map(|c| ("Command", c.to_string()))
        .or_else(|| {
            ctx.args
                .get("path")
                .and_then(|v| v.as_str())
                .map(|p| ("Path", p.to_string()))
        })
        .or_else(|| {
            ctx.args.get("patch").and_then(|v| v.as_str()).map(|p| {
                let head = p
                    .lines()
                    .find(|l| l.contains("*** "))
                    .unwrap_or("")
                    .trim()
                    .to_string();
                ("Patch", head)
            })
        });

    // 风险等级：带关键参数（命令/路径/补丁）按破坏性走红框，纯规则命中绿框。
    // 旧的按英文关键词猜的启发式随说明文案中文化退役（会把危险动作标成绿）
    let (border_color, risk_label, risk_color) = if key_arg.is_some() {
        (theme::error(), "⚠ Destructive", theme::error())
    } else {
        (theme::success(), "✓ Benign", theme::success())
    };

    let has_always = ctx.suggested_rule().is_some();

    // 卡片尺寸：终端 60% 宽，最大 80 列，内容自适应高度
    let card_w = (area.width as f64 * 0.6).clamp(40.0, 80.0) as u16;
    let card_h = (8u16 + if has_always { 1 } else { 0 }).min(area.height.saturating_sub(4));

    let card_x = area.x + (area.width.saturating_sub(card_w)) / 2;
    let card_y = area.y + (area.height.saturating_sub(card_h)) / 2;
    let card_area = Rect { x: card_x, y: card_y, width: card_w, height: card_h };

    // 先清空卡片区域（覆盖下层内容）
    Clear.render(card_area, f.buffer_mut());

    // 构建卡片内容
    let content_width = card_w.saturating_sub(4) as usize;
    let mut lines: Vec<Line<'static>> = Vec::new();

    // 工具名 + 风险标签
    lines.push(Line::from(vec![
        Span::styled("Tool: ", Style::default().fg(theme::subtle())),
        Span::styled(tool_name, Style::default().fg(theme::accent()).add_modifier(Modifier::BOLD)),
        Span::raw("  "),
        Span::styled(risk_label, Style::default().fg(risk_color).add_modifier(Modifier::BOLD)),
    ]));
    lines.push(Line::raw(""));

    // 关键参数（命令/路径/补丁头）：先于说明——盲批时最需要看到的东西
    if let Some((label, value)) = &key_arg {
        lines.push(Line::from(vec![
            Span::styled(
                format!("  {label}: "),
                Style::default().fg(theme::warning()).add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                truncate_line(value, content_width.saturating_sub(label.len() + 4)),
                Style::default().fg(theme::text()),
            ),
        ]));
        lines.push(Line::raw(""));
    }

    // 操作描述
    if !action.is_empty() {
        lines.push(Line::from(Span::styled(
            format!("  Action: {}", truncate_line(&action, content_width)),
            Style::default().fg(theme::text()),
        )));
        lines.push(Line::raw(""));
    }

    // 详情（截断到卡片宽度）
    if !details.is_empty() {
        lines.push(Line::from(Span::styled(
            "  Details:",
            Style::default().fg(theme::subtle()),
        )));
        for line in details.lines().take(6) {
            lines.push(Line::from(Span::styled(
                format!("    {}", truncate_line(line, content_width.saturating_sub(4))),
                Style::default().fg(theme::inactive()),
            )));
        }
        lines.push(Line::raw(""));
    }

    // 快捷键提示
    lines.push(Line::from(vec![
        Span::styled(" [y/Enter]", Style::default().fg(theme::success()).add_modifier(Modifier::BOLD)),
        Span::styled(" 允许一次  ", Style::default().fg(theme::text())),
    ]));
    if has_always {
        lines.push(Line::from(vec![
            Span::styled(" [a]", Style::default().fg(theme::accent()).add_modifier(Modifier::BOLD)),
            Span::styled(" 始终允许  ", Style::default().fg(theme::text())),
            Span::styled("[d]", Style::default().fg(theme::error()).add_modifier(Modifier::BOLD)),
            Span::styled(" 始终拒绝  ", Style::default().fg(theme::text())),
        ]));
    }
    lines.push(Line::from(vec![
        Span::styled(" [n/Esc]", Style::default().fg(theme::error()).add_modifier(Modifier::BOLD)),
        Span::styled(" 拒绝        ", Style::default().fg(theme::text())),
    ]));
    lines.push(Line::from(vec![
        Span::styled(" [Ctrl+C]", Style::default().fg(theme::subtle()).add_modifier(Modifier::BOLD)),
        Span::styled(" 中止 loop", Style::default().fg(theme::subtle())),
    ]));

    // 构建 Block（边框卡片）
    let title = Line::from(Span::styled(
        " 🔑 Permission Required ",
        Style::default().fg(theme::warning()).add_modifier(Modifier::BOLD),
    ));
    let block = Block::default()
        .title(title)
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(border_color))
        .padding(Padding::uniform(1));

    let para = Paragraph::new(lines)
        .block(block)
        .wrap(Wrap { trim: false });

    f.render_widget(para, card_area);
}

/// 按显示宽度截断行（中文/emoji 安全）
fn truncate_line(s: &str, max_width: usize) -> String {
    if max_width == 0 {
        return String::new();
    }
    let mut width = 0usize;
    let mut end = 0usize;
    for (i, ch) in s.char_indices() {
        let cw = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
        if width + cw > max_width {
            break;
        }
        width += cw;
        end = i + ch.len_utf8();
    }
    if end < s.len() {
        format!("{}…", &s[..end])
    } else {
        s.to_string()
    }
}
