//! 输入区渲染 — 双横线输入框（上线左角带状态标签）+ 光标定位
//!
//! Claude Code 风格：上下两条横线夹住输入内容，上线左角是状态标签
//! （权限模式、运行状态或审批提示），行内全部留给输入内容。

use super::text::truncate_width;
use super::theme;
use ratatui::{
    Frame,
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Paragraph},
};
use unicode_width::UnicodeWidthStr;

use crate::app::App;

pub fn render(f: &mut Frame, app: &mut App, area: Rect) {
    // 输入框只取决于「此刻能不能打字」（App::input_editable——浮层与审批、
    // 提问三个模态之外都算可编辑）：
    // 能打字就是 bypass 红边 + 光标；浮层 / 审批 / 提问挂起时淡色置后。
    // 运行中属于能打字——回车入队，所以边框照旧（排队消息在输入框上方单独显示）
    let editable = app.input_editable();
    // 输入目标（跟随观察视图）：观察子 agent 时回车发给它，标题明说发给谁——
    // 否则用户无从知道输入落向主 agent 还是当前观察的子 agent
    let target = app.units.observed_sub_label();
    // 上线左角是唯一的常驻状态位；快捷键说明放在空输入引导里。
    let (title, title_style, border_color) = if let Some((text, _)) = app.toast.as_ref() {
        (
            format!(" {text} "),
            Style::default()
                .fg(theme::on_accent())
                .bg(theme::accent())
                .add_modifier(Modifier::BOLD),
            theme::accent(),
        )
    } else if app.agent.pending_permission_ctx.is_some() {
        (
            // 分隔符用 ·：与运行态标题「● working · 12s · …」同一节奏
            " 🔑 审批中 · y 允许 / a 始终 / n 拒绝 ".to_string(),
            Style::default()
                .fg(theme::warning())
                .add_modifier(Modifier::BOLD),
            theme::warning(),
        )
    } else if let Some(label) = target.as_deref() {
        let t = format!(" → 🧩 {} ", truncate_width(label, 24));
        (
            t,
            Style::default()
                .fg(theme::accent())
                .add_modifier(Modifier::BOLD),
            theme::accent(),
        )
    } else if app.phase.is_busy() {
        let (label, color) = super::units::phase_label(app.phase);
        let elapsed = app
            .run_started
            .map(|t| t.elapsed())
            .map(super::text::fmt_elapsed)
            .unwrap_or_default();
        (
            format!(" ● {label} · {elapsed} · Esc/⌃C 中断 "),
            Style::default().fg(color).add_modifier(Modifier::BOLD),
            color,
        )
    } else if !app.input_focused {
        // 失焦（点过对话流）：bypass 红边转淡色——焦点在对话流，输入框待命，
        // 与「有焦点」在视觉上区分开
        (
            " ● bypass ".to_string(),
            Style::default().fg(theme::subtle()),
            theme::subtle(),
        )
    } else {
        (
            " ● bypass ".to_string(),
            Style::default()
                .fg(theme::error())
                .add_modifier(Modifier::BOLD),
            theme::error(),
        )
    };
    let block = Block::default()
        .borders(Borders::TOP | Borders::BOTTOM)
        .border_style(Style::default().fg(border_color))
        .title(Line::from(Span::styled(title, title_style)));

    // 空输入 / 审批等待：一条引导行，与视口无关，渲完即返回
    let placeholder = if app.agent.pending_permission_ctx.is_some() {
        Some(" 等待审批回应…".to_string())
    } else if app.input.text.is_empty() && editable && !app.input_focused {
        // 输入失焦（点过对话流）：明说怎么回到输入——否则用户会以为键盘失灵。
        // 失焦后方向键与滚轮滚对话流，这是「滚轮当方向键用」场景的正解
        Some(" 点击输入框（或直接打字）继续".to_string())
    } else if app.input.text.is_empty() && editable {
        // 观察子 agent 时明说输入落向它（与主 agent 的排队提示区分）
        if target.is_some() {
            Some(" 输入发给该子 agent（回车发送），⌃J 换行".to_string())
        } else if app.phase.is_busy() {
            // 跑着的时候说清楚回车是入队（steer：下一步并入当前轮），
            // 而不是打断正在进行的那一步
            Some(if app.agent.queued_inputs.is_empty() {
                " 回车提交，下一步并入本轮（⌥↑ 取回）".to_string()
            } else {
                " 回车提交，⌥↑ 取回排队消息".to_string()
            })
        } else {
            Some(" 输入消息，⌃J 换行，/ 查看命令".to_string())
        }
    } else {
        None
    };
    if let Some(hint) = placeholder {
        f.render_widget(
            Paragraph::new(Line::from(Span::styled(
                hint,
                Style::default().fg(theme::subtle()),
            )))
            .block(block),
            area,
        );
        // 空输入框同样要给光标：光标是「输入落点」，不是提示的一部分——
        // 只有它能让用户确认输入框拿到了焦点（提示行下面直接 return 过，
        // 曾经空输入框里一个光标都没有）
        if editable && app.input_focused {
            app.cursor_pos = Some((area.x + 1, area.y + 1));
        }
        return;
    }

    // 内容行：按内容宽度**软换行**（超长行折到下一视觉行，不再横向滚动），
    // 且只建可见的那几条视觉行。折行由 InputState 提供（visual_rows）——宽度
    // 由 screen 每帧回写进 wrap_width，渲染与 ↑/↓ 导航共用同一份折行结果
    let text = app.input.text.as_str();
    let cursor = app.input.cursor.min(text.len());
    let rows = app.input.visual_rows();
    let visible_rows = area.height.saturating_sub(2).max(1) as usize;
    // 光标所在视觉行：起始字节 ≤ cursor 的最后一行。跨逻辑行处（两行字节不相邻，
    // 隔着那个 \n）自然落到上一行行尾；同一逻辑行内的折行处（字节相邻）落到下
    // 一行行首——这正是「填满一行后光标挪到下一行」的正确表现
    let cursor_row = rows
        .iter()
        .rposition(|(start, _)| *start <= cursor)
        .unwrap_or(0);
    // 视口跟随光标：光标贴底时上滚（顶部边框 → 内容从 y+1 起）
    let row_off = cursor_row.saturating_sub(visible_rows - 1);
    let shown: Vec<Line> = rows
        .iter()
        .skip(row_off)
        .take(visible_rows)
        .map(|(start, end)| {
            Line::from(vec![
                Span::raw(" "),
                Span::styled(
                    text[*start..*end].to_string(),
                    Style::default().fg(theme::text()),
                ),
            ])
        })
        .collect();
    f.render_widget(Paragraph::new(shown).block(block), area);

    if editable {
        // 光标落点：行号 = 视觉行（扣掉顶部边框那 1 行），列 = 行首缩进 + 行内
        // 显示宽度（中文/emoji 是宽字符）。输入框只有上下边框，内容不从左右内
        // 缩：第 1 列的字符画在 area.x + 1（行首缩进那一个空格）
        let (row_start, _) = rows[cursor_row];
        let col_w = 1 + text[row_start..cursor].width();
        let display_row = (cursor_row - row_off) as u16;
        app.cursor_pos = Some((area.x + col_w as u16, area.y + 1 + display_row));
    }
}
