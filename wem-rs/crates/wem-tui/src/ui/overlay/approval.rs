//! 审批覆盖层 —— 对标 CodeWhale ApprovalView
//!
//! 当工具需要用户审批时，显示覆盖卡片（而非简单 y/a/n 提示）。卡片居中
//! 渲染：工具名 / 关键参数 / 说明 / 影响详情 / 键位。
//!
//! 风险与原因全部来自服务端决策原因（DecisionReason），客户端不按工具或
//! 参数猜风险——服务端的安全检查客户端看不到，猜出来的标注与引擎判定相反
//! 时，用户按标注做判断就是被误导：
//! - SafetyCheck → 红色「⚠ 高危」，附引擎给的原因
//! - Rule        → 警告色「规则要求确认」，附命中的规则
//! - Default     → 强调色「需确认」（没有规则命中，引擎的缺省询问）
//!
//! 键位由 hints::APPROVAL_* 定义、卡片自身渲染：允许一次 / 始终允许 /
//! 始终拒绝 / 拒绝 / Ctrl+O 完整参数 / Ctrl+C 中止整个 loop。
//! 渲染入口由 ui/screen.rs 按「有没有待处理的审批上下文」调用，与 phase 无关。

use ratatui::{
    Frame,
    layout::Rect,
    prelude::Widget,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Clear, Padding, Paragraph, Wrap},
};

use unicode_width::UnicodeWidthStr;

use crate::ui::base::theme;

/// 卡片里的一行键位：键带语义色（允许绿 / 拒绝红），说明用常色
fn hint_row(key: &str, desc: &str, color: ratatui::style::Color) -> Line<'static> {
    Line::from(vec![
        Span::styled(
            format!(" {key}"),
            Style::default().fg(color).add_modifier(Modifier::BOLD),
        ),
        Span::styled(format!(" {desc}"), Style::default().fg(theme::text())),
    ])
}

/// 同一行放两条键位（始终允许 / 始终拒绝）
fn hint_row2(
    a: (&str, &str, ratatui::style::Color),
    b: (&str, &str, ratatui::style::Color),
) -> Line<'static> {
    let mut spans = hint_row(a.0, a.1, a.2).spans;
    spans.push(Span::raw("   "));
    spans.extend(hint_row(b.0, b.1, b.2).spans);
    Line::from(spans)
}

/// 决策原因 → (边框色, 风险标签, 标签色, 原因说明)。
///
/// 为什么不由客户端按工具或参数猜：同一个判断（这事危不危险）在两处做必然
/// 漂移——服务端的安全检查客户端看不到，客户端只能看参数名，猜出来的标注与
/// 引擎判定相反时，用户按标注做判断就是被误导
fn risk_of(
    reason: &wem_protocol::agent::permission::DecisionReason,
) -> (
    ratatui::style::Color,
    &'static str,
    ratatui::style::Color,
    String,
) {
    use wem_protocol::agent::permission::DecisionReason;
    match reason {
        DecisionReason::SafetyCheck { reason } => {
            (theme::error(), "⚠ 高危", theme::error(), reason.clone())
        }
        DecisionReason::Rule { rule } => (
            theme::warning(),
            "规则要求确认",
            theme::warning(),
            match &rule.value.rule_content {
                Some(content) => format!("命中规则 {}({content})", rule.value.tool_name),
                None => format!("命中规则 {}", rule.value.tool_name),
            },
        ),
        // 免打扰开关：正常情况下不会走到审批浮层，这里给一行说明兜底
        DecisionReason::Bypass => (
            theme::accent(),
            "免打扰",
            theme::accent(),
            "免打扰开关放行".to_string(),
        ),
        // 无规则命中的兜底询问：这不是「常规」，只是引擎没意见
        DecisionReason::Default => (
            theme::accent(),
            "需确认",
            theme::accent(),
            "没有规则命中，缺省询问".to_string(),
        ),
    }
}

