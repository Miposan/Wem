//! Header 状态栏（1 行）—— 对标 Claude Code / CodeWhale HeaderWidget
//!
//! 职责：连接状态 + 环境（model / context%）。

use ratatui::{
    Frame,
    layout::Rect,
    style::Style,
    text::{Line, Span},
    widgets::Paragraph,
};

use unicode_width::UnicodeWidthStr;

use super::theme;
use crate::app::env::{CONTEXT_CRIT_PCT, CONTEXT_WARN_PCT};
use crate::app::App;

pub fn render_header(f: &mut Frame, area: Rect, app: &App) {
    if area.height < 1 || area.width < 20 {
        return;
    }
    let w = area.width as usize;

    // 左侧：连接状态点（断线时附 reconnecting 提示）。品牌字按用户要求移除，
    // 不再回填任何替代物
    let (dot, dot_color) = if app.agent.client.connected() {
        ("●", theme::success())
    } else {
        ("○", theme::error())
    };
    let mut spans: Vec<Span> = vec![Span::styled(dot, Style::default().fg(dot_color))];
    // 不显示当前所在路径（项目名曾在品牌右侧做一个 chip，读起来像「wem● Wem」；
    // 目录信息在会话选择页里已有，header 留给连接、模型与上下文状态）
    // 断线时给明确文案（状态点 + reconnecting 提示）
    if !app.agent.client.connected() {
        spans.push(Span::styled(
            " reconnecting…",
            Style::default().fg(theme::error()),
        ));
    }

    // 右侧环境芯片：model / context%，按**显示顺序**建表
    // 每项带优先级（数值小 = 重要）：宽度不够时从最不重要的开始丢，而不是
    // 整组不画——此前 60 列上一个长分支名就能把 model 和红色 ctx 预警一起
    // 吞掉，屏幕上只剩项目名
    //   0 = ctx 预警（≥80%，越界风险最该看见）、1 = model、2 = 普通 ctx%、
    //   3 = cache 命中率（省钱信号，最先让位——比上下文占用次要）
    // 上下文阈值与上下文页进度条同源（app::env::CONTEXT_*_PCT），占用率也只
    // 在 EnvInfo::context_percent 算一次；缓存命中率的阈值只此处用，留本地。
    // 颜色规则同步在 docs/12-clients/tui/06-visuals.md
    const CACHE_HIT_GOOD_PCT: u32 = 50;
    let mut chips: Vec<(u8, String, Style)> = Vec::new();
    if let Some(pct) = app.env.context_percent() {
        let (color, prio) = if pct >= CONTEXT_CRIT_PCT {
            (theme::error(), 0)
        } else if pct >= CONTEXT_WARN_PCT {
            (theme::warning(), 0)
        } else {
            (theme::text(), 2)
        };
        chips.push((prio, format!("ctx {pct}%"), Style::default().fg(color)));
    }
    // 输入缓存命中率（累计命中 / 累计输入）：命中高是省钱信号，给绿色；
    // 还没观测到请求时 cache_hit_percent 回 None，不显示（而不是显示 0%）
    if let Some(hit) = app.env.cache_hit_percent() {
        let color = if hit >= CACHE_HIT_GOOD_PCT {
            theme::success()
        } else {
            theme::text()
        };
        chips.push((3, format!("cache {hit}%"), Style::default().fg(color)));
    }
    chips.push((
        1,
        app.env.model.clone(),
        Style::default().fg(theme::accent()),
    ));
    // 观察目标：看子 agent / 任务时在右侧以小字点名（dim，宽度不够时最先让位）。
    // 它是旁注而非状态主体，所以不占左侧品牌区、也不用强调色
    let observe = match &app.units.observe {
        crate::app::ObserveTarget::Main => None,
        crate::app::ObserveTarget::Sub(id) => {
            let short: String = id.chars().take(8).collect();
            Some(
                app.units
                    .roster
                    .as_ref()
                    .and_then(|roster| roster.sub_agents.iter().find(|e| &e.id == id))
                    .map(|e| {
                        // 有名用名字（与单元条同规则）；标签截 24 列，与输入框
                        // 目标芯片同口径。符号用 🧩/💻，与单元条 / 观察视图同一套
                        let label = if e.name.is_empty() {
                            short.clone()
                        } else {
                            e.name.clone()
                        };
                        let word = super::units::status_word(&e.status);
                        let word = if word.is_empty() { e.status.as_str() } else { word };
                        format!(
                            "▸ 🧩 {} · {word}",
                            super::text::truncate_width(&label, 24)
                        )
                    })
                    .unwrap_or_else(|| format!("▸ 🧩 {short}")),
            )
        }
        crate::app::ObserveTarget::Task(id) => {
            let short: String = id.chars().take(8).collect();
            // 任务芯片同样给摘要（跑的什么命令）而不是裸 id 前缀——
            // 与子 agent 芯片的信息量对齐
            let label = app
                .units
                .roster
                .as_ref()
                .and_then(|roster| roster.tasks.iter().find(|e| &e.id == id))
                .map(|e| super::text::truncate_width(&e.summary, 24))
                .unwrap_or(short);
            Some(format!("▸ 💻 {label}"))
        }
    };
    if let Some(label) = observe {
        chips.push((4, label, Style::default().fg(theme::subtle())));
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

#[cfg(test)]
mod tests {
    use super::*;

    /// 观测到请求后状态栏出现缓存命中率芯片（没有请求时不显示）
    #[tokio::test]
    async fn cache_hit_chip_shows_after_usage() {
        let mut app = crate::test_support::test_app().await;
        let render_text = |app: &App| -> String {
            let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 1))
                .expect("test backend");
            term.draw(|f| render_header(f, f.area(), app)).expect("render");
            let buf = term.backend().buffer();
            (0..100).map(|x| buf[(x, 0)].symbol()).collect()
        };
        assert!(!render_text(&app).contains("cache"), "无请求时不显示命中率");

        app.env.total_input_tokens = 10_000;
        app.env.total_cached_input_tokens = 7_500;
        let text = render_text(&app);
        assert!(text.contains("cache 75%"), "应显示缓存命中率: {text:?}");
    }

    /// 上下文芯片的百分比来自 EnvInfo::context_percent（与 /status、上下文页
    /// 同源）；窗口未知时不出现芯片
    #[tokio::test]
    async fn context_chip_uses_the_single_percent() {
        let mut app = crate::test_support::test_app().await;
        let render_text = |app: &App| -> String {
            let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 1))
                .expect("test backend");
            term.draw(|f| render_header(f, f.area(), app)).expect("render");
            let buf = term.backend().buffer();
            (0..100).map(|x| buf[(x, 0)].symbol()).collect()
        };

        app.env.context_used = 0;
        app.env.context_max = 0;
        assert!(!render_text(&app).contains("ctx"), "窗口未知时不显示芯片");

        app.env.context_used = 90_000;
        app.env.context_max = 100_000;
        assert!(
            render_text(&app).contains("ctx 90%"),
            "芯片应显示 context_percent 的值"
        );
    }
}
