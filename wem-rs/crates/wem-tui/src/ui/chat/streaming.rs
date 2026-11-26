//! 流式正文的增量渲染。
//!
//! 流式文本每帧都在长。这个模块把它切成两区，避免每帧重做整段：
//!
//! - **稳定前缀**：到「最后一个安全段落边界」（空白行，且不在围栏内）为止的
//!   源码。渲染一次即缓存进 `StreamingRender::committed_visual`，此后不再重算。
//! - **可变尾部**：前缀之后的剩余，每帧现算。正常至多一个段落；若是**未闭合
//!   代码围栏**，走增量高亮——只对新增的每一行做一次 syntect，行状态跨帧延续。
//!
//! 为什么围栏要特别处理：模型一输出代码围栏，围栏在闭合前一直是「尾部」。若
//! 每帧把整段围栏重新解析 + 高亮，成本是 O(围栏长度)/帧、整个流式期 O(n²)
//! （实测 64KB 围栏平均 277ms/帧、最坏 821ms）。增量高亮把每帧降到 O(新增行)。
//!
//! 渲染形状（边框、内衬、宽度）与完成态共用 `ui::markdown` 的 code 构件——
//! 否则流式与落定后长得不一样，代码块在落定那一刻会「跳」。

use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthStr;

use crate::app::chat::{FenceRender, StreamingRender};
use crate::ui::base::layout;
use crate::ui::base::text;
use crate::ui::base::theme;
use crate::ui::markdown;

/// 助手正文的行首 gutter：首行状态点、续行同宽空格（正文统一从第 3 列起）
const GUTTER_FIRST: &str = "● ";
const GUTTER_REST: &str = "  ";

/// gutter 占的列数。正文排版宽必须减掉它——正文宽 + gutter 才等于聊天区宽
const GUTTER_W: usize = 2;

/// 聊天区宽 → 正文排版宽。全屏唯一口径：markdown 正文、代码框几何、流式围栏
/// 都从这里取，别再各自 width - 2——少减一次，框线右边就多出两列顶出聊天区，
/// 而落定那一刻代码块又缩回去（跳一下）。
///
/// 可见范围是 ui 层：这条口径的回归测试在 ui::markdown（正文宽度的另一半），
/// 而本文件搬进 ui::chat 之后 pub(super) 只到 chat 面，够不着它
pub(in crate::ui) fn body_width(chat_width: usize) -> usize {
    chat_width.saturating_sub(GUTTER_W).max(1)
}

/// 流式与完成态共用一份 gutter 形态——否则落定那一刻整段右跳 2 列。
pub(in crate::ui) fn apply_gutter(lines: &mut [Line<'static>], first_bullet: bool) {
    for (i, line) in lines.iter_mut().enumerate() {
        let mut spans = std::mem::take(&mut line.spans);
        let mut prefix = if i == 0 && first_bullet {
            vec![Span::styled(
                GUTTER_FIRST,
                Style::default().fg(theme::text()),
            )]
        } else {
            vec![Span::styled(GUTTER_REST, Style::default())]
        };
        prefix.append(&mut spans);
        line.spans = prefix;
    }
}

/// 思考段（生成中）的视觉行：展开态给全文，折叠态给单行尾随最新文本。
/// 段末补一空行与正文分隔。
pub fn thinking_lines(text: &str, width: usize, open: bool) -> Vec<Line<'static>> {
    if text.is_empty() {
        return Vec::new();
    }
    if open {
        let mut lines = expanded_thinking(text);
        lines.push(Line::raw(""));
        layout::wrap_lines_with_offsets(&lines, width).0
    } else {
        let mut lines = vec![collapsed_thinking(text, width)];
        lines.push(Line::raw(""));
        layout::wrap_lines_with_offsets(&lines, width).0
    }
}

/// 展开态思考：标题行 + 全文缩进。进行中与落定后共用同一形态
pub fn expanded_thinking(text: &str) -> Vec<Line<'static>> {
    let style = Style::default()
        .fg(theme::subtle())
        .add_modifier(Modifier::ITALIC);
    let mut lines = vec![Line::from(vec![
        Span::styled("∴ ", Style::default().fg(theme::subtle())),
        Span::styled(format!("Thinking…（{} 行 ▾）", text.lines().count()), style),
    ])];
    for line in text.lines() {
        lines.push(Line::from(Span::styled(format!("  {}", line), style)));
    }
    lines
}

