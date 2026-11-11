//! 居中浮层 — 会话恢复 / 模型选择 / 帮助速查（kind 分发渲染）。
//!
//! 设计对标 Claude Code 的 /resume：标题（首条用户消息）+ 消息数 + 时间，
//! ↑↓/jk 导航，Enter 确认，Esc 取消。覆盖在正常布局之上。
//! Session 支持 title 过滤输入与 d 删除；Help 只读。

use super::theme;
use unicode_width::UnicodeWidthStr;

use ratatui::{
    Frame,
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Clear, Paragraph},
};

use crate::app::{App, OverlayKind, OverlayScope};

/// 列表窗口起点：选中项居中并夹进 [0, total-rows]。Rewind / Session /
/// History 三处列表共用——此前 Session 无窗口、History 只 take 无 offset，
/// 选中行会移出可视区，Enter/d 作用在看不见的行上
pub(crate) fn window_start(selected: usize, total: usize, rows: usize) -> usize {
    if total <= rows {
        return 0;
    }
    selected.saturating_sub(rows / 2).min(total - rows)
}

/// 渲染浮层（覆盖在正常布局之上；kind 决定内容）
pub fn render(f: &mut Frame, app: &App) {
    match app.picker.kind {
        OverlayKind::Session => render_session(f, app),
        OverlayKind::Model => render_model(f, app),
        OverlayKind::Help => render_help(f),
        OverlayKind::Config => super::config_form::render(f, app),
        OverlayKind::History => render_history(f, app),
        OverlayKind::Rewind => render_rewind(f, app),
    }
}

/// /rewind：统一回退点列表（时间倒序；Enter 回退对话与绑定文件）
fn render_rewind(f: &mut Frame, app: &App) {
    let area = super::layout::centered_rect(72, 60, f.area());
    f.render_widget(Clear, area);

    let block = Block::default()
        .borders(Borders::ALL)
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
    // 键位与 footer 同源（hints 表）
    lines.push(super::hints::line(super::hints::overlay(app)));
    f.render_widget(Paragraph::new(lines), inner);
}

