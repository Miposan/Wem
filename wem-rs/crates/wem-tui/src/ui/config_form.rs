//! ConfigForm 渲染 — /config 模型配置表单（列表 / 编辑 / 选择 三类层）
//!
//! 状态机在 app/config_form.rs（按键与数据），本文件只画。
//! 选中行整行反色铺满（与命令补全浮层同一视觉语言）；编辑态行尾光标块。

use ratatui::{
    Frame,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Clear, Paragraph},
};

use super::theme;
use super::text::truncate_display;
use crate::app::config_form::{ConfigStage, FieldRow, ListRow};
use crate::app::App;

/// 渲染入口（/config 浮层）
pub fn render(f: &mut Frame, app: &App) {
    match app.config_form.stage {
        ConfigStage::List => render_list(f, app),
        ConfigStage::Edit => render_edit(f, app),
        ConfigStage::PickModel => render_pick(f, app, "拉取到的模型"),
        ConfigStage::PickDefault => render_pick(f, app, "选择默认模型"),
    }
}

// ─── 选中行视觉（整行反色铺满，对齐命令浮层）─────────────────

/// 选中态的前景/背景（accent 背景 + 反色文字）
fn sel_pair() -> (ratatui::style::Color, ratatui::style::Color) {
    (theme::select_fg(), theme::accent())
}

/// 组一行：selected 时全部 span 换成选中配色并补尾留白铺满
fn row_line<'a>(parts: Vec<Span<'a>>, selected: bool, editing: bool) -> Line<'a> {
    if !selected {
        return Line::from(parts);
    }
    let (fg, bg) = sel_pair();
    let style = Style::default().fg(fg).bg(bg).add_modifier(Modifier::BOLD);
    let mut spans: Vec<Span> = parts
        .into_iter()
        .map(|mut s| {
            s.style = style.patch(s.style);
            s
        })
        .collect();
    if editing {
        spans.push(Span::styled("▏", style));
    }
    spans.push(Span::styled(" ", style));
    Line::from(spans)
}

// ─── 列表页 ───────────────────────────────────────────────────

fn render_list(f: &mut Frame, app: &App) {
    let area = super::layout::centered_rect(64, 62, f.area());
    f.render_widget(Clear, area);
    // 标题带 dirty 标记：有未保存改动时显式提示（比右下角消息更醒目）
    let dirty_mark = if app.config_form.dirty {
        Span::styled("  ●未保存", Style::default().fg(theme::warning()).add_modifier(Modifier::BOLD))
    } else {
        Span::styled("", Style::default())
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme::accent()))
        .title(Line::from(vec![
            Span::raw(" "),
            Span::styled("模型配置", Style::default().fg(theme::accent()).add_modifier(Modifier::BOLD)),
            Span::styled("  /config", Style::default().fg(theme::subtle())),
            dirty_mark,
            Span::raw(" "),
        ]));
    let inner = block.inner(area);
    f.render_widget(block, area);

    let subtle = Style::default().fg(theme::subtle());
    let mut lines: Vec<Line> = Vec::new();

    // 默认模型行（列表第一项；Enter 进选择层）
    let dm = if app.config_form.default_model.is_empty() {
        "（未设置）".to_string()
    } else {
        app.config_form.default_model.clone()
    };
    lines.push(row_line(
        vec![
            Span::raw(" "),
            Span::styled("默认模型  ", Style::default().fg(theme::text()).add_modifier(Modifier::BOLD)),
            Span::styled(dm, Style::default().fg(theme::accent()).add_modifier(Modifier::BOLD)),
            Span::styled("   Enter 选择", subtle),
        ],
        app.config_form.list_row == ListRow::DefaultModel,
        false,
    ));
    lines.push(separator(inner.width));

    // provider 列表
    if app.config_form.providers.is_empty() {
        lines.push(Line::from(Span::styled("  （空）按 a 新增 provider", subtle)));
    }
    for (i, p) in app.config_form.providers.iter().enumerate() {
        let selected = app.config_form.list_row == ListRow::Provider(i);
        let mut parts = vec![Span::raw(" ")];
        // id 粗体 + name 弱色；无 name 只显示 id
        parts.push(Span::styled(
            p.id.clone(),
            Style::default().fg(theme::text()).add_modifier(Modifier::BOLD),
        ));
        if !p.name.is_empty() && p.name != p.id {
            parts.push(Span::styled(format!("  {}", p.name), Style::default().fg(theme::subtle())));
        }
        // 右侧信息列（模型数 + 协议），弱色右对齐靠间距撑开
        parts.push(Span::styled(
            format!("  {} 模型 · {}", p.models.len(), p.wire),
            Style::default().fg(theme::subtle()),
        ));
        lines.push(row_line(parts, selected, false));
    }

    lines.push(separator(inner.width));
    if let Some(msg) = &app.config_form.message {
        let is_ok = msg.starts_with("✓");
        let color = if is_ok { theme::success() } else { theme::error() };
        lines.push(Line::from(Span::styled(format!(" {msg}"), Style::default().fg(color))));
        lines.push(Line::raw(""));
    }
    lines.push(hints_line(&[
        ("Enter", "进入"), ("a", "新增"), ("d", "删除"),
        ("s", "保存"), ("Esc", "退出"),
    ]));
    f.render_widget(Paragraph::new(lines), inner);
}