/// 折叠态思考的单行：∴ Thinking… + 开头摘要 +（N 行 ▸）。摘要合并空行取开头
/// ~50 字（只取首行常没信息量），按可用宽度截断保证单行不换行（点击目标按
/// 单行定位）。进行中与落定后共用同一形态——落定瞬间不跳变
pub fn collapsed_thinking(text: &str, width: usize) -> Line<'static> {
    let style = Style::default()
        .fg(theme::subtle())
        .add_modifier(Modifier::ITALIC);
    let prefix = "∴ Thinking… ";
    let suffix = format!("（{} 行 ▸）", text.lines().count());
    let mut preview = String::new();
    for line in text.lines() {
        let l = line.trim();
        if l.is_empty() {
            continue;
        }
        if !preview.is_empty() {
            preview.push(' ');
        }
        preview.push_str(l);
        if preview.chars().count() >= 50 {
            break;
        }
    }
    let preview: String = preview.chars().take(50).collect();
    let avail = width
        .saturating_sub(UnicodeWidthStr::width(prefix) + UnicodeWidthStr::width(suffix.as_str()));
    Line::from(vec![
        Span::styled("∴ ", Style::default().fg(theme::subtle())),
        Span::styled("Thinking… ", style),
        Span::styled(text::truncate_width(&preview, avail), style),
        Span::styled(suffix, Style::default().fg(theme::subtle())),
    ])
}

/// 维护并返回流式正文的**可变尾部**视觉行；稳定前缀在 `state.committed_visual`。
/// 文本为空时返回空；非空时尾部末尾附一个光标本（生成中）。
pub fn update_body(state: &mut StreamingRender, text: &str, width: usize) -> Vec<Line<'static>> {
    if text.is_empty() {
        return Vec::new();
    }
    // 宽度变化或文本缩短（新一轮/回退）→ 整体重来
    if state.width != width || text.len() < state.committed_len {
        *state = StreamingRender {
            width,
            committed_len: 0,
            committed_visual: Vec::new(),
            fence: None,
        };
    }
    // 正文排版宽：聊天区宽减 gutter（唯一的宽度口径，见 body_width）
    let md_w = body_width(width);

    // ① 推进稳定前缀（到新的安全块边界），渲染并追加进缓存。
    // 从上次的边界续扫——每帧从 0 重扫会随文本长度线性变慢
    let boundary = markdown::stable_prefix_len(text, state.committed_len);
    if boundary > state.committed_len {
        let chunk = &text[state.committed_len..boundary];
        if !chunk.is_empty() {
            // 保留末尾空行（false）：块以空行边界切开，末尾空行是与下一段的间隔
            let mut md = markdown::render_parsed_trim(&markdown::parse(chunk), md_w, false);
            apply_gutter(&mut md, state.committed_visual.is_empty());
            state
                .committed_visual
                .extend(layout::wrap_lines_with_offsets(&md, width).0);
        }
        state.committed_len = boundary;
        // 前缀推进意味着先前的未闭合围栏此刻已闭合/被跨界——尾部围栏状态作废
        state.fence = None;
    }

    // ② 渲染可变尾部
    let tail_src = &text[state.committed_len..];
    let mut out = render_tail(state, tail_src, width, md_w);
    // 光标本：生成中，落在尾部末尾
    out.push(Line::from(Span::styled(
        "  ▍",
        Style::default().fg(theme::accent()),
    )));
    out
}

/// 渲染尾部：尾部里若含未闭合围栏，围栏之前的部分普通渲染、围栏走增量。
fn render_tail(
    state: &mut StreamingRender,
    tail_src: &str,
    width: usize,
    md_w: usize,
) -> Vec<Line<'static>> {
    let mut out: Vec<Line<'static>> = Vec::new();
    let open_at = last_open_fence(tail_src);
    let (pre, fence_src) = match open_at {
        Some(at) => (&tail_src[..at], Some(&tail_src[at..])),
        None => {
            state.fence = None; // 没有未闭合围栏 → 清掉残留状态
            (tail_src, None)
        }
    };
    if !pre.is_empty() {
        let mut md = markdown::render_parsed(&markdown::parse(pre), md_w);
        apply_gutter(&mut md, state.committed_visual.is_empty() && out.is_empty());
        out.extend(layout::wrap_lines_with_offsets(&md, width).0);
    }
    if let Some(fsrc) = fence_src {
        render_open_fence(state, fsrc, md_w, &mut out);
    }
    out
}

