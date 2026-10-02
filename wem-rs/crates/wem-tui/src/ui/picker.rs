//! 居中浮层 — 会话恢复 / 模型选择 / 帮助速查（kind 分发渲染）。
//!
//! 设计对标 Claude Code 的 /resume：标题（首条用户消息）+ 消息数 + 时间，
//! ↑↓/jk 导航，Enter 确认，Esc 取消。覆盖在正常布局之上。
//! Session 支持 title 过滤输入与 d 删除；Help 只读。

use super::theme;
use ratatui::{
    Frame,
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Clear, Paragraph},
};

use crate::app::{App, OverlayKind, OverlayScope};

/// 渲染浮层（覆盖在正常布局之上；kind 决定内容）
pub fn render(f: &mut Frame, app: &App) {
    match app.picker.kind {
        OverlayKind::Session => render_session(f, app),
        OverlayKind::Model => render_model(f, app),
        OverlayKind::Help => render_help(f),
        OverlayKind::Config => super::config_form::render(f, app),
        OverlayKind::History => render_history(f, app),
        OverlayKind::Agents => render_agents(f, app),
        OverlayKind::AgentDetail => render_agent_detail(f, app),
        OverlayKind::Rewind => render_rewind(f, app),
    }
}

/// /rewind：编辑快照点列表（时间倒序；Enter 撤销到该点）
fn render_rewind(f: &mut Frame, app: &App) {
    let area = super::layout::centered_rect(72, 60, f.area());
    f.render_widget(Clear, area);

    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme::accent()))
        .title(Line::from(vec![
            Span::raw(" "),
            Span::styled("撤销编辑", Style::default().fg(theme::accent()).add_modifier(Modifier::BOLD)),
            Span::styled("  快照点  /rewind", Style::default().fg(theme::subtle())),
            Span::raw(" "),
        ]));
    let inner = block.inner(area);
    f.render_widget(block, area);

    let subtle = Style::default().fg(theme::subtle());
    let items = &app.picker.snapshots;
    let mut lines: Vec<Line> = Vec::new();
    if items.is_empty() {
        lines.push(Line::from(Span::styled("  （无快照点）", subtle)));
        f.render_widget(Paragraph::new(lines), inner);
        return;
    }
    // 每项两行（时间行 + 文件预览行），窗口按选中项滚动
    let rows = (inner.height.saturating_sub(2) as usize / 2).max(1);
    let start = app
        .picker
        .selected
        .saturating_sub(rows / 2)
        .min(items.len().saturating_sub(rows));
    for (i, item) in items.iter().enumerate().skip(start).take(rows) {
        let selected = i == app.picker.selected;
        let marker = if selected { "● " } else { "  " };
        let style = if selected {
            Style::default().fg(theme::text()).add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme::text())
        };
        lines.push(Line::from(vec![
            Span::styled(format!(" {marker}{}", item.created_at), style),
            Span::styled(format!("  {} 个文件", item.files.len()), subtle),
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
        lines.push(Line::from(Span::styled(
            format!("     {}", preview.join("、")),
            subtle,
        )));
    }
    lines.push(Line::raw(""));
    lines.push(Line::from(vec![
        Span::styled(" [↑↓]", Style::default().fg(theme::accent()).add_modifier(Modifier::BOLD)),
        Span::styled(" 选择  ", Style::default().fg(theme::text())),
        Span::styled("[Enter]", Style::default().fg(theme::success()).add_modifier(Modifier::BOLD)),
        Span::styled(" 撤销到该点  ", Style::default().fg(theme::text())),
        Span::styled("[Esc]", Style::default().fg(theme::subtle()).add_modifier(Modifier::BOLD)),
        Span::styled(" 关闭", Style::default().fg(theme::text())),
    ]));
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
            Span::styled("历史搜索", Style::default().fg(theme::accent()).add_modifier(Modifier::BOLD)),
            Span::styled("  ⌃R", Style::default().fg(theme::subtle())),
            Span::raw(" "),
        ]));
    let inner = block.inner(area);
    f.render_widget(block, area);

    let mut lines: Vec<Line> = Vec::new();
    // 过滤行
    lines.push(Line::from(vec![
        Span::styled(" /", Style::default().fg(theme::subtle())),
        Span::styled(app.picker.history_filter.clone(), Style::default().fg(theme::accent())),
        Span::styled("  过滤历史…", Style::default().fg(theme::subtle())),
    ]));
    lines.push(Line::raw(""));

    let visible = app.picker.filtered_history(&app.input.history);
    if visible.is_empty() {
        lines.push(Line::raw(""));
        lines.push(Line::from(Span::styled(
            if app.input.history.is_empty() { "  还没有历史记录" } else { "  无匹配历史" },
            Style::default().fg(theme::subtle()),
        )));
    } else {
        let max_w = (inner.width as usize).saturating_sub(6).max(16);
        // 浮层高度内放得下的行数（过滤行 + 空行 + 底部提示行共占 4）
        let max_rows = inner.height.saturating_sub(4).max(1) as usize;
        for (i, &idx) in visible.iter().take(max_rows).enumerate() {
            let selected = i == app.picker.selected;
            let marker = if selected { "● " } else { "  " };
            let text = super::text::truncate_display(&app.input.history[idx], max_w);
            let style = if selected {
                Style::default().fg(theme::text()).add_modifier(Modifier::BOLD)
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
    lines.push(Line::from(vec![
        Span::styled(" ↑↓/jk", Style::default().fg(theme::subtle())),
        Span::raw(" 选择 "),
        Span::styled("Enter", Style::default().fg(theme::subtle())),
        Span::raw(" 填入 "),
        Span::styled("Esc", Style::default().fg(theme::subtle())),
        Span::raw(" 取消"),
    ]));

    f.render_widget(Paragraph::new(lines), inner);
}

/// Session：过滤行 + 会话列表
fn render_session(f: &mut Frame, app: &App) {
    let area = super::layout::centered_rect(70, 70, f.area());
    f.render_widget(Clear, area);

    // scope 徽标：● 本项目（accent）/ ◇ 全部（subtle）——Tab 切换
    let (scope_mark, scope_color) = match app.picker.scope {
        OverlayScope::Project => (
            format!("  ● {}", wem_protocol::project::project_name(&app.env.working_dir)),
            theme::accent(),
        ),
        OverlayScope::All => ("  ◇ 全部项目".to_string(), theme::subtle()),
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme::accent()))
        .title(Line::from(vec![
            Span::raw(" "),
            Span::styled("恢复会话", Style::default().fg(theme::accent()).add_modifier(Modifier::BOLD)),
            Span::styled("  /resume", Style::default().fg(theme::subtle())),
            Span::styled(scope_mark, Style::default().fg(scope_color)),
            Span::raw(" "),
        ]));
    let inner = block.inner(area);
    f.render_widget(block, area);

    let mut lines: Vec<Line> = Vec::new();

    // 过滤行（有会话数据才显示，避免空列表场景误导输入）
    if !app.picker.resume_items.is_empty() {
        lines.push(Line::from(vec![
            Span::styled(" /", Style::default().fg(theme::subtle())),
            Span::styled(app.picker.filter.clone(), Style::default().fg(theme::accent())),
            Span::styled("  过滤…", Style::default().fg(theme::subtle())),
        ]));
        lines.push(Line::raw(""));
    }

    let visible = app.picker.filtered_sessions();
    if visible.is_empty() {
        lines.push(Line::raw(""));
        lines.push(Line::from(Span::styled(
            if app.picker.resume_items.is_empty() { "  没有历史会话" } else { "  无匹配会话" },
            Style::default().fg(theme::subtle()),
        )));
    } else {
        // 标题列宽 = 浮层内宽 - 尾部统计列（约 34）
        let title_w = (inner.width as usize).saturating_sub(34).max(16);
        for (i, item) in visible.iter().enumerate() {
            let selected = i == app.picker.selected;
            let marker = if selected { "● " } else { "  " };
            let title = super::text::truncate_display(&item.title, title_w);
            let count = format!("{}条", item.message_count);
            let time = format_time(&item.updated_at);
            let title_style = if selected {
                Style::default().fg(theme::text()).add_modifier(Modifier::BOLD)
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
    lines.push(Line::from(vec![
        Span::styled(" ↑↓", Style::default().fg(theme::subtle())),
        Span::raw(" 选择 "),
        Span::styled("Enter", Style::default().fg(theme::subtle())),
        Span::raw(" 恢复 "),
        Span::styled("d", Style::default().fg(theme::subtle())),
        Span::raw(" 删除（输入过滤时为普通字符） "),
        Span::styled("Tab", Style::default().fg(theme::subtle())),
        Span::raw(" 切范围 "),
        Span::styled("Esc", Style::default().fg(theme::subtle())),
        Span::raw(" 取消"),
    ]));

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
            Span::styled("切换模型", Style::default().fg(theme::accent()).add_modifier(Modifier::BOLD)),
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
            Style::default().fg(theme::text()).add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme::inactive())
        };
        let mut spans = vec![
            Span::styled(marker, Style::default().fg(theme::accent())),
            Span::styled(model.clone(), style),
        ];
        if current {
            spans.push(Span::styled("  ● 当前", Style::default().fg(theme::subtle())));
        }
        lines.push(Line::from(spans));
    }

    lines.push(Line::raw(""));
    lines.push(Line::from(vec![
        Span::styled(" ↑↓/jk", Style::default().fg(theme::subtle())),
        Span::raw(" 选择 "),
        Span::styled("Enter", Style::default().fg(theme::subtle())),
        Span::raw(" 切换 "),
        Span::styled("Esc", Style::default().fg(theme::subtle())),
        Span::raw(" 取消"),
    ]));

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
            Span::styled("帮助", Style::default().fg(theme::accent()).add_modifier(Modifier::BOLD)),
            Span::styled("  ? / /help", Style::default().fg(theme::subtle())),
            Span::raw(" "),
        ]));
    let inner = block.inner(area);
    f.render_widget(block, area);

    let subtle = Style::default().fg(theme::subtle());
    let key = Style::default().fg(theme::text()).add_modifier(Modifier::BOLD);
    let section = Style::default().fg(theme::accent()).add_modifier(Modifier::BOLD);

    let mut lines: Vec<Line> = Vec::new();
    lines.push(Line::from(Span::styled("输入", section)));
    for (k, d) in [
        ("Enter", "发送（⇧Enter 换行；多行可直接粘贴）"),
        ("Ctrl+A/E", "行首 / 行尾（Ctrl+Home/End 整框首尾）"),
        ("Ctrl+U/K", "删至行首 / 行尾"),
        ("Ctrl+W", "删前一个词（Alt+B/F 按词移动）"),
        ("Ctrl+R", "历史搜索（过滤 + 选择填入）"),
        ("↑/↓", "多行内移动光标；首末行翻输入历史"),
    ] {
        lines.push(Line::from(vec![
            Span::raw("  "),
            Span::styled(format!("{:<12}", k), key),
            Span::styled(d, subtle),
        ]));
    }

    lines.push(Line::raw(""));
    lines.push(Line::from(Span::styled("界面", section)));
    for (k, d) in [
        ("Tab", "命令补全 / 切换知识库视图"),
        ("?", "打开本帮助"),
        ("⇧↑/↓ PgUp/Dn", "滚动聊天流"),
        ("鼠标拖选", "松开自动复制（OSC52 兜底）"),
        ("Ctrl+C", "复制选区 → 中止回复 → 退出"),
    ] {
        lines.push(Line::from(vec![
            Span::raw("  "),
            Span::styled(format!("{:<12}", k), key),
            Span::styled(d, subtle),
        ]));
    }

    lines.push(Line::raw(""));
    lines.push(Line::from(Span::styled("命令", section)));
    for c in super::super::commands::COMMANDS {
        lines.push(Line::from(vec![
            Span::raw("  "),
            Span::styled(format!("{:<13}", c.name), key),
            Span::styled(c.desc, subtle),
        ]));
    }

    lines.push(Line::raw(""));
    lines.push(Line::from(vec![
        Span::styled(" Esc/Enter/?", subtle),
        Span::raw(" 关闭"),
    ]));

    f.render_widget(Paragraph::new(lines), inner);
}

