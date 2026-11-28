//! 居中浮层 — 模型选择 / 帮助速查 / 历史 / 回退（kind 分发渲染）。
//!
//! 启动时的会话列表是独立首屏，不再作为浮层存在。

use crate::ui::base::theme;
use unicode_width::UnicodeWidthStr;

use ratatui::{
    Frame,
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Clear, Paragraph},
};

use crate::app::{App, LandingScope, OverlayKind};

/// 列表窗口起点：选中项居中并夹进 [0, total-rows]。
/// 选中行会移出可视区，Enter/d 作用在看不见的行上
pub(crate) fn window_start(selected: usize, total: usize, rows: usize) -> usize {
    if total <= rows {
        return 0;
    }
    selected.saturating_sub(rows / 2).min(total - rows)
}

/// 渲染浮层（覆盖在正常布局之上；kind 决定内容）
pub(crate) fn render_landing(f: &mut Frame, app: &App) {
    render_startup_landing(f, app)
}

pub fn render(f: &mut Frame, app: &App) {
    match app.picker.kind {
        OverlayKind::Model => render_model(f, app),
        OverlayKind::Help => render_help(f),
        OverlayKind::Config => crate::ui::overlay::config_form::render(f, app),
        OverlayKind::History => render_history(f, app),
        OverlayKind::Rewind => render_rewind(f, app),
    }
}

/// /rewind：统一回退点列表（时间倒序；Enter 回退对话与绑定文件）
fn render_rewind(f: &mut Frame, app: &App) {
    let area = crate::ui::base::layout::centered_rect(72, 60, f.area());
    f.render_widget(Clear, area);

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(ratatui::widgets::BorderType::Rounded)
        .border_style(Style::default().fg(theme::accent()))
        .title(Line::from(vec![
            Span::raw(" "),
            Span::styled(
                "回退对话",
                Style::default()
                    .fg(theme::accent())
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled("  回退点  /rewind", Style::default().fg(theme::subtle())),
            Span::raw(" "),
        ]));
    let inner = block.inner(area);
    f.render_widget(block, area);

    let subtle = Style::default().fg(theme::subtle());
    let items = &app.picker.rewind_points;
    let mut lines: Vec<Line> = Vec::new();
    if items.is_empty() {
        lines.push(Line::from(Span::styled("  （无可回退的对话边界）", subtle)));
        f.render_widget(Paragraph::new(lines), inner);
        return;
    }
    // 每项两到三行（标题 + 时间 + 文件预览），窗口按选中项滚动
    let rows = (inner.height.saturating_sub(2) as usize / 3).max(1);
    let start = window_start(app.picker.selected, items.len(), rows);
    for (i, item) in items.iter().enumerate().skip(start).take(rows) {
        let selected = i == app.picker.selected;
        let marker = if selected { "● " } else { "  " };
        let style = if selected {
            Style::default()
                .fg(theme::text())
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme::text())
        };
        lines.push(Line::from(vec![Span::styled(
            format!(" {marker}{}", item.label),
            style,
        )]));
        let file_label = if item.files.is_empty() {
            "纯对话回退".to_string()
        } else {
            format!("{} 个文件", item.files.len())
        };
        lines.push(Line::from(vec![
            Span::styled(format!("     {}", item.created_at), subtle),
            Span::styled(format!("  {file_label}"), subtle),
        ]));
        let preview: Vec<&str> = item
            .files
            .iter()
            .take(3)
            .map(|p| {
                std::path::Path::new(p)
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or(p.as_str())
            })
            .collect();
        if !preview.is_empty() {
            lines.push(Line::from(Span::styled(
                format!("     {}", preview.join("、")),
                subtle,
            )));
        }
    }
    lines.push(Line::raw(""));
    // 键位与提示表同源（hints 表）
    lines.push(crate::ui::shell::hints::line(
        crate::ui::shell::hints::overlay(app),
    ));
    f.render_widget(Paragraph::new(lines), inner);
}