// ─── 编辑页 ───────────────────────────────────────────────────

fn render_edit(f: &mut Frame, app: &App) {
    let area = super::layout::centered_rect(70, 70, f.area());
    f.render_widget(Clear, area);
    let pi = match app.config_form.list_row {
        ListRow::Provider(i) => i,
        ListRow::DefaultModel => return,
    };
    let Some(p) = app.config_form.providers.get(pi) else { return };
    let title = if p.id.is_empty() { "新 provider".to_string() } else { p.id.clone() };
    let dirty_mark = if app.config_form.dirty {
        Span::styled("  ●未保存", Style::default().fg(theme::warning()).add_modifier(Modifier::BOLD))
    } else {
        Span::styled("", Style::default())
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme::accent()))
        .title(Line::from(vec![
            Span::raw(" "),
            Span::styled(format!("配置 {title}"), Style::default().fg(theme::accent()).add_modifier(Modifier::BOLD)),
            Span::styled("  Esc 返回列表", Style::default().fg(theme::subtle())),
            dirty_mark,
            Span::raw(" "),
        ]));
    let inner = block.inner(area);
    f.render_widget(block, area);

    let subtle = Style::default().fg(theme::subtle());
    let label_w = 10;
    let value_w = inner.width as usize - label_w - 4;
    let mut lines: Vec<Line> = Vec::new();

    // ── 字段区（标签固定显示宽度，值左对齐；选中整行高亮）──
    // 编辑态显示编辑缓冲（打字即时可见），导航态显示存储值。
    // 标签补空格按显示宽度算（中文一字两列，按字符数补会参差不齐）
    let field = |row: FieldRow, label: &str, value: &str, note: Option<&str>, lines: &mut Vec<Line>| {
        let selected = app.config_form.field == row;
        let editing = selected && app.config_form.editing.is_some();
        let display = if editing {
            format!("{}▏", app.config_form.editing.clone().unwrap_or_default())
        } else {
            value.to_string()
        };
        let pad = label_w.saturating_sub(unicode_width::UnicodeWidthStr::width(label));
        let mut parts = vec![
            Span::raw(" "),
            Span::styled(format!("{label}{}", " ".repeat(pad)), Style::default().fg(theme::subtle())),
            Span::styled(truncate_display(&display, value_w), Style::default().fg(theme::text())),
        ];
        if let Some(n) = note {
            parts.push(Span::styled(format!("  {n}"), subtle));
        }
        lines.push(row_line(parts, selected, editing));
    };

    field(FieldRow::Id, "标识", &p.id, if p.id_locked { Some("已锁定") } else { Some("必填") }, &mut lines);
    field(FieldRow::Name, "显示名", &p.name, None, &mut lines);
    field(FieldRow::Wire, "协议", &p.wire, Some("←→ 切换"), &mut lines);
    field(FieldRow::BaseUrl, "接口地址", &p.base_url, None, &mut lines);
    let key_note = if wem_protocol::config::is_masked_key(&p.api_key) {
        Some("已保存（Enter 输入新值）")
    } else if p.api_key.is_empty() {
        Some("未设置（清空=用环境变量）")
    } else {
        Some("新值")
    };
    field(FieldRow::ApiKey, "API key", &p.api_key, key_note, &mut lines);

    // ── 模型区 ──
    lines.push(separator(inner.width));
    lines.push(Line::raw(""));
    lines.push(Line::from(Span::styled(
        "  模型列表",
        Style::default().fg(theme::accent()).add_modifier(Modifier::BOLD),
    )));
    if p.models.is_empty() {
        lines.push(Line::from(Span::styled("    （空）按 r 从服务商拉取", subtle)));
    }
    for (i, m) in p.models.iter().enumerate() {
        let selected = app.config_form.field == FieldRow::Model(i);
        let editing = selected && app.config_form.editing.is_some();
        // 编辑态显示编辑缓冲（打字即时可见），导航态显示存储值
        let display = if editing {
            format!("{}▏", app.config_form.editing.clone().unwrap_or_default())
        } else {
            m.id.clone()
        };
        let mut parts = vec![
            Span::raw("  "),
            Span::styled(truncate_display(&display, value_w), Style::default().fg(theme::text())),
        ];
        // 视觉开关徽标（开启 = 绿底反差；空格切换）
        if m.vision {
            parts.push(Span::styled("  ◉视觉", Style::default().fg(theme::select_fg()).bg(theme::success()).add_modifier(Modifier::BOLD)));
        } else {
            parts.push(Span::styled("  ○视觉", subtle));
        }
        lines.push(row_line(parts, selected, editing));

        // 上下文窗口行（模型能力声明，第二个导航位）
        let ctx_selected = app.config_form.field == FieldRow::ModelCtx(i);
        let ctx_editing = ctx_selected && app.config_form.editing.is_some();
        let ctx_display = if ctx_editing {
            format!("{}▏", app.config_form.editing.clone().unwrap_or_default())
        } else {
            m.ctx.map(|c| c.to_string()).unwrap_or_else(|| "默认".into())
        };
        lines.push(row_line(
            vec![
                Span::raw("    "),
                Span::styled(format!("{:<width$}", "上下文", width = label_w), Style::default().fg(theme::subtle())),
                Span::styled(truncate_display(&ctx_display, value_w), Style::default().fg(theme::text())),
                Span::styled("  Enter 输入 token 数，留空=默认", subtle),
            ],
            ctx_selected,
            ctx_editing,
        ));
    }
    let add_sel = app.config_form.field == FieldRow::AddModel;
    lines.push(row_line(
        vec![Span::raw("  "), Span::styled("＋ 添加模型", subtle)],
        add_sel,
        false,
    ));

    lines.push(separator(inner.width));
    lines.push(Line::raw(""));
    if let Some(msg) = &app.config_form.message {
        let color = if msg.starts_with("✓") { theme::success() } else { theme::error() };
        lines.push(Line::from(Span::styled(format!(" {msg}"), Style::default().fg(color))));
        lines.push(Line::raw(""));
    }
    // 操作提示分层：主操作（保存/拉取）粗体强调，次操作弱化
    let mut hint_spans: Vec<Span> = vec![Span::raw(" ")];
    let mut push_hint = |key: &'static str, desc: &'static str, primary: bool| {
        if !hint_spans.is_empty() && hint_spans.len() > 1 {
            hint_spans.push(Span::raw("  "));
        }
        let style = if primary {
            Style::default().fg(theme::accent()).add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(theme::subtle())
        };
        hint_spans.push(Span::styled(key, style));
        hint_spans.push(Span::styled(format!(" {desc}"), Style::default().fg(theme::subtle())));
    };
    push_hint("s", "保存", true);
    push_hint("r", "拉取", true);
    push_hint("Enter", "编辑", false);
    push_hint("←→", "协议", false);
    push_hint("d", "删模型", false);
    push_hint("Esc", "返回", false);
    lines.push(Line::from(hint_spans));
    f.render_widget(Paragraph::new(lines), inner);
}

