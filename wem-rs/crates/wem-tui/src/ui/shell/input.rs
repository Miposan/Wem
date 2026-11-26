//! 输入区渲染 — 双横线输入框（上线左角带状态标签）+ 光标定位
//!
//! Claude Code 风格：上下两条横线夹住输入内容，上线左角是状态标签
//! （权限模式、运行状态或审批提示），行内全部留给输入内容。

use crate::ui::base::theme;
use ratatui::{
    Frame,
    layout::Rect,
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Paragraph},
};
use unicode_width::UnicodeWidthStr;

use crate::app::App;
use crate::app::input::INPUT_FRAME_ROWS;

pub fn render(f: &mut Frame, app: &mut App, area: Rect) {
    // 输入框只取决于「此刻能不能打字」（App::input_editable——浮层与审批、
    // 提问三个模态之外都算可编辑）：
    // 能打字就是 bypass 红边 + 光标；浮层 / 审批 / 提问挂起时淡色置后。
    // 运行中属于能打字——回车入队，所以边框照旧（排队消息在输入框上方单独显示）
    let editable = app.input_editable();
    // 目标不在这块重复：输入永远发给当前观察的单元，观察视图的标题已经
    // 写明「在看哪个」（一屏一身份——标题、输入框、header 各说一遍同一件
    // 事，用户读到的是「名字到处都是」）
    let observing_task = matches!(app.units.observe, crate::app::ObserveTarget::Task(_));
    // 上线左角只放与输入本身相关的标签（回执 / 审批），快捷键说明放在空输入
    // 引导里。运行阶段是全局事实，归 header——框顶常驻一条「● working · 12s ·
    // Esc/Ctrl+C 中断」会把边框挤成消息条，还把输入框顶得更高
    let (title, title_style) = if let Some((text, _)) = app.toast.as_ref() {
        (
            format!(" {text} "),
            Style::default()
                .fg(theme::on_accent())
                .bg(theme::accent())
                .add_modifier(Modifier::BOLD),
        )
    } else if app.agent.pending_permission_ctx.is_some() {
        (
            // 分隔符用 ·：与 header 的运行态「working · 12s · …」同一节奏
            " 🔑 审批中 · y 允许 / a 始终 / n 拒绝 ".to_string(),
            Style::default()
                .fg(theme::warning())
                .add_modifier(Modifier::BOLD),
        )
    } else {
        // 空闲不显示权限模式：模式是配置常量、会话内不会变，常驻显示
        // 什么都是噪音（此前硬编码「● bypass」红字常驻，把配置态画成
        // 报警）。要查用 /permissions。对标 Claude Code：默认态不喊
        (String::new(), Style::default())
    };
    // 边框只表达两件事：焦点（accent）、危险（warning）。其余一律细线——
    // 状态词在标题里已经带色，边框再跟着变色就是一句话喊两遍
    let border_color = if app.agent.pending_permission_ctx.is_some() {
        theme::warning()
    } else if editable && app.input_focused {
        theme::accent()
    } else {
        // 失焦不等于消失：border 令牌是画框用的深灰，输入框落在这里几乎
        // 看不见（用户实拍「没聚焦时边框没了」），抬到 subtle 一档
        theme::subtle()
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(border_color))
        .title(Line::from(Span::styled(title, title_style)));

    // 空输入 / 审批等待：一条引导行，与视口无关，渲完即返回
    let placeholder = if app.agent.pending_permission_ctx.is_some() {
        Some(" 等待审批回应…".to_string())
    } else if observing_task && app.input.text.is_empty() {
        // 任务视图只读：任务不是可对话实体，打字无处可去（静默转给主 agent
        // 会被读成「发给了这个任务」）。说清怎么回到能打字的地方。
        // 输入框里还留着草稿时不顶掉它——文字照常渲染（无光标），切回去接着写
        // 返回键用 Esc（观察视图下 Esc 退一层回主对话）；Alt+←→ 仍可环切
        Some(" 任务视图只读 · Esc 返回".to_string())
    } else if app.input.text.is_empty() && editable && !app.input_focused {
        // 输入失焦（点过对话流）：明说怎么回到输入——否则用户会以为键盘失灵。
        // 失焦后方向键与滚轮滚对话流，这是「滚轮当方向键用」场景的正解
        Some(" 点击输入框（或直接打字）继续".to_string())
    } else if app.input.text.is_empty() && editable {
        if app.phase.is_busy() {
            // 跑着的时候说清楚回车是入队（steer：下一步并入当前轮），
            // 而不是打断正在进行的那一步
            Some(if app.agent.queued_inputs.is_empty() {
                " 回车提交，下一步并入本轮（Alt+↑ 取回）".to_string()
            } else {
                " 回车提交，Alt+↑ 取回排队消息".to_string()
            })
        } else {
            // 换行键写 Alt+Enter 而不是 Shift+Enter：Windows Terminal 在 VT 输入模式下
            // 只发 \r，Shift+ 修饰位送不出来（Shift+Enter 会直接提交）；Alt+Enter 是 ESC+CR，
            // VT 模式可靠。键名用英文全称——Alt+ 这类符号用户看不懂
            Some(" 输入消息，Alt+Enter 换行，? 帮助，/ 命令".to_string())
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
            // 圆角框占左右各 1 列：内容从 x+1 起，再留 1 个行首空格
            app.cursor_pos = Some((area.x + 2, area.y + 1));
        }
        return;
    }

    // 内容行：按内容宽度软换行（超长行折到下一视觉行，不再横向滚动），
    // 且只建可见的那几条视觉行。折行由 InputState 提供（visual_rows）——宽度
    // 由 screen 每帧回写进 wrap_width，渲染与 ↑/↓ 导航共用同一份折行结果
    // 折行先算（&mut：读写缓存），再取 text 的只读借用——顺序反了两者会打架
    let rows = app.input.visual_rows();
    let text = app.input.text.as_str();
    let cursor = app.input.cursor.min(text.len());
    let visible_rows = area.height.saturating_sub(INPUT_FRAME_ROWS).max(1) as usize;
    // 光标所在视觉行：起始字节 ≤ cursor 的最后一行。跨逻辑行处（两行字节不相邻，
    // 隔着那个 \n）自然落到上一行行尾；同一逻辑行内的折行处（字节相邻）落到下
    // 一行行首——这正是「填满一行后光标挪到下一行」的正确表现
    let cursor_row = rows
        .iter()
        .rposition(|(start, _)| *start <= cursor)
        .unwrap_or(0);
    // 视口跟随光标：光标贴底时上滚（顶部边框 → 内容从 y+1 起）
    let row_off = cursor_row.saturating_sub(visible_rows - 1);
    // 拖选中的区间铺选区底色（与对话区同一份 select_bg）：按视觉行切三段——
    // 行内、行尾、行首都要能正确断开
    let selection = app.input.selection();
    let text_style = Style::default().fg(theme::text());
    let sel_style = text_style.bg(theme::select_bg());
    let shown: Vec<Line> = rows
        .iter()
        .skip(row_off)
        .take(visible_rows)
        .map(|(start, end)| {
            let mut spans = vec![Span::raw(" ")];
            // 本行与选区的交叠部分（无交叠时 a == b == 行首）
            let (a, b) = selection
                .map(|(s, e)| (s.clamp(*start, *end), e.clamp(*start, *end)))
                .filter(|(a, b)| a < b)
                .unwrap_or((*start, *start));
            if a > *start {
                spans.push(Span::styled(text[*start..a].to_string(), text_style));
            }
            if a < b {
                spans.push(Span::styled(text[a..b].to_string(), sel_style));
            }
            if b < *end {
                spans.push(Span::styled(text[b..*end].to_string(), text_style));
            }
            Line::from(spans)
        })
        .collect();
    f.render_widget(Paragraph::new(shown).block(block), area);

    if editable {
        // 光标落点：行号 = 视觉行（扣掉顶部边框那 1 行），列 = 左边框 + 行首
        // 缩进 + 行内显示宽度（中文/emoji 是宽字符）：第 1 列字符画在
        // area.x + 2（左边框 1 列 + 行首空格 1 列）
        let (row_start, _) = rows[cursor_row];
        let col_w = 1 + text[row_start..cursor].width();
        let display_row = (cursor_row - row_off) as u16;
        app.cursor_pos = Some((area.x + 1 + col_w as u16, area.y + 1 + display_row));
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use ratatui::{Terminal, backend::TestBackend, layout::Rect};

    use super::render;
    use crate::app::AppPhase;
    use crate::test_support::test_app;

    /// 顶行（上线左角的状态标签）文本。宽字符在缓冲区里占两格、第二格留着
    /// 边框的 ─（标题是画在边框上的），比较前把边框与空格去掉
    fn title_text(terminal: &Terminal<TestBackend>) -> String {
        let buf = terminal.backend().buffer();
        (0..buf.area.width)
            .map(|x| buf[(x, 0)].symbol())
            .filter(|s| !matches!(*s, "─" | "╭" | "╮" | "│"))
            .collect::<String>()
            .chars()
            .filter(|c| *c != ' ')
            .collect()
    }

    /// 运行阶段归 header，不进输入框框顶：常驻一条「working · 12s · Esc/Ctrl+C
    /// 中断」会把边框挤成消息条（运行状态的断言见 header 的用例）
    #[tokio::test]
    async fn busy_state_stays_off_the_input_title() {
        let mut app = test_app().await;
        app.phase = AppPhase::Streaming;
        app.last_activity = Instant::now() - Duration::from_secs(31);
        let area = Rect::new(0, 0, 80, 3);
        let mut terminal = Terminal::new(TestBackend::new(80, 3)).unwrap();

        terminal.draw(|f| render(f, &mut app, area)).unwrap();
        let title = title_text(&terminal);
        assert!(!title.contains("Esc/Ctrl+C"), "中断提示不占框顶: {title}");
        assert!(!title.contains("等待模型响应"), "静默原因不占框顶: {title}");
    }
}