/// History：过滤行 + 历史列表（最近优先；Enter 填入输入框）
fn render_history(f: &mut Frame, app: &App) {
    let area = crate::ui::base::layout::centered_rect(70, 60, f.area());
    f.render_widget(Clear, area);

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(ratatui::widgets::BorderType::Rounded)
        .border_style(Style::default().fg(theme::accent()))
        .title(Line::from(vec![
            Span::raw(" "),
            Span::styled(
                "历史搜索",
                Style::default()
                    .fg(theme::accent())
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled("  Ctrl+R", Style::default().fg(theme::subtle())),
            Span::raw(" "),
        ]));
    let inner = block.inner(area);
    f.render_widget(block, area);

    let mut lines: Vec<Line> = Vec::new();
    // 过滤行
    lines.push(Line::from(vec![
        Span::styled(" /", Style::default().fg(theme::subtle())),
        Span::styled(
            app.picker.history_filter.clone(),
            Style::default().fg(theme::accent()),
        ),
        Span::styled("  过滤历史…", Style::default().fg(theme::subtle())),
    ]));
    lines.push(Line::raw(""));

    let visible = app.picker.filtered_history(&app.input.history);
    if visible.is_empty() {
        lines.push(Line::raw(""));
        lines.push(Line::from(Span::styled(
            if app.input.history.is_empty() {
                "  还没有历史记录"
            } else {
                "  无匹配历史"
            },
            Style::default().fg(theme::subtle()),
        )));
    } else {
        let max_w = (inner.width as usize).saturating_sub(6).max(16);
        // 浮层高度内放得下的行数（过滤行 + 空行 + 底部提示行共占 4）
        let max_rows = inner.height.saturating_sub(4).max(1) as usize;
        let start = window_start(app.picker.selected, visible.len(), max_rows);
        for (i, &idx) in visible.iter().enumerate().skip(start).take(max_rows) {
            let selected = i == app.picker.selected;
            let marker = if selected { "● " } else { "  " };
            let text = crate::ui::base::text::truncate_width(&app.input.history[idx], max_w);
            let style = if selected {
                Style::default()
                    .fg(theme::text())
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(theme::inactive())
            };
            lines.push(Line::from(vec![
                Span::styled(marker, Style::default().fg(theme::accent())),
                Span::styled(text, style),
            ]));
        }
    }

    lines.push(Line::raw(""));
    lines.push(crate::ui::shell::hints::line(
        crate::ui::shell::hints::overlay(app),
    ));

    f.render_widget(Paragraph::new(lines), inner);
}

/// 启动页：当前目录的会话列表。命令面板形态——品牌与范围一行、搜索行带下划线、
/// 会话单行（标题左、元信息右对齐成一列）、底部键位行。
///
/// 此前是三种风格的头部（◇ Wem LOCAL、✦ 从一段对话开始、[ + 新建会话 ]）
/// 加每条两行的会话块：信息分散在三处，时间/条数也左对齐成长句，扫读不成列
fn render_startup_landing(f: &mut Frame, app: &App) {
    let area = f.area();
    f.render_widget(Clear, area);
    let x = area.x.saturating_add(2);
    let w = area.width.saturating_sub(4) as usize;
    if w == 0 || area.height < 8 {
        return;
    }
    let text = Style::default().fg(theme::text());
    let subtle = Style::default().fg(theme::subtle());
    let accent = Style::default()
        .fg(theme::accent())
        .add_modifier(Modifier::BOLD);
    let rule = Style::default().fg(theme::subtle());

    let scope = match app.landing_state.scope {
        LandingScope::Folder => "当前文件夹",
        LandingScope::All => "全部文件夹",
    };
    let mut lines: Vec<Line> = Vec::new();
    lines.push(Line::raw(""));
    lines.push(Line::from(vec![
        Span::styled("Wem", text.add_modifier(Modifier::BOLD)),
        Span::styled(format!("  ·  {scope}"), subtle),
    ]));
    lines.push(Line::from(Span::styled(
        app.env.working_dir.display().to_string(),
        subtle,
    )));
    lines.push(Line::raw(""));
    // 搜索行：过滤词直接写在提示符后（打字即过滤），下划线把它与列表分开
    let query = if app.landing_state.filter.is_empty() {
        Span::styled("搜索会话…", subtle)
    } else {
        Span::styled(app.landing_state.filter.clone(), text)
    };
    lines.push(Line::from(vec![Span::styled("⌕  ", subtle), query]));
    lines.push(Line::from(Span::styled("─".repeat(w), rule)));

    let visible = app.landing_state.filtered_sessions();
    // 底部预留：细线 + 键位行，另留一行呼吸
    let max_items = (area.height as usize)
        .saturating_sub(lines.len() + 3)
        .max(1);
    let start = window_start(app.landing_state.selected, visible.len(), max_items);
    if visible.is_empty() {
        lines.push(Line::raw(""));
        lines.push(Line::from(Span::styled(
            if app.landing_state.sessions.is_empty() {
                "还没有会话，按 n 创建一个"
            } else {
                "没有匹配的会话"
            },
            subtle,
        )));
    } else {
        for (i, item) in visible.iter().enumerate().skip(start).take(max_items) {
            let selected = i == app.landing_state.selected;
            // 元信息右对齐成一列：条数 + 时间（「全部文件夹」范围再补文件夹名）
            let folder = match app.landing_state.scope {
                LandingScope::Folder => String::new(),
                LandingScope::All => item
                    .folder
                    .as_deref()
                    .and_then(|p| std::path::Path::new(p).file_name())
                    .and_then(|p| p.to_str())
                    .map(|p| format!("{p} · "))
                    .unwrap_or_default(),
            };
            let meta = format!(
                "{folder}{} 条 · {}",
                item.message_count,
                format_time(&item.updated_at)
            );
            let meta_w = UnicodeWidthStr::width(meta.as_str());
            let title_budget = w.saturating_sub(2 + meta_w + 2).max(8);
            let title = crate::ui::base::text::truncate_width(&item.title, title_budget);
            let title_w = UnicodeWidthStr::width(title.as_str());
            let pad = w.saturating_sub(2 + title_w + meta_w).max(2);
            // 选中行：左缘 ▸ + 整行浅底（不是高对比色块），标题加粗
            let bg = |style: Style| {
                if selected {
                    style.bg(theme::surface_raised())
                } else {
                    style
                }
            };
            let mut spans = vec![
                Span::styled(
                    if selected { "▸ " } else { "  " },
                    bg(if selected { accent } else { subtle }),
                ),
                Span::styled(
                    title,
                    bg(if selected {
                        text.add_modifier(Modifier::BOLD)
                    } else {
                        text
                    }),
                ),
                Span::styled(" ".repeat(pad), bg(subtle)),
                Span::styled(meta, bg(subtle)),
            ];
            // 底色铺到行尾：否则「选中」看起来只盖住文字
            let used = 2 + title_w + pad + meta_w;
            if used < w {
                spans.push(Span::styled(" ".repeat(w - used), bg(subtle)));
            }
            lines.push(Line::from(spans));
        }
    }
    while lines.len() + 2 < area.height as usize {
        lines.push(Line::raw(""));
    }
    lines.push(Line::from(Span::styled("─".repeat(w), rule)));
    lines.push(landing_hints(app, accent, subtle));

    let target = Rect {
        x,
        y: area.y,
        width: w as u16,
        height: area.height,
    };
    f.render_widget(Paragraph::new(lines), target);
}

/// 启动页键位行：删除确认态只讲那一件事（否则「d 删除」会被读成可以直接删）
fn landing_hints(app: &App, key_style: Style, desc_style: Style) -> Line<'static> {
    let items: &[(&str, &str)] = if app.landing_state.confirm_delete {
        &[("d", "确认删除"), ("Esc", "取消")]
    } else {
        &[
            ("Enter", "打开"),
            ("n", "新建会话"),
            ("Tab", "切换范围"),
            ("d", "删除"),
        ]
    };
    let mut spans: Vec<Span<'static>> = Vec::new();
    for (i, (key, desc)) in items.iter().enumerate() {
        if i > 0 {
            spans.push(Span::styled("   ", desc_style));
        }
        spans.push(Span::styled(format!("{key} "), key_style));
        spans.push(Span::styled(desc.to_string(), desc_style));
    }
    Line::from(spans)
}