/// 渲染 / 命令补全浮层（贴在输入框正上方，实时按前缀过滤 COMMANDS）。
/// 选中项整行反色高亮；↑/jk 导航、Tab 补全到选中项、Enter 执行。
pub fn render_commands(f: &mut Frame, app: &App, input_area: Rect) {
    let cands = app.cmd_candidates();
    if cands.is_empty() {
        return;
    }

    let name_w = cands.iter().map(|c| c.name.len()).max().unwrap_or(0);
    // desc 可用宽：浮层不超过输入框宽（长描述截断加省略号，防止浮层撑爆窄终端）
    let avail = (input_area.width as usize).saturating_sub(name_w + 5);
    let desc_w = cands
        .iter()
        .map(|c| c.desc.chars().count().min(avail))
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
                Style::default().fg(theme::select_fg()).bg(theme::accent()).add_modifier(Modifier::BOLD),
                Style::default().fg(theme::select_fg()).bg(theme::accent()),
            )
        } else {
            (
                Style::default().fg(theme::text()),
                Style::default().fg(theme::subtle()),
            )
        };
        // 描述截断到统一列宽（按字符截，加省略号）
        let desc: String = if c.desc.chars().count() > desc_w {
            super::text::truncate_display(&c.desc, desc_w)
        } else {
            format!("{:<width$}", c.desc, width = desc_w)
        };
        let mut spans = vec![
            Span::raw(" "),
            Span::styled(format!("{:<width$}", c.name, width = name_w), name_style),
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

/// /agents：子 agent 全景（主 agent + 子 agent + 后台 bash）。
/// 主 agent 与 bash 只展示；子 agent 可选中（Enter 看过程、d 取消）
fn render_agents(f: &mut Frame, app: &App) {
    let area = super::layout::centered_rect(72, 70, f.area());
    f.render_widget(Clear, area);

    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme::accent()))
        .title(Line::from(vec![
            Span::raw(" "),
            Span::styled("子 agent", Style::default().fg(theme::accent()).add_modifier(Modifier::BOLD)),
            Span::styled("  /agents", Style::default().fg(theme::subtle())),
            Span::raw(" "),
        ]));
    let inner = block.inner(area);
    f.render_widget(block, area);

    let subtle = Style::default().fg(theme::subtle());
    let mut lines: Vec<Line> = Vec::new();

    let Some(roster) = app.sub_agents.roster.as_ref() else {
        lines.push(Line::from(Span::styled("  加载中…", subtle)));
        f.render_widget(Paragraph::new(lines), inner);
        return;
    };

    // 主 agent（不可选）
    lines.push(Line::from(vec![
        Span::styled("  ●", Style::default().fg(theme::accent())),
        Span::raw(" 主 agent  "),
        Span::styled(
            format!("[{}]", roster.main_agent.status),
            Style::default().fg(theme::text()).add_modifier(Modifier::BOLD),
        ),
    ]));

    // 子 agent（可选列表）
    lines.push(Line::raw(""));
    lines.push(Line::from(Span::styled(
        " 子 agent",
        Style::default().fg(theme::accent()).add_modifier(Modifier::BOLD),
    )));
    let sub_agents = app.sub_agents.sub_agents();
    if sub_agents.is_empty() {
        lines.push(Line::from(Span::styled("   （无）", subtle)));
    } else {
        for (i, e) in sub_agents.iter().enumerate() {
            let selected = i == app.sub_agents.selected;
            let marker = if selected { "● " } else { "  " };
            let style = if selected {
                Style::default().fg(theme::text()).add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(theme::inactive())
            };
            let status_style = match e.status.as_str() {
                "running" => Style::default().fg(theme::accent()),
                "idle" => Style::default().fg(theme::text()),
                _ => subtle,
            };
            lines.push(Line::from(vec![
                Span::styled(marker, Style::default().fg(theme::accent())),
                Span::styled(format!("[{}]", e.id), style),
                Span::raw("  "),
                Span::styled(&e.status, status_style),
                Span::raw("  "),
                Span::styled(&e.summary, subtle),
            ]));
        }
    }

    // 长任务（后台命令与持久进程；可选中——Enter 看输出、d 终止）
    if !roster.tasks.is_empty() {
        lines.push(Line::raw(""));
        lines.push(Line::from(Span::styled(
            " 长任务",
            Style::default().fg(theme::accent()).add_modifier(Modifier::BOLD),
        )));
        let subs_len = sub_agents.len();
        for (i, e) in roster.tasks.iter().enumerate() {
            let selected = subs_len + i == app.sub_agents.selected;
            let marker = if selected { "● " } else { "  " };
            let style = if selected {
                Style::default().fg(theme::text()).add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(theme::inactive())
            };
            lines.push(Line::from(vec![
                Span::styled(format!(" {marker}"), Style::default().fg(theme::accent())),
                Span::styled(format!("[{}]", e.id), style),
                Span::raw("  "),
                Span::styled(&e.status, subtle),
                Span::raw("  "),
                Span::styled(&e.summary, subtle),
            ]));
        }
    }

    lines.push(Line::raw(""));
    lines.push(Line::from(vec![
        Span::styled(" ↑↓", subtle),
        Span::raw(" 选择 "),
        Span::styled("Enter", subtle),
        Span::raw(" 看过程/输出 "),
        Span::styled("d", subtle),
        Span::raw(" 取消 "),
        Span::styled("Esc", subtle),
        Span::raw(" 关闭"),
    ]));

    f.render_widget(Paragraph::new(lines), inner);
}