/// 未闭合围栏的增量渲染：只对新增的完整行做一次高亮，行状态延续；
/// 内容宽度变化时整段重排内衬。未完成行（无换行）以裸文本呈现，不进高亮器
///（否则下一帧会把它再次喂进去，状态重复推进）。
///
/// 代码框几何按 md_w（正文排版宽 = 聊天区宽 - gutter）算，与完成态
/// render_code_block 同一口径——此前这里收的是**聊天区宽**，框线右边多出
/// 2 到 4 列：流式期代码框被顶出聊天区右边界，落定那一刻又缩回去（跳一下）
fn render_open_fence(
    state: &mut StreamingRender,
    fence_src: &str,
    md_w: usize,
    out: &mut Vec<Line<'static>>,
) {
    let (open_line, body_src) = match fence_src.find('\n') {
        Some(i) => (&fence_src[..i], &fence_src[i + 1..]),
        None => (fence_src, ""),
    };
    let lang = fence_lang(open_line);

    // 状态初始化/匹配：语言变了或没有状态就重建
    let fresh = match &state.fence {
        Some(f) => f.lang != lang || f.hl.is_none(),
        None => true,
    };
    if fresh {
        state.fence = Some(FenceRender {
            lang,
            hl: Some(markdown::IncrementalHighlighter::new(&fence_lang(
                open_line,
            ))),
            body: Vec::new(),
            consumed: 0,
        });
    }
    let fence = state.fence.as_mut().expect("上行已确保存在");

    // 只消费完整行（到最后一个换行）
    let complete = body_src.rfind('\n').map(|i| i + 1).unwrap_or(0);
    if complete < fence.consumed {
        // 回退（不应发生，保险起见重置）
        fence.consumed = 0;
        fence.body.clear();
    }
    while fence.consumed < complete {
        let rest = &body_src[fence.consumed..];
        let end = rest.find('\n').expect("完整行必有换行") + fence.consumed;
        let line = &body_src[fence.consumed..end];
        let spans = fence
            .hl
            .as_mut()
            .expect("高亮器在 fresh 分支已建立")
            .line(line);
        fence.body.push(spans);
        fence.consumed = end + 1;
    }

    // 组装：空白行 + 正文行 + 未完行（无框线：代码块靠底色分组，框线会被复制带出去）
    let mut lines: Vec<Line<'static>> =
        Vec::with_capacity(fence.body.len() + 2 + usize::from(complete < body_src.len()));
    // 代码块上方留一行空白：底色块贴着正文会很挤（与落定后的间距一致）
    lines.push(Line::raw(""));
    for spans in &fence.body {
        lines.extend(markdown::code_body_lines(spans, md_w));
    }
    if fence.consumed < body_src.len() {
        let partial = &body_src[fence.consumed..];
        let spans = [Span::raw(partial.to_string())];
        lines.extend(markdown::code_body_lines(&spans, md_w));
    }

    apply_gutter(
        &mut lines,
        state.committed_visual.is_empty() && out.is_empty(),
    );
    out.extend(lines);
}

/// 尾部里最后一个「未闭合围栏」的起始字节偏移（相对 tail_src）。无则 None。
/// 判定与 `markdown::stable_prefix_len` 同一口径（行首 ``` / ~~~ 即翻转）
fn last_open_fence(src: &str) -> Option<usize> {
    let mut open = false;
    let mut start = None;
    let mut pos = 0usize;
    for line in src.split_inclusive('\n') {
        let t = line.trim_start();
        if t.starts_with("```") || t.starts_with("~~~") {
            if open {
                open = false;
                start = None;
            } else {
                open = true;
                start = Some(pos);
            }
        }
        pos += line.len();
    }
    start
}

