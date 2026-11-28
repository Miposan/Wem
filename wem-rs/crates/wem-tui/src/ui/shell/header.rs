//! Header 状态栏（1 行）—— 对标 Claude Code / CodeWhale HeaderWidget
//!
//! 职责：连接状态 + 环境（model / context%）。

use ratatui::{
    Frame,
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::Paragraph,
};

use unicode_width::UnicodeWidthStr;

use crate::app::App;
use crate::app::root::env::{CONTEXT_CRIT_PCT, CONTEXT_WARN_PCT};
use crate::ui::base::theme;

pub fn render_header(f: &mut Frame, area: Rect, app: &App) {
    if area.height < 1 || area.width < 20 {
        return;
    }
    let w = area.width as usize;

    // 左侧不画「连接正常」的绿点：一个只表示「一切正常」的图标不携带任何
    // 信息，却常驻左上角。断线才有文案——那一刻它才是信息。品牌字与路径
    // 同理已移除（路径在会话选择页里已有）
    let mut spans: Vec<Span> = Vec::new();
    if !app.agent.client.connected() {
        spans.push(Span::styled(
            " reconnecting…",
            Style::default().fg(theme::error()),
        ));
    }
    // 运行阶段（谁在跑、多久、怎么中断、为何在等）是全局事实，放全局那一行。
    // 此前它常驻输入框的上边框左角，长起来把边框挤成一条消息、还把输入框
    // 顶得更高；框顶只留与输入本身相关的标签（审批 / 回执）
    if app.phase.is_busy() {
        let (label, color) = crate::ui::shell::units::phase_label(app.phase);
        let elapsed = app
            .run_started
            .map(|t| t.elapsed())
            .map(crate::ui::base::text::fmt_elapsed)
            .unwrap_or_default();
        // 没有起始时刻（刚进阶段）就不写「· ·」，只留阶段词
        let lead = if spans.is_empty() { " " } else { "  · " };
        let mut state = format!("{lead}{label}");
        if !elapsed.is_empty() {
            state.push_str(&format!(" · {elapsed}"));
        }
        state.push_str(" · Esc/Ctrl+C 中断");
        // 静默够久才补一句「为何在等」（判据在 app::root::stall，这里只拼接）
        if let Some(reason) = app.stall_reason() {
            state.push_str(&format!(" · {reason}"));
        }
        spans.push(Span::styled(
            state,
            Style::default().fg(color).add_modifier(Modifier::BOLD),
        ));
    }

    // 右侧环境芯片：model / context%，按显示顺序建表
    // 每项带优先级（数值小 = 重要）：宽度不够时从最不重要的开始丢，而不是
    // 整组不画——此前 60 列上一个长分支名就能把 model 和红色 ctx 预警一起
    // 吞掉，屏幕上只剩文件夹名
    //   0 = ctx 预警（≥80%，越界风险最该看见）、1 = model、2 = 普通 ctx%、
    //   3 = cache 命中率（省钱信号，最先让位——比上下文占用次要）
    // 上下文阈值与上下文页进度条同源（app::env::CONTEXT_*_PCT），占用率也只
    // 在 app::env::context_percent 算一次（主视图与子 agent 共用这一份算式）；
    // 缓存命中率的阈值只此处用，留本地。
    // 颜色规则同步在 docs/12-clients/tui/06-visuals.md
    const CACHE_HIT_GOOD_PCT: u32 = 50;
    // 环境芯片的来源由观察目标决定：主视图读会话环境；观察子 agent 时换成
    // 「它自己」的事实——模型取该 agent roster 行（App::viewpoint_model），
    // ctx% 与 cache% 读该 agent 自己的 Usage 累积。都有对应事件，不拿主
    // agent 的数冒充；没有观测就不显示
    let (context_pct, cache_pct) = match &app.units.observe {
        crate::app::ObserveTarget::Sub(id) => {
            let usage = app.units.usage.get(id);
            (
                usage.and_then(|u| u.context_percent()),
                usage.and_then(|u| u.cache_hit_percent()),
            )
        }
        // 任务视图不跑模型（后台命令没有 model/窗口），环境维持主视图口径
        _ => (app.env.context_percent(), app.env.last_cache_hit_percent()),
    };
    let mut chips: Vec<(u8, String, Style)> = Vec::new();
    // 芯片按语义顺序摆放（model → ctx → cache），优先级只决定宽度不够时
    // 先丢谁，不改变顺序——此前按优先级排列，宽屏上读起来是「ctx · cache ·
    // model」，与环境信息的主次关系相反
    let (model_text, model_style) = match app.viewpoint_model() {
        Some(model) => (model, Style::default().fg(theme::accent())),
        None => ("…".to_string(), Style::default().fg(theme::subtle())),
    };
    chips.push((1, model_text, model_style));
    if let Some(pct) = context_pct {
        let (color, prio) = if pct >= CONTEXT_CRIT_PCT {
            (theme::error(), 0)
        } else if pct >= CONTEXT_WARN_PCT {
            (theme::warning(), 0)
        } else {
            (theme::text(), 2)
        };
        chips.push((prio, format!("ctx {pct}%"), Style::default().fg(color)));
    }
    // 输入缓存命中率，取最近一次请求：命中高是省钱信号，给绿色。累计平均一收敛
    // 就不动了，压缩、改前缀造成的回退也看不出来，所以芯片用单次值（/status 给累计）。
    // 还没观测到请求时回 None，不显示（而不是显示 0%）
    if let Some(hit) = cache_pct {
        let color = if hit >= CACHE_HIT_GOOD_PCT {
            theme::success()
        } else {
            theme::text()
        };
        chips.push((3, format!("cache {hit}%"), Style::default().fg(color)));
    }
    // 观察目标不在这里重复点名：一屏一身份——观察视图的标题已经写清
    //「在看哪个单元」，header 只提供环境数据（模型 / ctx%）。此前这里再挂
    // 一枚「▸ 🧩 名字」芯片，与标题、单元条、输入框目标芯片同说一件事
    // 取舍：先丢优先级最低的，至少留一项
    let left_w: usize = spans.iter().map(|s| s.width()).sum();
    // 预留：1 空格间隔 + 1 列右侧边距（芯片不与终端右边缘贴死；面板背景
    // 仍铺满整行）
    let budget = w.saturating_sub(left_w + 2);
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
            crate::ui::base::text::truncate_width(text, budget)
        } else {
            text.clone()
        };
        if !right.is_empty() {
            right.push(Span::raw("  "));
        }
        right.push(Span::styled(text, *style));
    }

    // 弹性空白 + 右侧
    let padding = w.saturating_sub(left_w + used(&keep) + 1);
    if padding > 0 {
        spans.push(Span::raw(" ".repeat(padding)));
        spans.extend(right);
    }

    // 整行铺面板背景（span 未指定 bg 的地方继承，chip 类自带 bg 不受影响）
    f.render_widget(
        Paragraph::new(Line::from(spans)).style(Style::default().bg(theme::surface_raised())),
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
            term.draw(|f| render_header(f, f.area(), app))
                .expect("render");
            let buf = term.backend().buffer();
            (0..100).map(|x| buf[(x, 0)].symbol()).collect()
        };
        assert!(!render_text(&app).contains("cache"), "无请求时不显示命中率");

        app.env.total_input_tokens = 10_000;
        app.env.total_cached_input_tokens = 7_500;
        // 芯片取最近一次请求：光有累计值不够
        app.env.record_request(10_000, 7_500, 10);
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
            term.draw(|f| render_header(f, f.area(), app))
                .expect("render");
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

    fn render_once(app: &App) -> String {
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 1))
            .expect("test backend");
        term.draw(|f| render_header(f, f.area(), app))
            .expect("render");
        let buf = term.backend().buffer();
        (0..100).map(|x| buf[(x, 0)].symbol()).collect()
    }

    fn roster_with_sub(model: &str) -> wem_protocol::wire::agent::session::SessionRoster {
        let entry =
            |id: &str, status: &str, model: &str| wem_protocol::wire::agent::session::RosterEntry {
                id: id.into(),
                agent_id: Some(id.into()),
                name: "修复登录".into(),
                summary: String::new(),
                status: status.into(),
                model: model.into(),
                running_tasks: 0,
            };
        wem_protocol::wire::agent::session::SessionRoster {
            main_agent: entry("main", "idle", "main-model"),
            sub_agents: vec![entry("s1", "running", model)],
            tasks: Vec::new(),
        }
    }

    /// 观察子 agent 时环境芯片换成它自己的：模型取 roster 行，ctx% 与
    /// cache% 取该 agent 自己的 Usage 累积。主 agent 的数字不能顶替
    ///（这正是「header 显示的是主 agent 数据」的修法）
    #[tokio::test]
    async fn observing_a_sub_agent_shows_its_own_model_and_context() {
        let mut app = crate::test_support::test_app().await;
        app.env.model = "main-model".into();
        app.env.context_used = 90_000;
        app.env.context_max = 100_000;
        app.env.total_input_tokens = 10_000;
        app.env.total_cached_input_tokens = 7_500;
        app.env.record_request(10_000, 7_500, 10);
        app.units.apply_roster(roster_with_sub("sub-model"));
        app.units
            .set_observe(crate::app::ObserveTarget::Sub("s1".into()));

        // 还没有该 agent 的用量：不显示 ctx% / cache%，更不拿主 agent 的
        // 90% 顶替
        let text = render_once(&app);
        assert!(
            text.contains("sub-model"),
            "模型芯片应是该 agent 自己的: {text:?}"
        );
        assert!(!text.contains("ctx"), "没有用量就不显示 ctx%: {text:?}");
        assert!(
            !text.contains("cache"),
            "没有该 agent 的观测就不显示 cache: {text:?}"
        );
        assert!(
            !text.contains("🧩"),
            "观察身份由视图标题说，header 不重复: {text:?}"
        );

        app.units.usage.insert(
            "s1".into(),
            crate::app::units::SubUsage {
                context_used: 30_000,
                context_max: 60_000,
                total_input_tokens: 8_000,
                total_cached_input_tokens: 6_000,
                last_input_tokens: 8_000,
                last_cached_input_tokens: 6_000,
            },
        );
        let text = render_once(&app);
        assert!(
            text.contains("ctx 50%"),
            "ctx% 应是该 agent 自己的用量: {text:?}"
        );
        assert!(
            text.contains("cache 75%"),
            "cache% 应是该 agent 自己最近一次请求的命中率（6000/8000）: {text:?}"
        );

        // 回主视图：口径回到会话环境
        app.units.set_observe(crate::app::ObserveTarget::Main);
        let text = render_once(&app);
        assert!(text.contains("main-model"));
        assert!(text.contains("ctx 90%"));
        assert!(text.contains("cache 75%"));
    }

    /// roster 行还没有模型名（首次推送就在观察）时用 dim 占位符，不编一个
    /// 模型名出来
    #[tokio::test]
    async fn unknown_sub_agent_model_shows_a_placeholder() {
        let mut app = crate::test_support::test_app().await;
        app.env.model = "main-model".into();
        app.units.apply_roster(roster_with_sub(""));
        app.units
            .set_observe(crate::app::ObserveTarget::Sub("s1".into()));

        let text = render_once(&app);
        assert!(text.contains('…'), "缺模型名用占位符: {text:?}");
        assert!(
            !text.contains("main-model"),
            "不回落到主 agent 的模型名: {text:?}"
        );
    }

    /// 运行阶段在 header：阶段词 + 中断提示常驻，静默够久才补「为何在等」。
    /// 它此前挂在输入框上边框，长起来把边框挤成消息条
    #[tokio::test]
    async fn running_state_lives_in_header() {
        let mut app = crate::test_support::test_app().await;
        // 缓冲区里宽字符占两格、第二格是空的，比较前去掉所有空白
        let plain = |app: &App| -> String {
            render_once(app)
                .chars()
                .filter(|c| !c.is_whitespace())
                .collect()
        };
        assert!(!plain(&app).contains("Esc/Ctrl+C"), "空闲不显示运行态");
        app.phase = crate::app::AppPhase::Streaming;
        let fresh = plain(&app);
        assert!(fresh.contains("Esc/Ctrl+C中断"), "中断提示: {fresh:?}");
        assert!(!fresh.contains("等待模型响应"), "30 秒内不解释: {fresh:?}");

        app.last_activity = std::time::Instant::now() - std::time::Duration::from_secs(31);
        let stalled = plain(&app);
        assert!(
            stalled.contains("等待模型响应"),
            "静默够久要解释: {stalled:?}"
        );
    }
}
