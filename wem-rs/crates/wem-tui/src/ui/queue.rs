//! 排队区 — 输入框上方两行：一段摘要 + 最近一条消息
//!
//! 运行中回车提交的消息会在服务端排队（steer：下一个 step 边界并入当前轮），本地按事件
//! 维护 queued_inputs。这里只给**两行**：首行说清「何时发送 + 几条 + 怎么取回」，
//! 次行给**最近一条**（dim、单行）——一眼看见「排了什么、什么时候发出去」，又不
//! 把对话区挤掉一大块。要看全部按 ⌥↑ 取回。
//!
//! 此前逐条铺开（标题 + 最多 3 条 = 4 行），忙时与计划行 / 单元条叠加，是用户
//! 反馈「排队的输入挡住了对话」的头号来源。
//!
//! 无排队时不占高度（screen 只在 queued_inputs 非空时分配这一块）。

use ratatui::{
    Frame,
    layout::Rect,
    style::Style,
    text::{Line, Span},
    widgets::Paragraph,
};

use super::theme;
use crate::app::App;

/// 排队区高度（行数）：无排队 = 0；否则 2（首行摘要 + 次行最近一条）
pub fn height(app: &App) -> u16 {
    if app.agent.queued_inputs.is_empty() {
        0
    } else {
        2
    }
}

pub fn render(f: &mut Frame, area: Rect, app: &App) {
    if area.height == 0 {
        return;
    }
    let queued = &app.agent.queued_inputs;
    if queued.is_empty() {
        return;
    }
    let budget = (area.width as usize).saturating_sub(6).max(8);
    let mut lines: Vec<Line<'static>> = Vec::with_capacity(2);

    // 首行：排队现状 + 条数 + 档位 + 取回键。档位取**最先被消费**的那条
    //（服务端按来源优先级排序，队首就是下一步会看到的），说清「何时生效」
    let hint = match queued.first().map(|q| q.delivery) {
        Some(wem_protocol::session::DeliveryMode::Steer) => "下一步生效",
        Some(wem_protocol::session::DeliveryMode::FollowUp) => "本轮结束后",
        None => "",
    };
    lines.push(Line::from(vec![
        Span::styled(" ⌛ 排队中 ", Style::default().fg(theme::warning())),
        Span::styled(
            format!("{} 条", queued.len()),
            Style::default().fg(theme::text()),
        ),
        Span::styled(format!(" · {hint}"), Style::default().fg(theme::subtle())),
        Span::styled(" · ⌥↑ 取回", Style::default().fg(theme::subtle())),
    ]));

    // 次行：只给最近一条（来源标记 + 压平截断的正文）——机器事件与用户
    // 输入在排队区也必须一眼可分：机器事件没有「取回」语义，标出来免得误认
    if let Some(last) = queued.last() {
        let flat = last.text.split_whitespace().collect::<Vec<_>>().join(" ");
        lines.push(Line::from(vec![
            Span::styled(
                format!("   ↳ {} ", source_badge(&last.source)),
                Style::default().fg(theme::subtle()),
            ),
            Span::styled(
                super::text::truncate_width(&flat, budget),
                Style::default().fg(theme::inactive()),
            ),
        ]));
    }

    f.render_widget(Paragraph::new(lines), area);
}

/// 排队条目的来源徽标：用户输入无徽标（它就是对话主体的预告），
/// 机器来源各给一个短记，子 agent 带名字
fn source_badge(source: &wem_protocol::session::InboundSource) -> String {
    use wem_protocol::session::InboundSource as S;
    match source {
        S::User => String::new(),
        S::Task { id } => format!("✓ task:{id}"),
        S::SubAgent { name, .. } => format!("🤖 {name}"),
        S::Timer => "⏱ timer".to_string(),
        S::System => "≡ system".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::test_app;
    use ratatui::backend::TestBackend;

    fn buffer_text(buf: &ratatui::buffer::Buffer) -> String {
        (0..buf.area.height)
            .map(|y| {
                (0..buf.area.width)
                    .map(|x| buf[(buf.area.x + x, buf.area.y + y)].symbol())
                    .filter(|s| !s.is_empty())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// 排队条目夹具：用户输入（最常用的一条来源）
    fn queued(id: &str, text: &str) -> crate::app::agent_comm::QueuedInput {
        crate::app::agent_comm::QueuedInput {
            id: id.to_string(),
            text: text.to_string(),
            source: wem_protocol::session::InboundSource::User,
            delivery: wem_protocol::session::DeliveryMode::Steer,
        }
    }

    /// 高度：无排队 = 0（不占位）；有排队恒 2 行（不再随条数增长）
    #[tokio::test]
    async fn height_is_two_when_queued() {
        let mut app = test_app().await;
        assert_eq!(height(&app), 0, "无排队不占高度");
        app.agent.queued_inputs.push(super::tests::queued("q0", "one"));
        assert_eq!(height(&app), 2, "1 条 = 2 行");
        for i in 1..6 {
            app.agent
                .queued_inputs
                .push(super::tests::queued(&format!("q{i}"), &format!("m{i}")));
        }
        assert_eq!(height(&app), 2, "多条仍封顶 2 行");
    }

    /// 渲染：首行给「何时发送 + 条数 + 取回键」，次行只给最近一条
    #[tokio::test]
    async fn render_summary_and_latest_only() {
        let mut app = test_app().await;
        for i in 0..3 {
            app.agent
                .queued_inputs
                .push(super::tests::queued(&format!("q{i}"), &format!("消息{i}")));
        }
        let h = height(&app);
        let mut terminal = ratatui::Terminal::new(TestBackend::new(60, h)).unwrap();
        terminal
            .draw(|f| render(f, Rect::new(0, 0, 60, h), &app))
            .unwrap();
        // 宽字符续格在缓冲里是空格：压平空白再断言
        let text: String = buffer_text(terminal.backend().buffer())
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        assert!(text.contains("排队中"), "{text}");
        assert!(text.contains("3条"), "条数: {text}");
        assert!(text.contains("⌥↑取回"), "取回键: {text}");
        assert!(text.contains("消息2"), "最近一条: {text}");
        assert!(!text.contains("消息0"), "更早的条目不铺开: {text}");
        assert!(!text.contains("消息1"), "更早的条目不铺开: {text}");
    }
}