/// Model：模型列表（当前模型行标注）
fn render_model(f: &mut Frame, app: &App) {
    let area = crate::ui::base::layout::centered_rect(50, 60, f.area());
    f.render_widget(Clear, area);

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(ratatui::widgets::BorderType::Rounded)
        .border_style(Style::default().fg(theme::accent()))
        .title(Line::from(vec![
            Span::raw(" "),
            Span::styled(
                "切换模型",
                Style::default()
                    .fg(theme::accent())
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled("  /model", Style::default().fg(theme::subtle())),
            Span::raw(" "),
        ]));
    let inner = block.inner(area);
    f.render_widget(block, area);

    let mut lines: Vec<Line> = Vec::new();
    // 「当前」标记跟着视角走：观察子 agent 时标的是它自己的模型（浮层里选
    // 一项就是切它），主视图标会话模型
    let current_model = app.viewpoint_model();
    for (i, model) in app.agent.models.iter().enumerate() {
        let selected = i == app.picker.selected;
        let current = Some(model) == current_model.as_ref();
        let marker = if selected { "● " } else { "  " };
        let style = if selected {
            Style::default()
                .fg(theme::text())
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme::inactive())
        };
        let mut spans = vec![
            Span::styled(marker, Style::default().fg(theme::accent())),
            Span::styled(model.clone(), style),
        ];
        if current {
            spans.push(Span::styled(
                "  ● 当前",
                Style::default().fg(theme::subtle()),
            ));
        }
        lines.push(Line::from(spans));
    }

    lines.push(Line::raw(""));
    lines.push(crate::ui::shell::hints::line(
        crate::ui::shell::hints::overlay(app),
    ));

    f.render_widget(Paragraph::new(lines), inner);
}

