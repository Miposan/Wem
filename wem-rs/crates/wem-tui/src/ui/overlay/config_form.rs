//! ConfigForm 渲染 — /config 配置表单（列表 / provider 编辑 / MCP 编辑 / 选择）
//!
//! 状态机在 app/overlay/config_form.rs（按键与数据），本文件只画。
//! 选中行整行反色铺满（与命令补全浮层同一视觉语言）；编辑态行尾光标块。

use ratatui::{
    Frame,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Clear, Paragraph},
};

use crate::app::App;
use crate::app::overlay::config_form::{
    ConfigStage, FieldRow, ListRow, McpField, McpList, mcp_fields, mcp_list_label,
};
use crate::ui::base::text::{fill_bg, pad_to_width, truncate_width};
use crate::ui::base::theme;

/// 渲染入口（/config 浮层）
pub fn render(f: &mut Frame, app: &App) {
    // 整页视图（与上下文页同一待遇）：先清全屏，四层视图内切换
    f.render_widget(Clear, f.area());
    match app.config_form.stage {
        ConfigStage::List => render_list(f, app),
        ConfigStage::Edit => render_edit(f, app),
        ConfigStage::McpEdit => render_mcp_edit(f, app),
        ConfigStage::PickModel => render_pick(f, app, "拉取到的模型"),
        ConfigStage::PickMcpShape => render_pick(f, app, "MCP server 形态"),
        ConfigStage::PickDefault => render_pick(f, app, "选择默认模型"),
    }
}

// ─── 选中行视觉（整行反色铺满，对齐命令浮层）─────────────────

/// 选中态的前景/背景（accent 背景 + 反色文字）
fn sel_pair() -> (ratatui::style::Color, ratatui::style::Color) {
    (theme::on_accent(), theme::accent())
}

/// 组一行：selected 时全部 span 换成选中配色并补尾留白铺满
fn row_line(
    parts: Vec<Span<'static>>,
    selected: bool,
    editing: bool,
    width: usize,
) -> Line<'static> {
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
    let mut line = Line::from(spans);
    // 铺满到内容宽（与用户消息块 / 工具卡同一套 fill_bg）：此前只补一个空格，
    // 行尾没铺到边框，同一个「选中行」概念在两处长得不一样
    fill_bg(&mut line, width, bg);
    line
}

// ─── 列表页 ───────────────────────────────────────────────────