/// 子 agent 二级视图：过程文本（存档投影 + 实时缓冲），尾部跟随最新
fn render_agent_detail(f: &mut Frame, app: &App) {
    let area = super::layout::centered_rect(80, 80, f.area());
    f.render_widget(Clear, area);

    let title_id = app.sub_agents.viewing.clone().unwrap_or_default();
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme::accent()))
        .title(Line::from(vec![
            Span::raw(" "),
            Span::styled("子 agent", Style::default().fg(theme::accent()).add_modifier(Modifier::BOLD)),
            Span::raw("  "),
            Span::styled(format!("[{title_id}]"), Style::default().fg(theme::subtle())),
            Span::raw(" "),
        ]));
    let inner = block.inner(area);
    f.render_widget(block, area);

    let subtle = Style::default().fg(theme::subtle());
    let text = app.sub_agents.viewing_text();
    let all_lines: Vec<&str> = text.lines().collect();
    // 尾部跟随最新：只显示浮层能容纳的最后 max_rows 行
    let max_rows = inner.height.saturating_sub(2).max(1) as usize;
    let start = all_lines.len().saturating_sub(max_rows);
    let mut lines: Vec<Line> = all_lines[start..].iter().map(|l| Line::raw(l.to_string())).collect();
    if text.is_empty() {
        lines.push(Line::from(Span::styled("  （暂无过程记录）", subtle)));
    }
    lines.push(Line::raw(""));
    lines.push(Line::from(vec![
        Span::styled(" Esc", subtle),
        Span::raw(" 返回全景"),
    ]));

    f.render_widget(Paragraph::new(lines), inner);
}

