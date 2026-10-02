//! 输入区渲染 — 双横线输入框（上线左角带状态标签）+ 光标定位
//!
//! Claude Code 风格：上下两条横线夹住输入内容，上线左角是状态标签
//! （bypass 权限模式常驻；审批时换成审批提示），行内全部留给输入内容。

use super::theme;
use ratatui::{
    Frame,
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Paragraph},
};
use unicode_width::UnicodeWidthStr;

use crate::app::{App, AppPhase};

pub fn render(f: &mut Frame, app: &mut App, area: Rect) {
    // 输入框只取决于「此刻能不能打字」（App::input_editable——浮层与审批、
    // 提问三个模态之外都算可编辑）：
    // 能打字就是 bypass 红边 + 光标；浮层 / 审批 / 提问挂起时淡色置后。
    // 运行中属于能打字——回车入队，所以边框照旧、标签补排队数
    let editable = app.input_editable();
    let queued = app.agent.queued_inputs.len();
    // 上线左角的状态标签：权限模式常驻；审批时换成审批提示；
    // 排队中有几条（⌥↑ 逐条取回）
    let (title, title_style, border_color) = if app.phase == AppPhase::WaitingPermission {
        (
            " 🔑 审批中 — y 允许 / a 始终 / n 拒绝 ".to_string(),
            Style::default()
                .fg(theme::warning())
                .add_modifier(Modifier::BOLD),
            theme::warning(),
        )
    } else if !editable {
        (
            " ● bypass ".to_string(),
            Style::default().fg(theme::subtle()),
            theme::subtle(),
        )
    } else {
        let mut title = String::from(" ● bypass ");
        if queued > 0 {
            title.push_str(&format!("· ⌛{queued} 排队（⌥↑ 取回） "));
        }
        (
            title,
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
    let placeholder = if app.phase == AppPhase::WaitingPermission {
        Some(" 等待审批回应…".to_string())
    } else if app.input.text.is_empty() && editable {
        // 空闲说清楚怎么换行与找命令；跑着的时候说清楚回车是入队而不是发送
        // （免得用户以为自己打断了当前这轮）
        Some(if app.phase.is_busy() {
            " 运行中——回车提交，消息排到当前这轮之后（⌥↑ 取回）".to_string()
        } else {
            " 输入消息，⇧⏎ 换行，/ 查看命令".to_string()
        })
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
        if editable {
            app.cursor_pos = Some((area.x + 1, area.y + 1));
        }
        return;
    }

    // 内容行：**只建可见的那几行**。InputState 的光标是字节偏移（且恒在
    // char 边界上），这里按字节切片推导行号与行内列——大文本（长粘贴、
    // 多次粘贴累积）不该每帧为整篇建行，也不该每帧整篇 collect 一遍
    let text = app.input.text.as_str();
    let cursor = app.input.cursor.min(text.len());
    let row = text[..cursor].matches('\n').count();
    let line_start = text[..cursor].rfind('\n').map(|i| i + 1).unwrap_or(0);
    let col_w = 1 + text[line_start..cursor].width(); // 内容列坐标（含行首 1 列缩进）
    let visible_rows = area.height.saturating_sub(2).max(1) as usize;
    let row_off = row.saturating_sub(visible_rows - 1);
    // 首个可见行的起点：从光标行行首往回数 row_off 个换行（每步只扫过一行）
    let mut first = line_start;
    for _ in 0..row_off {
        if first == 0 {
            break;
        }
        first = text[..first - 1].rfind('\n').map(|i| i + 1).unwrap_or(0);
    }
    let all_lines: Vec<Line> = text[first..]
        .split('\n')
        .take(visible_rows)
        .map(|line| {
            Line::from(vec![
                Span::raw(" "),
                Span::styled(line.to_string(), Style::default().fg(theme::text())),
            ])
        })
        .collect();

    // 视口跟随光标（可编辑时才有光标；顶部边框 → 内容从 y+1 起，行首缩进 1 列；
    // 按显示宽度算列——中文/emoji 是宽字符）。行偏移已在上面按窗口取行时消化掉，
    // 这里只剩横向滚动
    if editable {
        // 内容可视宽度 = 终端宽 - 左右边框 2 - 末尾 1 列缓冲
        let inner_w = area.width.saturating_sub(3) as usize;
        let col_off = col_w.saturating_sub(inner_w);
        f.render_widget(
            Paragraph::new(all_lines)
                .block(block)
                .scroll((0, col_off as u16)),
            area,
        );
        let display_row = (row - row_off) as u16;
        // 输入框只有上下边框，内容不从左右内缩：第 1 列的字符画在 area.x + 1
        // （行首缩进那一个空格），col_w 已经把缩进算进去了，所以不再 +1——
        // 此前多 +1，光标总是偏右一格，落在下一个字符上
        let screen_col = (col_w - col_off) as u16;
        app.cursor_pos = Some((area.x + screen_col, area.y + 1 + display_row));
    } else {
        f.render_widget(Paragraph::new(all_lines).block(block), area);
    }
}