/// 从围栏开启行取语言：``` / ~~~ 之后、首个空白或逗号之前的 token
fn fence_lang(open_line: &str) -> String {
    let t = open_line.trim_start();
    let rest = t.trim_start_matches(['`', '~']);
    rest.split([' ', '\t', ','])
        .next()
        .unwrap_or("")
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 未闭合围栏：逐行追加只高亮新增行，且状态延续（语言语法高亮不丢）
    #[test]
    fn open_fence_is_incremental_and_stable() {
        let mut state = StreamingRender {
            width: 80,
            committed_len: 0,
            committed_visual: Vec::new(),
            fence: None,
        };
        let mut text = String::from("```rust\nfn main() {\n");
        let first = update_body(&mut state, &text, 80);
        // 无框线：只有正文行（语言标签与框线都会污染复制）
        assert!(
            first.iter().all(|l| !l.to_string().contains('│')),
            "流式期也不该有框线: {first:?}"
        );
        assert!(first.iter().any(|l| l.to_string().contains("fn main")));
        assert_eq!(state.fence.as_ref().unwrap().body.len(), 1);

        // 追加一行（有换行）→ 只新增一行，已高亮行数 +1
        text.push_str("    let x = 1;\n");
        let _ = update_body(&mut state, &text, 80);
        assert_eq!(state.fence.as_ref().unwrap().body.len(), 2);
        // 已消费字节数 = 尾部到最后一个换行
        assert_eq!(
            state.fence.as_ref().unwrap().consumed,
            text.find('\n')
                .map(|_| {
                    // body_src 长度即 text 去掉开启行
                    text.len() - text.find('\n').unwrap() - 1
                })
                .unwrap()
        );

        // 追加快捷（无换行的未完行）不推进高亮状态、不改 body 行数
        text.push_str("    let y = 2;");
        let out = update_body(&mut state, &text, 80);
        assert_eq!(
            state.fence.as_ref().unwrap().body.len(),
            2,
            "未完行不进高亮器"
        );
        assert!(out.iter().any(|l| l.to_string().contains("let y = 2")));
    }

    /// 稳定前缀推进后，先前内容不再逐帧重算（committed 缓存累积）
    #[test]
    fn stable_prefix_is_committed() {
        let mut state = StreamingRender {
            width: 80,
            committed_len: 0,
            committed_visual: Vec::new(),
            fence: None,
        };
        let text = "第一段\n\n第二段";
        let _ = update_body(&mut state, text, 80);
        // 边界在第一段之后 → 前缀含第一段，尾部是第二段
        assert!(state.committed_len > 0);
        assert!(!state.committed_visual.is_empty());
        let boundary = state.committed_len;
        // 再追加以第二段增长：前缀边界不动（无新空行）
        let _ = update_body(&mut state, "第一段\n\n第二段继续", 80);
        assert_eq!(state.committed_len, boundary, "无新空行则前缀不推进");
    }

    /// 流式围栏的代码框几何必须按正文排版宽（聊天区宽 - gutter）算，与落定后的
    /// render_code_block 同一口径。此前这里把聊天区宽当内宽，框线右边多出 2 列
    /// 顶出聊天区（实拍「右边界被顶出去」），落定那一刻整块又缩回去（跳一下）
    #[test]
    fn open_fence_lines_fit_the_chat_width() {
        let chat_w = 60usize;
        let mut state = StreamingRender {
            width: chat_w,
            committed_len: 0,
            committed_visual: Vec::new(),
            fence: None,
        };
        // 代码行刻意超长：content_w 吃满可用宽，每行（含补白）都该正好贴到右边界
        let text =
            "```rust\nfn main() {\n    let x = \"a long fence body line that fills the frame\";\n";
        let out = update_body(&mut state, text, chat_w);
        for (i, line) in out.iter().enumerate() {
            assert!(
                line.width() <= chat_w,
                "第 {i} 行 {} 列越过聊天区 {chat_w}: {:?}",
                line.width(),
                line.to_string()
            );
        }
        // 无框线：靠底色分组。每行都铺满 content_w（= 可用宽 - gutter），
        // 流式与落定后同一个 code_content_w，所以两处宽度一致、不跳
        // 只认代码行（带代码底色的那些）：光标行与上下留白不算
        let body: Vec<usize> = out
            .iter()
            .filter(|l| {
                l.spans
                    .iter()
                    .any(|s| s.style.bg == Some(crate::ui::base::theme::code_bg()))
            })
            .map(Line::width)
            .collect();
        assert!(!body.is_empty(), "应有代码行: {out:?}");
        for w in &body {
            assert_eq!(*w, chat_w, "每行都铺满聊天区宽（含补白）: {out:?}");
        }
    }

    /// gutter 的两个前缀必须同宽，且正好等于 body_width 扣掉的那几列——数字一旦
    /// 分叉，正文要么撞上右边界（gutter 多占），要么右侧多留一列空白
    #[test]
    fn gutter_width_is_the_single_source_of_body_width() {
        assert_eq!(GUTTER_FIRST.width(), GUTTER_W, "状态点前缀宽度");
        assert_eq!(GUTTER_REST.width(), GUTTER_W, "续行缩进宽度");
        assert_eq!(body_width(80) + GUTTER_W, 80, "正文宽 + gutter = 聊天区宽");
        // 极窄终端：宽度地板是 1，不能反过来变负
        assert_eq!(body_width(1), 1);
    }
}