fn render_list(f: &mut Frame, app: &App) {
    let area = f.area();
    f.render_widget(Clear, area);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(ratatui::widgets::BorderType::Rounded)
        .border_style(Style::default().fg(theme::accent()))
        .title(Line::from(vec![
            Span::raw(" "),
            Span::styled(
                "模型配置",
                Style::default()
                    .fg(theme::accent())
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled("  /config", Style::default().fg(theme::subtle())),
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
            Span::styled(
                "默认模型  ",
                Style::default()
                    .fg(theme::text())
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                dm,
                Style::default()
                    .fg(theme::accent())
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled("   Enter 选择", subtle),
        ],
        app.config_form.list_row == ListRow::DefaultModel,
        false,
        inner.width as usize,
    ));
    lines.push(separator(inner.width));

    // provider 列表
    if app.config_form.providers.is_empty() {
        lines.push(Line::from(Span::styled(
            "  （空）按 a 新增 provider",
            subtle,
        )));
    }
    for (i, p) in app.config_form.providers.iter().enumerate() {
        let selected = app.config_form.list_row == ListRow::Provider(i);
        let deleting = selected && app.config_form.delete_confirm_live();
        let mut parts = vec![Span::raw(" ")];
        // id 粗体 + name 弱色；无 name 只显示 id
        parts.push(Span::styled(
            p.id.clone(),
            Style::default()
                .fg(theme::text())
                .add_modifier(Modifier::BOLD),
        ));
        if !p.name.is_empty() && p.name != p.id {
            parts.push(Span::styled(
                format!("  {}", p.name),
                Style::default().fg(theme::subtle()),
            ));
        }
        // 右侧信息列（模型数 + 协议）。删除确认时这句让位给确认句——两个都
        // 塞在行尾会顶出边框，确认句被裁掉就等于没有确认
        if deleting {
            parts.push(Span::raw("  再按 d 确认删除"));
        } else {
            parts.push(Span::styled(
                format!("  {} 模型 · {}", p.models.len(), p.wire),
                Style::default().fg(theme::subtle()),
            ));
        }
        lines.push(row_line(parts, selected, false, inner.width as usize));
    }

    lines.push(separator(inner.width));

    // ── MCP server 一节：名字 + 形态 + 连什么；连不上的把原因画在下一行 ──
    // 一行放不下那么长，留 4 列给行首缩进与两处间隔
    let mcp_value_w = (inner.width as usize).saturating_sub(4);
    for (i, server) in app.config_form.mcp_servers.iter().enumerate() {
        let selected = app.config_form.list_row == ListRow::Mcp(i);
        let deleting = selected && app.config_form.delete_confirm_live();
        let mut parts = vec![
            Span::raw(" "),
            Span::styled(
                server.name.clone(),
                Style::default()
                    .fg(theme::text())
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(format!("  {}", server.shape.label()), subtle),
        ];
        // 连什么（长串）让位给删除确认句，理由同上
        if deleting {
            parts.push(Span::raw("  再按 d 确认删除"));
        } else {
            parts.push(Span::styled(
                format!("  {}", truncate_width(&server.endpoint(), mcp_value_w)),
                Style::default().fg(theme::subtle()),
            ));
        }
        lines.push(row_line(parts, selected, false, inner.width as usize));
        // 失败原因只对没连上的 server 占位（agent.mcp.status 只列它们）
        if let Some(reason) = app.config_form.mcp_failures.get(&server.name) {
            lines.push(Line::from(vec![
                Span::raw("   "),
                Span::styled("✗ 未连上：", Style::default().fg(theme::error())),
                Span::styled(
                    truncate_width(reason, mcp_value_w),
                    Style::default().fg(theme::error()),
                ),
            ]));
        }
    }
    lines.push(row_line(
        vec![Span::raw("  "), Span::styled("＋ 新增 MCP server", subtle)],
        app.config_form.list_row == ListRow::AddMcp,
        false,
        inner.width as usize,
    ));

    lines.extend(footer(app, inner.width));
    lines.push(crate::ui::shell::hints::edit_line(
        crate::ui::shell::hints::overlay(app),
        app.config_form.dirty,
    ));
    f.render_widget(Paragraph::new(lines), inner);
}

// ─── 编辑页 ───────────────────────────────────────────────────

fn render_edit(f: &mut Frame, app: &App) {
    // 高度吃满；宽度封顶 120 列居中——超宽屏上 300 列的输入行没法看
    let mut area = f.area();
    if area.width > 120 {
        let excess = area.width - 120;
        area.x += excess / 2;
        area.width = 120;
    }
    f.render_widget(Clear, area);
    let pi = match app.config_form.list_row {
        ListRow::Provider(i) => i,
        ListRow::DefaultModel | ListRow::Mcp(_) | ListRow::AddMcp => return,
    };
    let Some(p) = app.config_form.providers.get(pi) else {
        return;
    };
    let title = if p.id.is_empty() {
        "新 provider".to_string()
    } else {
        p.id.clone()
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(ratatui::widgets::BorderType::Rounded)
        .border_style(Style::default().fg(theme::accent()))
        .title(Line::from(vec![
            Span::raw(" "),
            Span::styled(
                format!("配置 {title}"),
                Style::default()
                    .fg(theme::accent())
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled("  Esc 返回列表", Style::default().fg(theme::subtle())),
            Span::raw(" "),
        ]));
    let inner = block.inner(area);
    f.render_widget(block, area);

    let subtle = Style::default().fg(theme::subtle());
    let label_w = 10;
    // 饱和减法：窄终端下（卡片 70% 宽）原写法 usize 下溢，debug 直接 panic
    let value_w = (inner.width as usize).saturating_sub(label_w + 4);
    let mut lines: Vec<Line> = Vec::new();

    // ── 字段区（标签固定显示宽度，值左对齐；选中整行高亮）──
    // 编辑态显示编辑缓冲（打字即时可见），导航态显示存储值。
    // 标签补空格按显示宽度算（中文一字两列，按字符数补会参差不齐）
    let field =
        |row: FieldRow, label: &str, value: &str, note: Option<&str>, lines: &mut Vec<Line>| {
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
                Span::styled(
                    format!("{label}{}", " ".repeat(pad)),
                    Style::default().fg(theme::subtle()),
                ),
                Span::styled(
                    truncate_width(&display, value_w),
                    Style::default().fg(theme::text()),
                ),
            ];
            if let Some(n) = note {
                parts.push(Span::styled(format!("  {n}"), subtle));
            }
            lines.push(row_line(parts, selected, editing, inner.width as usize));
        };

    field(
        FieldRow::Id,
        "标识",
        &p.id,
        if p.id_locked {
            Some("已锁定")
        } else {
            Some("必填")
        },
        &mut lines,
    );
    field(FieldRow::Name, "显示名", &p.name, None, &mut lines);
    field(FieldRow::Wire, "协议", &p.wire, Some("←→ 切换"), &mut lines);
    field(FieldRow::BaseUrl, "接口地址", &p.base_url, None, &mut lines);
    let key_note = if p
        .api_key
        .starts_with(wem_protocol::settings::MASKED_KEY_PREFIX)
    {
        Some("已保存（Enter 输入新值）")
    } else if p.api_key.is_empty() {
        Some("未设置（清空=用环境变量）")
    } else {
        Some("新值")
    };
    field(
        FieldRow::ApiKey,
        "API key",
        &p.api_key,
        key_note,
        &mut lines,
    );

    // ── 模型区 ──
    lines.push(separator(inner.width));
    lines.push(Line::raw(""));
    lines.push(Line::from(Span::styled(
        "  模型列表",
        Style::default()
            .fg(theme::accent())
            .add_modifier(Modifier::BOLD),
    )));
    if p.models.is_empty() {
        lines.push(Line::from(Span::styled(
            "    （空）按 r 从服务商拉取",
            subtle,
        )));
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
            Span::styled(
                truncate_width(&display, value_w),
                Style::default().fg(theme::text()),
            ),
        ];
        // 视觉开关徽标（开启 = 绿底反差；空格切换）
        if m.vision {
            parts.push(Span::styled(
                "  ◉视觉",
                Style::default()
                    .fg(theme::select_fg())
                    .bg(theme::success())
                    .add_modifier(Modifier::BOLD),
            ));
        } else {
            parts.push(Span::styled("  ○视觉", subtle));
        }
        lines.push(row_line(parts, selected, editing, inner.width as usize));

        // 上下文窗口行（模型能力声明，第二个导航位）
        let ctx_selected = app.config_form.field == FieldRow::ModelCtx(i);
        let ctx_editing = ctx_selected && app.config_form.editing.is_some();
        let ctx_display = if ctx_editing {
            format!("{}▏", app.config_form.editing.clone().unwrap_or_default())
        } else {
            m.ctx
                .map(|c| c.to_string())
                .unwrap_or_else(|| "默认".into())
        };
        lines.push(row_line(
            vec![
                Span::raw("    "),
                Span::styled(
                    pad_to_width("上下文", label_w),
                    Style::default().fg(theme::subtle()),
                ),
                Span::styled(
                    truncate_width(&ctx_display, value_w),
                    Style::default().fg(theme::text()),
                ),
                Span::styled("  Enter 输入 token 数，留空=默认", subtle),
            ],
            ctx_selected,
            ctx_editing,
            inner.width as usize,
        ));
    }
    let add_sel = app.config_form.field == FieldRow::AddModel;
    lines.push(row_line(
        vec![Span::raw("  "), Span::styled("＋ 添加模型", subtle)],
        add_sel,
        false,
        inner.width as usize,
    ));

    lines.extend(footer(app, inner.width));
    // 键位条目与提示表同源（hints::overlay）：编辑页的键要带「已改动需要保存」
    // 的高亮，排版交给 hints::edit_line
    lines.push(crate::ui::shell::hints::edit_line(
        crate::ui::shell::hints::overlay(app),
        app.config_form.dirty,
    ));
    f.render_widget(Paragraph::new(lines), inner);
}

// ─── MCP server 编辑页 ────────────────────────────────────────

fn render_mcp_edit(f: &mut Frame, app: &App) {
    let mut area = f.area();
    if area.width > 120 {
        let excess = area.width - 120;
        area.x += excess / 2;
        area.width = 120;
    }
    f.render_widget(Clear, area);
    let mi = match app.config_form.list_row {
        ListRow::Mcp(i) => i,
        ListRow::DefaultModel | ListRow::Provider(_) | ListRow::AddMcp => return,
    };
    let Some(server) = app.config_form.mcp_servers.get(mi) else {
        return;
    };
    let title = if server.name.is_empty() {
        "新 MCP server".to_string()
    } else {
        server.name.clone()
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(ratatui::widgets::BorderType::Rounded)
        .border_style(Style::default().fg(theme::accent()))
        .title(Line::from(vec![
            Span::raw(" "),
            Span::styled(
                format!("配置 MCP {title}"),
                Style::default()
                    .fg(theme::accent())
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled("  Esc 返回列表", Style::default().fg(theme::subtle())),
            Span::raw(" "),
        ]));
    let inner = block.inner(area);
    f.render_widget(block, area);

    let subtle = Style::default().fg(theme::subtle());
    let label_w = 10;
    let value_w = (inner.width as usize).saturating_sub(label_w + 4);
    let mut lines: Vec<Line> = Vec::new();

    // 字段顺序与按键导航同源（mcp_fields）：同一个列表在两处各排一遍必漂移
    for field in mcp_fields(server) {
        let selected = app.config_form.mcp_field == field;
        let editing = selected && app.config_form.editing.is_some();
        let (label, note) = match field {
            // 「＋ 添加」行不是文本位：一个 ＋ 加「添加什么」就够
            McpField::Add(which) => {
                lines.push(row_line(
                    vec![
                        Span::raw("  "),
                        Span::styled(format!("＋ 添加{}", mcp_list_label(which)), subtle),
                    ],
                    selected,
                    false,
                    inner.width as usize,
                ));
                continue;
            }
            McpField::Name => ("名字", Some("必填")),
            McpField::Shape => ("形态", Some("←→ 切换")),
            McpField::Command => ("命令", Some("必填")),
            McpField::Url => ("地址", Some("必填，http:// 或 https://")),
            // 一行一条：参数原样一行一个，环境变量与请求头写 KEY=VALUE
            McpField::Row(which, i) => (
                if i == 0 { mcp_list_label(which) } else { "" },
                match (i, which) {
                    (0, McpList::Args) => Some("一行一个"),
                    (0, McpList::Env | McpList::Headers) => Some("KEY=VALUE"),
                    _ => None,
                },
            ),
        };
        let mut display = app.config_form.mcp_value();
        if editing {
            display.push('▏');
        }
        let mut parts = vec![
            Span::raw(" "),
            Span::styled(
                pad_to_width(label, label_w),
                Style::default().fg(theme::subtle()),
            ),
            Span::styled(
                truncate_width(&display, value_w),
                Style::default().fg(theme::text()),
            ),
        ];
        if let Some(note) = note {
            parts.push(Span::styled(format!("  {note}"), subtle));
        }
        lines.push(row_line(parts, selected, editing, inner.width as usize));
    }

    lines.extend(footer(app, inner.width));
    // 密文行（值已被 daemon 打码）上，Enter 的语义是不改就保持——键位行
    // 补一句说明，用户不必拿真 key 去试
    lines.push(crate::ui::shell::hints::mcp_edit_line(
        crate::ui::shell::hints::overlay(app),
        app.config_form.dirty,
        app.config_form.mcp_field_masked(),
    ));
    f.render_widget(Paragraph::new(lines), inner);
}

// ─── 选择层（拉取结果 / 形态 / 默认模型）──────────────────────

fn render_pick(f: &mut Frame, app: &App, title: &str) {
    let area = crate::ui::base::layout::centered_rect(58, 58, f.area());
    f.render_widget(Clear, area);
    let is_pick_model = app.config_form.stage == ConfigStage::PickModel;
    // 只有默认模型层有「当前值」的概念；其余选择层（拉取结果 / 形态）没有
    let marks_default = app.config_form.stage == ConfigStage::PickDefault;
    // 拉取结果层带上 provider 名（知道往哪个 provider 里加）
    let subtitle = if is_pick_model {
        match app.config_form.list_row {
            ListRow::Provider(i) => app
                .config_form
                .providers
                .get(i)
                .map(|p| format!("{}（已有 {} 模型）", p.id, p.models.len()))
                .unwrap_or_default(),
            _ => String::new(),
        }
    } else {
        String::new()
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(ratatui::widgets::BorderType::Rounded)
        .border_style(Style::default().fg(theme::accent()))
        .title(Line::from(vec![
            Span::raw(" "),
            Span::styled(
                title,
                Style::default()
                    .fg(theme::accent())
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!("  {subtitle}"),
                Style::default().fg(theme::subtle()),
            ),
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

    // 过滤行：字符输入即时过滤，空值展示全部
    let visible = app.config_form.filtered_pick_items();
    if app.config_form.pick_items.is_empty() {
        lines.push(Line::from(Span::styled("  （空）", subtle)));
    } else {
        lines.push(Line::from(vec![
            Span::styled(" /", Style::default().fg(theme::subtle())),
            Span::styled(
                app.config_form.pick_filter.clone(),
                Style::default().fg(theme::accent()),
            ),
            Span::styled(
                format!("  过滤（{} 项）", visible.len()),
                Style::default().fg(theme::subtle()),
            ),
        ]));
        lines.push(Line::raw(""));
    }

    if visible.is_empty() && !app.config_form.pick_items.is_empty() {
        lines.push(Line::from(Span::styled("  无匹配", subtle)));
    }
    // 可见窗口：选中项跟着滚——列表比卡片高长时，Enter「添加 / 选定」
    // 不该作用在看不见的行上（与会话 / 历史 / 快照列表同一套 window_start）
    let list_rows = (inner.height as usize)
        .saturating_sub(lines.len())
        .saturating_sub(2) // 尾部：分隔线 + 键位提示
        .max(1);
    let start = crate::ui::overlay::picker::window_start(
        app.config_form.pick_selected,
        visible.len(),
        list_rows,
    );
    for (i, id) in visible.iter().enumerate().skip(start).take(list_rows) {
        let selected = i == app.config_form.pick_selected;
        let mut parts = vec![
            Span::raw(" "),
            // 默认模型层：当前默认项加 ● 标记
            if marks_default && *id == app.config_form.default_model {
                Span::styled("● ", Style::default().fg(theme::accent()))
            } else {
                Span::raw("  ")
            },
            Span::styled(id.to_string(), Style::default().fg(theme::text())),
        ];
        if is_pick_model && added.contains(&id.to_string()) {
            parts.push(Span::styled(
                "  ✓ 已添加",
                Style::default().fg(theme::success()),
            ));
        }
        lines.push(row_line(parts, selected, false, inner.width as usize));
    }

    lines.push(separator(inner.width));

    lines.push(crate::ui::shell::hints::line(
        crate::ui::shell::hints::overlay(app),
    ));
    f.render_widget(Paragraph::new(lines), inner);
}

// ─── 共享 ─────────────────────────────────────────────────────

/// 三张配置页（列表 / provider 编辑 / MCP 编辑）共用的尾部上半：分隔线、这次
/// 操作的回报、未保存常驻提示。
///
/// 未保存单独占一行，不是靠回报句：回报被下一次操作清掉，而「还没保存」一直
/// 成立——填完直接 Esc 回列表走人的用户，只有这一行还在提醒他
fn footer(app: &App, width: u16) -> Vec<Line<'static>> {
    let mut lines = vec![separator(width)];
    if let Some(msg) = &app.config_form.message {
        // 配色约定：✓ 成功 / ✗ 错误 / 其余是操作信息（常色）——此前除 ✓
        // 外一律标红，把「正在拉取…」「协议 → chat」这类正常提示当失败
        let color = if msg.starts_with('✓') {
            theme::success()
        } else if msg.starts_with('✗') {
            theme::error()
        } else {
            theme::text()
        };
        lines.push(Line::from(Span::styled(
            format!(" {msg}"),
            Style::default().fg(color),
        )));
    }
    if app.config_form.dirty {
        lines.push(Line::from(Span::styled(
            " 未保存 · 按 s 保存",
            Style::default()
                .fg(theme::warning())
                .add_modifier(Modifier::BOLD),
        )));
    }
    lines.push(Line::raw(""));
    lines
}

/// 分隔线（占满内宽）
fn separator(width: u16) -> Line<'static> {
    Line::from(Span::styled(
        "─".repeat(width.saturating_sub(2) as usize),
        Style::default().fg(theme::inactive()),
    ))
}

#[cfg(test)]
mod tests {
    use crossterm::event::KeyCode;

    use super::*;
    use crate::app::OverlayKind;
    use crate::app::overlay::config_form::{
        ListRow, McpField, McpList, McpServerForm, McpShape, from_json,
    };
    use crate::test_support::{key, test_app};

    /// 画一帧整屏，把内容按行拼起来（与其它浮层的渲染断言同一套办法）
    fn draw(app: &mut App, width: u16, height: u16) -> String {
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| crate::ui::render(frame, app))
            .unwrap();
        let buffer = terminal.backend().buffer();
        (0..buffer.area.height)
            .map(|y| {
                (0..buffer.area.width)
                    .map(|x| buffer[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// 断行与空格无关：中文宽度、行首缩进、右对齐都可能在中间插空格
    fn flat(text: &str) -> String {
        text.chars().filter(|c| !c.is_whitespace()).collect()
    }

    /// MCP 一节要能读出「名字 + 形态 + 连什么」，连不上的那句原因画在下一行；
    /// 连上的不占位
    #[tokio::test]
    async fn mcp_section_shows_name_shape_and_failure_reason() {
        let mut app = test_app().await;
        app.picker.open(OverlayKind::Config);
        app.config_form = from_json(&serde_json::json!({
            "providers": [],
            "mcp_servers": [
                { "name": "github", "command": "npx", "args": ["-y", "mcp-github"] },
                { "name": "hosted", "url": "https://mcp.example.com/mcp" }
            ]
        }));
        app.config_form
            .mcp_failures
            .insert("hosted".into(), "连接超时".into());

        let text = flat(&draw(&mut app, 100, 30));
        assert!(text.contains("github"), "stdio server 要列出来: {text}");
        assert!(text.contains("stdio"), "形态要画出来: {text}");
        assert!(
            text.contains("npx-ymcp-github"),
            "stdio 显示命令与参数: {text}"
        );
        assert!(text.contains("hosted"), "HTTP server 要列出来: {text}");
        assert!(text.contains("http"), "形态要画出来: {text}");
        assert!(
            text.contains("https://mcp.example.com/mcp"),
            "HTTP 显示地址: {text}"
        );
        assert!(
            text.contains("未连上：连接超时"),
            "失败原因要点名画出来: {text}"
        );
        assert_eq!(
            text.matches("未连上").count(),
            1,
            "连上的 server 不占失败原因的位置: {text}"
        );
        assert!(text.contains("＋新增MCPserver"), "新增入口要画出来: {text}");
    }

    /// 编辑页的标签跟着形态走：stdio 有命令 / 参数 / 环境变量，HTTP 有地址 /
    /// 请求头
    #[tokio::test]
    async fn mcp_edit_page_labels_follow_shape() {
        let mut app = test_app().await;
        app.picker.open(OverlayKind::Config);
        app.config_form = from_json(&serde_json::json!({ "providers": [] }));
        app.config_form.mcp_servers = vec![McpServerForm {
            name: "github".into(),
            command: "npx".into(),
            env: vec!["TOKEN=${T}".into()],
            ..McpServerForm::new(McpShape::Stdio)
        }];
        app.config_form.list_row = ListRow::Mcp(0);
        app.config_form.stage = ConfigStage::McpEdit;

        let stdio = flat(&draw(&mut app, 100, 30));
        for label in ["配置MCPgithub", "名字", "形态", "命令", "参数", "环境变量"] {
            assert!(stdio.contains(label), "stdio 编辑页缺「{label}」: {stdio}");
        }
        assert!(stdio.contains("KEY=VALUE"), "环境变量行怎么写: {stdio}");

        app.config_form.mcp_servers[0].shape = McpShape::Http;
        let http = flat(&draw(&mut app, 100, 30));
        for label in ["地址", "请求头"] {
            assert!(http.contains(label), "HTTP 编辑页缺「{label}」: {http}");
        }
        assert!(!http.contains("环境变量"), "HTTP 形态没有环境变量: {http}");
    }

    /// 有未保存改动时常驻一行「未保存 · 按 s 保存」，从编辑页 Esc 回列表也
    /// 不消失——回执式的消息会被下一次操作清掉，填完直接走人的用户会以为
    /// 已经存过了
    #[tokio::test]
    async fn unsaved_hint_stays_after_leaving_the_edit_page() {
        let mut app = test_app().await;
        app.picker.open(OverlayKind::Config);
        app.config_form = from_json(&serde_json::json!({ "providers": [] }));
        app.config_form.mcp_servers = vec![McpServerForm::new(McpShape::Stdio)];
        app.config_form.stage = ConfigStage::McpEdit;
        app.config_form.list_row = ListRow::Mcp(0);
        app.config_form.dirty = true;

        let edit = flat(&draw(&mut app, 100, 30));
        assert!(
            edit.contains("未保存·按s保存"),
            "编辑页要常驻未保存提示: {edit}"
        );

        // Esc 回列表：提示还在
        app.handle_key(key(KeyCode::Esc));
        assert_eq!(app.config_form.stage, ConfigStage::List);
        let list = flat(&draw(&mut app, 100, 30));
        assert!(
            list.contains("未保存·按s保存"),
            "Esc 回列表不清未保存提示: {list}"
        );
    }

    /// 列表页 d 的第一下把这一行变成「再按 d 确认删除」。确认句占掉右侧信息
    /// 位——两个都塞在行尾会顶出边框，被裁掉的确认等于没有确认
    #[tokio::test]
    async fn list_row_asks_for_a_second_d_before_deleting() {
        let mut app = test_app().await;
        app.picker.open(OverlayKind::Config);
        app.config_form = from_json(&serde_json::json!({ "providers": [] }));
        app.config_form.mcp_servers = vec![McpServerForm {
            name: "github".into(),
            command: "npx".into(),
            ..McpServerForm::new(McpShape::Stdio)
        }];
        app.config_form.list_row = ListRow::Mcp(0);

        assert!(
            !flat(&draw(&mut app, 100, 30)).contains("再按d确认删除"),
            "没按 d 之前不占位"
        );
        app.handle_key(key(KeyCode::Char('d')));
        let text = flat(&draw(&mut app, 100, 30));
        assert!(
            text.contains("再按d确认删除"),
            "第一下要明说再按一次: {text}"
        );
        assert!(!text.contains("npx"), "确认句占掉「连什么」的位置: {text}");
    }

    /// 光标停在密文行上：键位行要说清这一行的 Enter 是什么意思（不输入就是
    /// 保持旧值），普通行不占这位
    #[tokio::test]
    async fn masked_secret_row_explains_what_enter_does() {
        let mut app = test_app().await;
        app.picker.open(OverlayKind::Config);
        app.config_form = from_json(&serde_json::json!({ "providers": [] }));
        app.config_form.mcp_servers = vec![McpServerForm {
            name: "hosted".into(),
            url: "https://mcp.example.com/mcp".into(),
            headers: vec!["Authorization=***-key".into(), "X-Plain=1".into()],
            ..McpServerForm::new(McpShape::Http)
        }];
        app.config_form.stage = ConfigStage::McpEdit;
        app.config_form.list_row = ListRow::Mcp(0);
        app.config_form.mcp_field = McpField::Row(McpList::Headers, 0);

        let masked = flat(&draw(&mut app, 200, 30));
        assert!(
            masked.contains("值已打码：输入新值回车替换，直接回车保持不变"),
            "密文行要说清 Enter 的含义: {masked}"
        );

        app.config_form.mcp_field = McpField::Row(McpList::Headers, 1);
        let plain = flat(&draw(&mut app, 200, 30));
        assert!(!plain.contains("值已打码"), "非密文行不画这句: {plain}");
    }
}