/// History：过滤行 + 历史列表（最近优先；Enter 填入输入框）
fn render_history(f: &mut Frame, app: &App) {
    let area = super::layout::centered_rect(70, 60, f.area());
    f.render_widget(Clear, area);

    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme::accent()))
        .title(Line::from(vec![
            Span::raw(" "),
            Span::styled(
                "历史搜索",
                Style::default()
                    .fg(theme::accent())
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled("  ⌃R", Style::default().fg(theme::subtle())),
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
            let text = super::text::truncate_width(&app.input.history[idx], max_w);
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
    lines.push(super::hints::line(super::hints::overlay(app)));

    f.render_widget(Paragraph::new(lines), inner);
}

/// 启动页：当前目录会话列表。全屏、无弹窗边框，突出项目与会话内容。
fn render_startup_landing(f: &mut Frame, app: &App) {
    let area = f.area();
    f.render_widget(Clear, area);

    let inner_x = area.x.saturating_add(2);
    let inner_w = area.width.saturating_sub(4) as usize;
    if inner_w == 0 || area.height < 6 {
        return;
    }
    let text = Style::default().fg(theme::text());
    let subtle = Style::default().fg(theme::subtle());
    let accent = Style::default()
        .fg(theme::accent())
        .add_modifier(Modifier::BOLD);
    let selected_title = Style::default()
        .fg(theme::select_fg())
        .bg(theme::select_bg())
        .add_modifier(Modifier::BOLD);
    let selected_meta = Style::default()
        .fg(theme::select_fg())
        .bg(theme::select_bg());

    let mut lines: Vec<Line> = Vec::new();
    let header_style = Style::default()
        .fg(theme::text())
        .bg(theme::header_bg())
        .add_modifier(Modifier::BOLD);
    lines.push(Line::from(Span::styled(
        super::text::pad_to_width("  ◇ Wem   LOCAL", inner_w),
        header_style,
    )));
    lines.push(Line::from(Span::styled(
        format!("  {}", app.env.working_dir.display()),
        subtle,
    )));
    lines.push(Line::raw(""));
    lines.push(Line::from(Span::styled("  ✦ 从一段对话开始", accent)));
    lines.push(Line::from(Span::styled(
        format!("  {}", app.env.project_name),
        text.add_modifier(Modifier::BOLD),
    )));
    lines.push(Line::from(vec![
        Span::styled("  [ + 新建会话 ]", accent),
        Span::styled("   n", subtle),
    ]));
    lines.push(Line::raw(""));

    let scope = match app.picker.scope {
        OverlayScope::Project => "当前项目",
        OverlayScope::All => "全部项目",
    };
    let query = if app.picker.filter.is_empty() {
        "搜索会话…".to_string()
    } else {
        app.picker.filter.clone()
    };
    lines.push(Line::from(vec![
        Span::styled("  ⌕  ", subtle),
        Span::styled(query, text),
        Span::styled(format!("    [{scope}]  ⇥ 切换"), subtle),
    ]));
    lines.push(Line::raw(""));
    lines.push(Line::from(Span::styled("  会话", subtle)));

    let visible = app.picker.filtered_sessions();
    let remaining = (area.height as usize).saturating_sub(lines.len() + 2);
    let max_items = (remaining / 2).max(1);
    let start = window_start(app.picker.selected, visible.len(), max_items);
    if visible.is_empty() {
        lines.push(Line::raw(""));
        lines.push(Line::from(Span::styled(
            if app.picker.resume_items.is_empty() {
                "  还没有会话，按 n 创建一个"
            } else {
                "  没有匹配的会话"
            },
            subtle,
        )));
    } else {
        let title_w = inner_w.saturating_sub(6).max(10);
        for (i, item) in visible.iter().enumerate().skip(start).take(max_items) {
            let selected = i == app.picker.selected;
            let marker = if selected { "› " } else { "  " };
            let title = format!(
                "{marker}{}",
                super::text::truncate_width(&item.title, title_w)
            );
            lines.push(Line::from(Span::styled(
                super::text::pad_to_width(&title, inner_w),
                if selected { selected_title } else { text },
            )));
            let project = match app.picker.scope {
                OverlayScope::Project => String::new(),
                OverlayScope::All => item
                    .workspace
                    .as_deref()
                    .and_then(|p| std::path::Path::new(p).file_name())
                    .and_then(|p| p.to_str())
                    .map(|p| format!(" · {p}"))
                    .unwrap_or_default(),
            };
            let meta = format!(
                "    {} 条消息 · {}{project}",
                item.message_count,
                format_time(&item.updated_at),
            );
            lines.push(Line::from(Span::styled(
                super::text::pad_to_width(&super::text::truncate_width(&meta, inner_w), inner_w),
                if selected { selected_meta } else { subtle },
            )));
        }
    }

    while lines.len() + 2 < area.height as usize {
        lines.push(Line::raw(""));
    }
    lines.push(super::hints::line(super::hints::overlay(app)));

    let target = Rect {
        x: inner_x,
        y: area.y,
        width: inner_w as u16,
        height: area.height,
    };
    f.render_widget(Paragraph::new(lines), target);
}

/// Session：过滤行 + 会话列表
fn render_session(f: &mut Frame, app: &App) {
    if app.agent.session_id.is_empty() {
        render_startup_landing(f, app);
        return;
    }
    let area = super::layout::centered_rect(70, 70, f.area());
    f.render_widget(Clear, area);

    // scope 徽标：● 本项目（accent）/ ◇ 全部（subtle）——Tab 切换
    let (scope_mark, scope_color) = match app.picker.scope {
        OverlayScope::Project => (
            format!("  ● {}", app.env.project_name.clone()),
            theme::accent(),
        ),
        OverlayScope::All => ("  ◇ 全部项目".to_string(), theme::subtle()),
    };
    let title = Line::from(vec![
        Span::raw(" "),
        Span::styled(
            "恢复会话",
            Style::default()
                .fg(theme::accent())
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled("  /resume", Style::default().fg(theme::subtle())),
        Span::styled(scope_mark, Style::default().fg(scope_color)),
        Span::raw(" "),
    ]);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme::accent()))
        .title(title);
    let inner = block.inner(area);
    f.render_widget(block, area);

    let mut lines: Vec<Line> = Vec::new();

    // 过滤行（有会话数据才显示，避免空列表场景误导输入）
    if !app.picker.resume_items.is_empty() {
        lines.push(Line::from(vec![
            Span::styled(" /", Style::default().fg(theme::subtle())),
            Span::styled(
                app.picker.filter.clone(),
                Style::default().fg(theme::accent()),
            ),
            Span::styled("  过滤…", Style::default().fg(theme::subtle())),
        ]));
        lines.push(Line::raw(""));
    }

    let visible = app.picker.filtered_sessions();
    if visible.is_empty() {
        lines.push(Line::raw(""));
        lines.push(Line::from(Span::styled(
            if app.picker.resume_items.is_empty() {
                "  没有历史会话"
            } else {
                "  无匹配会话"
            },
            Style::default().fg(theme::subtle()),
        )));
    } else {
        // 标题列宽 = 浮层内宽 - 尾部统计列（约 34）；窗口按选中项滚动
        // （可用行数扣掉标题/过滤/提示的行预算）
        let title_w = (inner.width as usize).saturating_sub(34).max(16);
        let rows = (inner.height as usize).saturating_sub(4).max(1);
        let start = window_start(app.picker.selected, visible.len(), rows);
        for (i, item) in visible.iter().enumerate().skip(start).take(rows) {
            let selected = i == app.picker.selected;
            let marker = if selected { "● " } else { "  " };
            let title = super::text::pad_to_width(
                &super::text::truncate_width(&item.title, title_w),
                title_w,
            );
            let count = format!("{}条", item.message_count);
            let time = format_time(&item.updated_at);
            let title_style = if selected {
                Style::default()
                    .fg(theme::text())
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(theme::inactive())
            };
            lines.push(Line::from(vec![
                Span::styled(marker, Style::default().fg(theme::accent())),
                Span::styled(title, title_style),
                Span::raw("  "),
                Span::styled(count, Style::default().fg(theme::subtle())),
                Span::raw("  "),
                Span::styled(time, Style::default().fg(theme::subtle())),
            ]));
        }
    }

    lines.push(Line::raw(""));
    lines.push(super::hints::line(super::hints::overlay(app)));

    f.render_widget(Paragraph::new(lines), inner);
}

/// Model：模型列表（当前模型行标注）
fn render_model(f: &mut Frame, app: &App) {
    let area = super::layout::centered_rect(50, 60, f.area());
    f.render_widget(Clear, area);

    let block = Block::default()
        .borders(Borders::ALL)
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
    for (i, model) in app.agent.models.iter().enumerate() {
        let selected = i == app.picker.selected;
        let current = *model == app.env.model;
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
    lines.push(super::hints::line(super::hints::overlay(app)));

    f.render_widget(Paragraph::new(lines), inner);
}

/// Help：按键速查 + 命令列表（只读；与 footer 的 hints 同源对齐）
fn render_help(f: &mut Frame) {
    let area = super::layout::centered_rect(66, 78, f.area());
    f.render_widget(Clear, area);

    let block = Block::default()
        .borders(Borders::ALL)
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
        ("⏎", "发送（⌃J / ⇧⏎ 换行；多行可直接粘贴）"),
        ("⌃A/⌃E", "行首 / 行尾（⌃Home/⌃End 整框首尾）"),
        ("⌃U/⌃K", "删至行首 / 行尾"),
        ("⌃W", "删前一个词（⌥B/⌥F 按词移动）"),
        ("⌃R", "历史搜索（过滤 + 选择填入）"),
        ("⌃P/⌃N", "翻输入历史（上一条 / 下一条）"),
        ("↑/↓", "滚动当前视图（多行草稿内移动光标；命令菜单里选择）"),
    ] {
        lines.push(Line::from(vec![
            Span::raw("  "),
            Span::styled(super::text::pad_to_width(k, 12), key),
            Span::styled(d, subtle),
        ]));
    }

    lines.push(Line::raw(""));
    lines.push(Line::from(Span::styled("界面", section)));
    for (k, d) in [
        ("⇥", "命令补全 / 切换知识库视图"),
        ("?", "打开本帮助"),
        ("↑↓ PgUp/Dn", "滚动聊天流"),
        ("鼠标拖选", "松开自动复制（OSC52 兜底）"),
        ("Esc", "运行中中断本轮；有空草稿清草稿；有排队取回排队"),
        ("⌃C", "复制选区 → 中止回复 → 清草稿 / 再按一次退出"),
    ] {
        lines.push(Line::from(vec![
            Span::raw("  "),
            Span::styled(super::text::pad_to_width(k, 12), key),
            Span::styled(d, subtle),
        ]));
    }

    lines.push(Line::raw(""));
    lines.push(Line::from(Span::styled("执行单元与观察", section)));
    for (k, d) in [
        ("⌃/⌥←→", "切换执行单元（主对话 / 子 agent / 任务）"),
        ("⌃C", "观察视图下停当前单元；主视图下停主 agent"),
        ("⌃X", "同上（终止当前观察的单元）"),
        ("⌃O", "展开 / 收起全部工具结果与思考"),
        ("↑↓ PgUp/Dn", "滚动（观察视图滚它自己的）"),
    ] {
        lines.push(Line::from(vec![
            Span::raw("  "),
            Span::styled(super::text::pad_to_width(k, 12), key),
            Span::styled(d, subtle),
        ]));
    }

    lines.push(Line::raw(""));
    lines.push(Line::from(Span::styled("命令", section)));
    for c in super::super::commands::COMMANDS {
        lines.push(Line::from(vec![
            Span::raw("  "),
            Span::styled(super::text::pad_to_width(c.name, 13), key),
            Span::styled(c.desc, subtle),
        ]));
    }

    // 内容超屏：截尾并在最后一行放保底（含关闭键位——此前固定 78% 高，
    // 小终端会把「Esc 关闭」裁掉，看起来像卡死）
    let inner_h = inner.height as usize;
    if lines.len() > inner_h {
        lines.truncate(inner_h.saturating_sub(1));
        lines.push(Line::from(vec![
            Span::styled(" …", subtle),
            Span::styled("  Esc/Enter/? 关闭", subtle),
        ]));
    } else {
        lines.push(Line::raw(""));
        lines.push(Line::from(vec![
            Span::styled(" Esc/Enter/?", subtle),
            Span::raw(" 关闭"),
        ]));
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

    // 列宽一律按**显示宽度**算（CJK 一个字两列）：此前名字用字节数、描述用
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
        let desc: String =
            super::text::pad_to_width(&super::text::truncate_width(&c.desc, desc_w), desc_w);
        let mut spans = vec![
            Span::raw(" "),
            Span::styled(super::text::pad_to_width(&c.name, name_w), name_style),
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
    use super::{OverlayKind, OverlayScope};
    use crate::test_support::test_app_with_session_picker;

    #[tokio::test]
    async fn startup_opens_current_project_session_picker() {
        let app = test_app_with_session_picker().await;
        assert!(app.agent.session_id.is_empty(), "启动页不应预选会话");
        assert!(app.picker.open, "启动页应直接打开会话列表");
        assert_eq!(app.picker.kind, OverlayKind::Session);
        assert_eq!(app.picker.scope, OverlayScope::Project);
    }

    #[tokio::test]
    async fn startup_renders_project_and_session_cards() {
        let mut app = test_app_with_session_picker().await;
        app.picker
            .resume_items
            .push(wem_protocol::session::SessionSummary {
                id: "s1".into(),
                workspace: Some(app.env.working_dir.to_string_lossy().into_owned()),
                title: "整理登录模块".into(),
                updated_at: "2026-11-11T12:34:56.000Z".into(),
                message_count: 7,
            });
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 28)).unwrap();
        terminal.draw(|f| super::render(f, &app)).unwrap();
        let buffer = terminal.backend().buffer();
        let screen: String = (0..buffer.area.height)
            .flat_map(|y| (0..buffer.area.width).map(move |x| (x, y)))
            .map(|(x, y)| buffer[(x, y)].symbol())
            .filter(|c| !c.chars().all(char::is_whitespace))
            .collect::<String>();
        for expected in [
            "Wem",
            "从一段对话开始",
            "新建会话",
            "整理登录模块",
            "7条消息",
        ] {
            assert!(
                screen.contains(expected),
                "启动页缺少 {expected:?}: {screen}"
            );
        }
    }
}
