//! 排队区 — 输入框上方两行：一段摘要 + 最近一条消息
//!
//! 运行中回车提交的消息会在服务端排队（steer：下一个 step 边界并入当前轮），本地按事件
//! 维护 queued_inputs。这里只给两行：首行说清「何时发送 + 几条 + 怎么取回」，
//! 次行给最近一条（dim、单行）——一眼看见「排了什么、什么时候发出去」，又不
//! 把对话区挤掉一大块。要看全部按 Alt+↑ 取回。
//!
//! 只列用户输入：任务完成、定时唤醒这类机器事件在服务端同样排队，但它们
//! 既不可撤回、也不给人看（进上下文不进对话流），列在这里只是噪音。
//! 全部条目都是机器事件时整块不占高度。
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
use unicode_width::UnicodeWidthStr;

use crate::app::App;
use crate::ui::base::theme;

/// 排队区高度（行数）：无排队 = 0；否则 2（首行摘要 + 次行最近一条）
pub fn height(app: &App) -> u16 {
    if user_inputs(app).is_empty() { 0 } else { 2 }
}

pub fn render(f: &mut Frame, area: Rect, app: &App) {
    if area.height == 0 {
        return;
    }
    let queued = user_inputs(app);
    if queued.is_empty() {
        return;
    }
    let width = area.width as usize;
    let budget = width.saturating_sub(4).max(8);
    let mut lines: Vec<Line<'static>> = Vec::with_capacity(2);

    // 首行：待发条数 + 档位分布 +（右缘）取回键。队列是用户自己的安排，
    // 不是异常——用 accent 标记、不用告警色。混合档位时报计数分布
    //（只报队首档位会在 2 条 steer + 1 条 follow-up 时误导：另两条何时
    // 生效看不出来）；全同档位保持单档位文案
    use wem_protocol::wire::agent::run::DeliveryMode;
    let steers = queued
        .iter()
        .filter(|q| q.delivery == DeliveryMode::Steer)
        .count();
    let followups = queued.len() - steers;
    let hint = match (steers, followups) {
        (0, _) => "本轮结束后".to_string(),
        (_, 0) => "下一步生效".to_string(),
        (s, f) => format!("{s} 条下一步 / {f} 条轮后"),
    };
    let mut head = vec![
        Span::styled(" ◷ ", Style::default().fg(theme::accent())),
        Span::styled(
            format!("待发 {} 条", queued.len()),
            Style::default().fg(theme::text()),
        ),
        Span::styled(format!(" · {hint}"), Style::default().fg(theme::subtle())),
    ];
    // 取回键右缘对齐（与 header 芯片同一手法）：左段说完「排了什么」，
    // 操作提示贴右边，中间是弹性空白而不是又一个「·」
    let key = "Alt+↑ 取回";
    let left_w: usize = head.iter().map(|s| s.width()).sum();
    let pad = width.saturating_sub(left_w + key.width()).max(1);
    head.push(Span::raw(" ".repeat(pad)));
    head.push(Span::styled(key, Style::default().fg(theme::subtle())));
    lines.push(Line::from(head));

    // 次行：只给最近一条（压平截断的正文）。它是用户自己写的内容，用
    // inactive 而不是 subtle——待发 ≠ 可以读不清
    if let Some(last) = queued.last() {
        let flat = last.text.split_whitespace().collect::<Vec<_>>().join(" ");
        lines.push(Line::from(vec![
            Span::styled("   ", Style::default()),
            Span::styled(
                crate::ui::base::text::truncate_width(&flat, budget),
                Style::default().fg(theme::inactive()),
            ),
        ]));
    }

    f.render_widget(Paragraph::new(lines), area);
}

/// 排队区只列用户输入：机器事件在服务端同样排队，但不可撤回、也不进对话流
fn user_inputs(app: &App) -> Vec<&crate::app::root::agent_comm::QueuedInput> {
    app.agent
        .queued_inputs
        .iter()
        .filter(|q| {
            matches!(
                q.source,
                wem_protocol::wire::agent::run::InboundSource::User
            )
        })
        .collect()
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
    fn queued(id: &str, text: &str) -> crate::app::root::agent_comm::QueuedInput {
        crate::app::root::agent_comm::QueuedInput {
            id: id.to_string(),
            text: text.to_string(),
            source: wem_protocol::wire::agent::run::InboundSource::User,
            delivery: wem_protocol::wire::agent::run::DeliveryMode::Steer,
        }
    }

    /// 高度：无排队 = 0（不占位）；有排队恒 2 行（不再随条数增长）
    #[tokio::test]
    async fn height_is_two_when_queued() {
        let mut app = test_app().await;
        assert_eq!(height(&app), 0, "无排队不占高度");
        app.agent
            .queued_inputs
            .push(super::tests::queued("q0", "one"));
        assert_eq!(height(&app), 2, "1 条 = 2 行");
        for i in 1..6 {
            app.agent
                .queued_inputs
                .push(super::tests::queued(&format!("q{i}"), &format!("m{i}")));
        }
        assert_eq!(height(&app), 2, "多条仍封顶 2 行");
    }

    /// 机器事件不占排队区：任务完成 / 定时唤醒不可撤回，也不给人看——
    /// 只有它们排队时整块高度为 0
    #[tokio::test]
    async fn machine_events_take_no_queue_workspace() {
        let mut app = test_app().await;
        app.agent
            .queued_inputs
            .push(crate::app::root::agent_comm::QueuedInput {
                id: "t1".into(),
                text: "background task completed".into(),
                source: wem_protocol::wire::agent::run::InboundSource::Task { id: "t1".into() },
                delivery: wem_protocol::wire::agent::run::DeliveryMode::Steer,
            });
        assert_eq!(height(&app), 0, "机器事件不占排队区");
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
        assert!(text.contains("待发3条"), "条数: {text}");
        assert!(text.contains("Alt+↑取回"), "取回键: {text}");
        assert!(text.contains("消息2"), "最近一条: {text}");
        assert!(!text.contains("消息0"), "更早的条目不铺开: {text}");
        assert!(!text.contains("消息1"), "更早的条目不铺开: {text}");
    }
}