/// 审批覆盖层入口（由 ui/screen.rs 按有没有待处理审批上下文调用，与 phase 无关）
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
    // 审计的「弹窗只显示一句说明、看不到要跑什么」缺口的补齐。
    // 键序与标签来自工具展示表（与卡片摘要同一份），补丁额外取「*** 」行作头
    let key_arg: Option<(&'static str, String)> = {
        use crate::app::tool_display::{key_arg, key_arg_label};
        key_arg(&ctx.tool_name, &ctx.args).map(|(key, value)| {
            let value = if key == "patch" {
                value
                    .lines()
                    .find(|l| l.contains("*** "))
                    .unwrap_or("")
                    .trim()
                    .to_string()
            } else {
                value.to_string()
            };
            (key_arg_label(key), value)
        })
    };

    // 风险与「为什么问」由服务端的决策原因派生——客户端不再按参数名猜一遍
    //（猜的那版：带 command/path 就标红，读文件也算「高危」；web_fetch 因为
    // 参数叫 url 被标成绿色「✓ 常规」，与引擎判定相反）
    let (border_color, risk_label, risk_color, why) = risk_of(&ctx.reason);

    let has_always = ctx.suggested_rule().is_some();

    // 卡片宽度：终端 60%，最大 80 列（高度在内容构建完后按行数定）
    let card_w = (area.width as f64 * 0.6).clamp(40.0, 80.0) as u16;

    // 构建卡片内容
    let content_width = card_w.saturating_sub(4) as usize;
    let mut lines: Vec<Line<'static>> = Vec::new();

    // 工具名 + 风险标签
    lines.push(Line::from(vec![
        Span::styled("工具 ", Style::default().fg(theme::subtle())),
        Span::styled(
            tool_name,
            Style::default()
                .fg(theme::accent())
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw("  "),
        Span::styled(
            risk_label,
            Style::default().fg(risk_color).add_modifier(Modifier::BOLD),
        ),
    ]));
    lines.push(Line::raw(""));

    // 关键参数（命令/路径/补丁头）：先于说明——盲批时最需要看到的东西。
    // 默认截到卡片宽；Ctrl+O 展开后不截断，交给 Paragraph 的 wrap 按卡宽折行铺开。
    // 预算按**显示宽度**扣标签（label.len() 是字节数，中文标签会多扣两列）
    if let Some((label, value)) = &key_arg {
        let budget = content_width.saturating_sub(UnicodeWidthStr::width(*label) + 4);
        let shown = if ctx.expanded {
            value.clone()
        } else {
            crate::ui::base::text::truncate_width(value, budget)
        };
        lines.push(Line::from(vec![
            Span::styled(
                format!("  {label} "),
                Style::default()
                    .fg(theme::warning())
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(shown, Style::default().fg(theme::text())),
        ]));
        lines.push(Line::raw(""));
    }

    // 为什么问（服务端判定：安全检查 / 规则命中 / 无规则兜底）
    if !why.is_empty() {
        lines.push(Line::from(vec![
            Span::styled("  原因 ", Style::default().fg(theme::subtle())),
            Span::styled(
                crate::ui::base::text::truncate_width(&why, content_width.saturating_sub(6)),
                Style::default().fg(theme::inactive()),
            ),
        ]));
        lines.push(Line::raw(""));
    }

    // 操作描述
    if !action.is_empty() {
        lines.push(Line::from(Span::styled(
            format!(
                "  操作 {}",
                crate::ui::base::text::truncate_width(&action, content_width)
            ),
            Style::default().fg(theme::text()),
        )));
        lines.push(Line::raw(""));
    }

    // 详情（截断到卡片宽度；行预算随终端高度缩——小终端优先保键位可见）。
    // Ctrl+O 展开时给足行数且不截断
    if !details.is_empty() {
        lines.push(Line::from(Span::styled(
            "  详情",
            Style::default().fg(theme::subtle()),
        )));
        let detail_budget = if ctx.expanded {
            (area.height as usize).saturating_sub(12).max(6)
        } else {
            (area.height as usize).saturating_sub(18).clamp(2, 6)
        };
        for line in details.lines().take(detail_budget) {
            let shown = if ctx.expanded {
                line.to_string()
            } else {
                crate::ui::base::text::truncate_width(line, content_width.saturating_sub(4))
            };
            lines.push(Line::from(Span::styled(
                format!("    {shown}"),
                Style::default().fg(theme::inactive()),
            )));
        }
        lines.push(Line::raw(""));
    }

    // 键位条目与提示表同源（hints::APPROVAL_*）；卡片给键上语义色
    // （允许绿 / 拒绝红），所以排版仍在自己手里
    let (k, d) = crate::ui::shell::hints::APPROVAL_ALLOW;
    lines.push(hint_row(k, d, theme::success()));
    if has_always {
        let (k1, d1) = crate::ui::shell::hints::APPROVAL_ALWAYS_ALLOW;
        let (k2, d2) = crate::ui::shell::hints::APPROVAL_ALWAYS_DENY;
        lines.push(hint_row2(
            (k1, d1, theme::accent()),
            (k2, d2, theme::error()),
        ));
    }
    let (k, d) = crate::ui::shell::hints::APPROVAL_DENY;
    lines.push(hint_row(k, d, theme::error()));
    let (k, d) = crate::ui::shell::hints::APPROVAL_FULL;
    lines.push(hint_row(k, d, theme::accent()));
    let (k, d) = crate::ui::shell::hints::APPROVAL_ABORT;
    lines.push(hint_row(k, d, theme::subtle()));

    // 卡片高度按内容行数定（上下边框 2 + 内边距 2；此前写死 8 行会把
    // details 与键位提示裁掉）；上限留 4 行终端余量。Ctrl+O 展开时给足高度，
    // 让折行的命令原文有地方铺开
    let card_h = if ctx.expanded {
        area.height.saturating_sub(4)
    } else {
        (lines.len() as u16 + 4).min(area.height.saturating_sub(4))
    };
    let card_x = area.x + (area.width.saturating_sub(card_w)) / 2;
    let card_y = area.y + (area.height.saturating_sub(card_h)) / 2;
    let card_area = Rect {
        x: card_x,
        y: card_y,
        width: card_w,
        height: card_h,
    };
    Clear.render(card_area, f.buffer_mut());

    // 构建 Block（边框卡片）
    let title = Line::from(Span::styled(
        " 🔑 权限请求 ",
        Style::default()
            .fg(theme::warning())
            .add_modifier(Modifier::BOLD),
    ));
    let block = Block::default()
        .title(title)
        .borders(Borders::ALL)
        .border_type(ratatui::widgets::BorderType::Rounded)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(border_color))
        .padding(Padding::uniform(1));

    let para = Paragraph::new(lines)
        .block(block)
        .wrap(Wrap { trim: false });

    f.render_widget(para, card_area);
}