/// Help：按键速查 + 命令列表（只读；与 hints 表同源对齐）
fn render_help(f: &mut Frame) {
    let area = crate::ui::base::layout::centered_rect(66, 78, f.area());
    f.render_widget(Clear, area);

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(ratatui::widgets::BorderType::Rounded)
        .border_style(Style::default().fg(theme::accent()))
        .title(Line::from(vec![
            Span::raw(" "),
            Span::styled(
                "帮助",
                Style::default()
                    .fg(theme::accent())
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled("  ? / /help", Style::default().fg(theme::subtle())),
            Span::raw(" "),
        ]));
    let inner = block.inner(area);
    f.render_widget(block, area);

    let subtle = Style::default().fg(theme::subtle());
    let key = Style::default()
        .fg(theme::text())
        .add_modifier(Modifier::BOLD);
    let section = Style::default()
        .fg(theme::accent())
        .add_modifier(Modifier::BOLD);

    let mut lines: Vec<Line> = Vec::new();
    lines.push(Line::from(Span::styled("输入", section)));
    for (k, d) in [
        ("Enter", "发送（Alt+Enter / Ctrl+J 换行；多行可直接粘贴）"),
        (
            "Ctrl+A/Ctrl+E",
            "行首 / 行尾（Ctrl+Home/Ctrl+End 整框首尾）",
        ),
        ("Ctrl+U/Ctrl+K", "删至行首 / 行尾"),
        ("Ctrl+W", "删前一个词（Alt+B/Alt+F 按词移动）"),
        ("Ctrl+R", "历史搜索（过滤 + 选择填入）"),
        ("Ctrl+P/Ctrl+N", "翻输入历史（上一条 / 下一条）"),
        ("↑/↓", "滚动当前视图（多行草稿内移动光标；命令菜单里选择）"),
    ] {
        lines.push(Line::from(vec![
            Span::raw("  "),
            Span::styled(crate::ui::base::text::pad_to_width(k, 12), key),
            Span::styled(d, subtle),
        ]));
    }

    lines.push(Line::raw(""));
    lines.push(Line::from(Span::styled("界面", section)));
    for (k, d) in [
        ("Tab", "命令补全 / 切换知识库视图"),
        ("?", "打开本帮助"),
        ("↑↓ PgUp/Dn", "滚动聊天流"),
        ("鼠标拖选", "松开自动复制（OSC52 兜底）"),
        ("Esc", "运行中中断本轮；有空草稿清草稿；有排队取回排队"),
        ("Ctrl+C", "复制选区 → 中止回复 → 清草稿 / 再按一次退出"),
    ] {
        lines.push(Line::from(vec![
            Span::raw("  "),
            Span::styled(crate::ui::base::text::pad_to_width(k, 12), key),
            Span::styled(d, subtle),
        ]));
    }

    lines.push(Line::raw(""));
    lines.push(Line::from(Span::styled("执行单元与观察", section)));
    for (k, d) in [
        // Ctrl+←/→ 归词移动（编辑肌肉记忆），观察环只用 Alt 方向键
        ("Alt+←→", "切换执行单元（主对话 / 子 agent / 任务）"),
        ("Esc", "观察视图下退回主对话（只退一层，不退出会话）"),
        ("Ctrl+C", "观察视图下停当前单元；主视图下停主 agent"),
        ("Ctrl+X", "同上（终止当前观察的单元）"),
        ("Ctrl+O", "展开 / 收起全部工具结果与思考"),
        ("↑↓ PgUp/Dn", "滚动（观察视图滚它自己的）"),
    ] {
        lines.push(Line::from(vec![
            Span::raw("  "),
            Span::styled(crate::ui::base::text::pad_to_width(k, 12), key),
            Span::styled(d, subtle),
        ]));
    }

    lines.push(Line::raw(""));
    lines.push(Line::from(Span::styled("命令", section)));
    for c in crate::commands::COMMANDS {
        lines.push(Line::from(vec![
            Span::raw("  "),
            Span::styled(crate::ui::base::text::pad_to_width(c.name, 13), key),
            Span::styled(c.desc, subtle),
        ]));
    }

    // 内容超屏：截尾并在最后一行放保底（关闭键位不能随内容一起被裁掉）
    let (close_key, close_desc) = crate::ui::shell::hints::HELP[0];
    let close_spans = || {
        vec![
            Span::styled(format!(" {close_key}"), subtle),
            Span::styled(format!(" {close_desc}"), subtle),
        ]
    };
    let inner_h = inner.height as usize;
    if lines.len() > inner_h {
        lines.truncate(inner_h.saturating_sub(1));
        let mut spans = vec![Span::styled(" …", subtle)];
        spans.extend(close_spans());
        lines.push(Line::from(spans));
    } else {
        lines.push(Line::raw(""));
        lines.push(Line::from(close_spans()));
    }

    f.render_widget(Paragraph::new(lines), inner);
}

/// 渲染 / 命令补全浮层（贴在输入框正上方，实时按前缀过滤 COMMANDS）。
/// 选中项整行反色高亮；↑/jk 导航、Tab 补全到选中项、Enter 执行。
pub fn render_commands(f: &mut Frame, app: &App, input_area: Rect) {
    let cands = app.cmd_candidates();
    if cands.is_empty() {
        return;
    }

    // 列宽一律按显示宽度算（CJK 一个字两列）：此前名字用字节数、描述用
    // 字符数，再拿显示宽度函数补齐——中文描述与宽字符列参差
    let name_w = cands
        .iter()
        .map(|c| UnicodeWidthStr::width(c.name.as_str()))
        .max()
        .unwrap_or(0);
    // desc 可用宽：浮层不超过输入框宽（长描述截断加省略号，防止浮层撑爆窄终端）
    let avail = (input_area.width as usize).saturating_sub(name_w + 5);
    let desc_w = cands
        .iter()
        .map(|c| UnicodeWidthStr::width(c.desc.as_str()).min(avail))
        .max()
        .unwrap_or(0);
    // 浮层内宽 = 前导空格 + 命令名列 + 间距 + 描述列 + 尾留白
    let inner_w = name_w + 2 + desc_w + 2;
    // 全部候选显示，但不超过输入框上方的可用行数（避免浮层溢出顶部）
    let visible = cands.len().min(input_area.y as usize).max(1) as u16;
    let pop = Rect {
        x: input_area.x,
        y: input_area.y.saturating_sub(visible),
        width: (inner_w as u16).min(input_area.width),
        height: visible,
    };
    f.render_widget(Clear, pop);

    let sel = app.input.cmd_selected.min(cands.len() - 1);
    let mut lines: Vec<Line> = Vec::new();
    for (i, c) in cands.iter().enumerate() {
        let selected = i == sel;
        let (name_style, desc_style) = if selected {
            (
                Style::default()
                    .fg(theme::on_accent())
                    .bg(theme::accent())
                    .add_modifier(Modifier::BOLD),
                Style::default().fg(theme::on_accent()).bg(theme::accent()),
            )
        } else {
            (
                Style::default().fg(theme::text()),
                Style::default().fg(theme::subtle()),
            )
        };
        // 描述截断到统一列宽（显示宽度语义；CJK 一个字两列——按字符
        // 截会溢出边框）
        let desc: String = crate::ui::base::text::pad_to_width(
            &crate::ui::base::text::truncate_width(&c.desc, desc_w),
            desc_w,
        );
        let mut spans = vec![
            Span::raw(" "),
            Span::styled(
                crate::ui::base::text::pad_to_width(&c.name, name_w),
                name_style,
            ),
            Span::raw("  "),
            Span::styled(desc, desc_style),
        ];
        // 选中行尾留白也反色，整行铺满高亮（与非选中行的默认背景形成对比）
        if selected {
            spans.push(Span::styled(" ", desc_style));
        }
        lines.push(Line::from(spans));
    }

    f.render_widget(Paragraph::new(lines), pop);
}

/// ISO 8601（"2026-06-13T12:34:56.789Z"）→ 显示 "06-13 12:34"。
fn format_time(iso: &str) -> String {
    if iso.len() >= 16 {
        // [5..10]="06-13"（月-日），[11..16]="12:34"（时:分）
        format!("{} {}", &iso[5..10], &iso[11..16])
    } else {
        iso.to_string()
    }
}

#[cfg(test)]
mod startup_tests {
    use crate::app::LandingScope;
    use crate::test_support::test_app_with_session_picker;

    #[tokio::test]
    async fn startup_opens_current_folder_session_picker() {
        let app = test_app_with_session_picker().await;
        assert!(app.agent.session_id.is_empty(), "启动页不应预选会话");
        assert!(app.landing, "启动页应是独立 screen");
        assert!(!app.picker.open, "启动页不应使用浮层");
        assert_eq!(app.landing_state.scope, LandingScope::Folder);
    }

    #[tokio::test]
    async fn startup_renders_folder_and_session_cards() {
        let mut app = test_app_with_session_picker().await;
        app.landing_state
            .sessions
            .push(wem_protocol::wire::agent::session::SessionSummary {
                id: "s1".into(),
                folder: Some(app.env.working_dir.to_string_lossy().into_owned()),
                title: "整理登录模块".into(),
                updated_at: "2026-11-11T12:34:56.000Z".into(),
                message_count: 7,
            });
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 28)).unwrap();
        terminal.draw(|f| super::render_landing(f, &app)).unwrap();
        let buffer = terminal.backend().buffer();
        let screen: String = (0..buffer.area.height)
            .flat_map(|y| (0..buffer.area.width).map(move |x| (x, y)))
            .map(|(x, y)| buffer[(x, y)].symbol())
            .filter(|c| !c.chars().all(char::is_whitespace))
            .collect::<String>();
        for expected in ["Wem", "当前文件夹", "新建会话", "整理登录模块", "7条"] {
            assert!(
                screen.contains(expected),
                "启动页缺少 {expected:?}: {screen}"
            );
        }
    }

    /// 会话行的元信息右对齐成一列：两条条目（条数不同）的时间列必须落在
    /// 同一列，扫读才成表。此前 meta 是标题后的长句，左对齐、长度各异
    #[tokio::test]
    async fn session_meta_aligns_into_one_column() {
        let mut app = test_app_with_session_picker().await;
        for (id, title, count) in [("s1", "整理登录模块", 7), ("s2", "改一版启动页", 123)]
        {
            app.landing_state
                .sessions
                .push(wem_protocol::wire::agent::session::SessionSummary {
                    id: id.into(),
                    folder: Some(app.env.working_dir.to_string_lossy().into_owned()),
                    title: title.into(),
                    updated_at: "2026-11-11T12:34:56.000Z".into(),
                    message_count: count,
                });
        }
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 28)).unwrap();
        terminal.draw(|f| super::render_landing(f, &app)).unwrap();
        let buffer = terminal.backend().buffer();
        // 宽字符在缓冲区里占两格（第二格是空格），所以按「单元格列号」比较，
        // 这正好也是「对齐」的真实口径
        let row_of = |needle: &str| -> u16 {
            (0..buffer.area.height)
                .find(|&y| {
                    let text: String = (0..buffer.area.width)
                        .map(|x| buffer[(x, y)].symbol())
                        .collect();
                    text.chars()
                        .filter(|c| !c.is_whitespace())
                        .collect::<String>()
                        .contains(needle)
                })
                .unwrap_or_else(|| panic!("会话行没渲染出来: {needle}"))
        };
        let col_of = |y: u16, sym: &str| -> Option<u16> {
            (0..buffer.area.width).find(|&x| buffer[(x, y)].symbol() == sym)
        };
        let first = row_of("整理登录模块");
        let second = row_of("改一版启动页");
        assert_eq!(
            col_of(first, "条"),
            col_of(second, "条"),
            "条数/时间列未对齐（第 {first} 行 vs 第 {second} 行）"
        );
    }
}