// ─── 选择层（拉取结果 / 默认模型）─────────────────────────────

fn render_pick(f: &mut Frame, app: &App, title: &str) {
    let area = super::layout::centered_rect(58, 58, f.area());
    f.render_widget(Clear, area);
    let is_pick_model = app.config_form.stage == ConfigStage::PickModel;
    // 拉取结果层带上 provider 名（知道往哪个 provider 里加）
    let subtitle = if is_pick_model {
        match app.config_form.list_row {
            ListRow::Provider(i) => app
                .config_form
                .providers
                .get(i)
                .map(|p| {
                    format!("{}（已有 {} 模型）", p.id, p.models.len())
                })
                .unwrap_or_default(),
            _ => String::new(),
        }
    } else {
        String::new()
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(theme::accent()))
        .title(Line::from(vec![
            Span::raw(" "),
            Span::styled(title, Style::default().fg(theme::accent()).add_modifier(Modifier::BOLD)),
            Span::styled(format!("  {subtitle}"), Style::default().fg(theme::subtle())),
            Span::raw(" "),
        ]));
    let inner = block.inner(area);
    f.render_widget(block, area);

    let subtle = Style::default().fg(theme::subtle());
    let mut lines: Vec<Line> = Vec::new();

    // PickModel：已在表单里的标 ✓（拉来的和手加的共存）
    let added: Vec<String> = match (is_pick_model, app.config_form.list_row) {
        (true, ListRow::Provider(i)) => app
            .config_form
            .providers
            .get(i)
            .map(|p| p.models.iter().map(|m| m.id.clone()).collect())
            .unwrap_or_default(),
        _ => Vec::new(),
    };

    // 过滤行（对齐 Session 浮层：字符输入即时过滤；空 = 全部）
    let visible = app.config_form.filtered_pick_items();
    if app.config_form.pick_items.is_empty() {
        lines.push(Line::from(Span::styled("  （空）", subtle)));
    } else {
        lines.push(Line::from(vec![
            Span::styled(" /", Style::default().fg(theme::subtle())),
            Span::styled(app.config_form.pick_filter.clone(), Style::default().fg(theme::accent())),
            Span::styled(format!("  过滤（{} 项）", visible.len()), Style::default().fg(theme::subtle())),
        ]));
        lines.push(Line::raw(""));
    }

    if visible.is_empty() && !app.config_form.pick_items.is_empty() {
        lines.push(Line::from(Span::styled("  无匹配", subtle)));
    }
    for (i, id) in visible.iter().enumerate() {
        let selected = i == app.config_form.pick_selected;
        let mut parts = vec![
            Span::raw(" "),
            // 默认模型层：当前默认项加 ● 标记
            if !is_pick_model && *id == app.config_form.default_model {
                Span::styled("● ", Style::default().fg(theme::accent()))
            } else {
                Span::raw("  ")
            },
            Span::styled(id.to_string(), Style::default().fg(theme::text())),
        ];
        if is_pick_model && added.contains(&id.to_string()) {
            parts.push(Span::styled("  ✓ 已添加", Style::default().fg(theme::success())));
        }
        lines.push(row_line(parts, selected, false));
    }

    lines.push(separator(inner.width));
    let hint = if is_pick_model {
        ("Enter", "添加")
    } else {
        ("Enter", "选定")
    };
    lines.push(hints_line(&[hint, ("字符", "过滤"), ("Esc", "返回")]));
    f.render_widget(Paragraph::new(lines), inner);
}

// ─── 共享 ─────────────────────────────────────────────────────

/// 分隔线（占满内宽）
fn separator(width: u16) -> Line<'static> {
    Line::from(Span::styled(
        "─".repeat(width.saturating_sub(2) as usize),
        Style::default().fg(theme::inactive()),
    ))
}

/// 提示行：key 加粗 + desc 弱色
fn hints_line(items: &[(&str, &str)]) -> Line<'static> {
    let mut spans: Vec<Span> = vec![Span::raw(" ")];
    for (i, (k, d)) in items.iter().enumerate() {
        if i > 0 {
            spans.push(Span::raw(" "));
        }
        spans.push(Span::styled(
            k.to_string(),
            Style::default().fg(theme::subtle()).add_modifier(Modifier::BOLD),
        ));
        spans.push(Span::styled(format!(" {d}"), Style::default().fg(theme::subtle())));
    }
    Line::from(spans)
}

