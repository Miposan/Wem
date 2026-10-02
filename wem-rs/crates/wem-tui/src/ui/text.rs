//! 文本渲染工具 — 展示层截断 / 计时格式化等共享 helper

use ratatui::style::Color;

/// 取前 n 显示列（宽字符不撕半）
fn take_cols(s: &str, n: usize) -> String {
    use unicode_width::UnicodeWidthChar;
    let mut out = String::new();
    let mut w = 0;
    for c in s.chars() {
        let cw = UnicodeWidthChar::width(c).unwrap_or(0);
        if w + cw > n {
            break;
        }
        out.push(c);
        w += cw;
    }
    out
}

/// 取后 n 显示列
fn take_cols_tail(s: &str, n: usize) -> String {
    use unicode_width::UnicodeWidthChar;
    if n == 0 {
        return String::new();
    }
    let mut out: Vec<char> = Vec::new();
    let mut w = 0;
    for c in s.chars().rev() {
        let cw = UnicodeWidthChar::width(c).unwrap_or(0);
        if w + cw > n {
            break;
        }
        out.push(c);
        w += cw;
    }
    out.iter().rev().collect()
}

/// 中间省略：保留开头与结尾，中间用 … 顶掉。长路径的末段（文件名）最有
/// 信息量，尾部截断会把最该看见的切掉；非路径与过窄的额度退化成尾部截断
pub(crate) fn truncate_path(s: &str, max_width: usize) -> String {
    use unicode_width::UnicodeWidthStr;
    if UnicodeWidthStr::width(s) <= max_width {
        return s.to_string();
    }
    if max_width < 6 || !(s.contains('/') || s.contains('\\')) {
        return truncate_width(s, max_width);
    }
    let head_budget = 3.min(max_width / 3);
    let head = take_cols(s, head_budget);
    let tail = take_cols_tail(s, max_width - head_budget - 1);
    format!("{head}…{tail}")
}

/// 按显示宽度截断（CJK/emoji 宽度 2 计），超宽追加 …（1 宽度）。
pub(crate) fn truncate_width(s: &str, max_width: usize) -> String {
    use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};
    if max_width == 0 {
        return String::new();
    }
    if UnicodeWidthStr::width(s) <= max_width {
        return s.to_string();
    }
    let mut out = String::new();
    let mut w = 0;
    for c in s.chars() {
        let cw = UnicodeWidthChar::width(c).unwrap_or(0);
        if w + cw + 1 > max_width {
            out.push('…');
            break;
        }
        out.push(c);
        w += cw;
    }
    out
}

/// 按显示宽度尾部截断：与 truncate_width 对称——保留末尾、前面加 …。
/// 流式思考的单行实时尾随用它：最新生成的词最该看见，旧的从左侧溢出
pub(crate) fn truncate_width_tail(s: &str, max_width: usize) -> String {
    use unicode_width::UnicodeWidthStr;
    if max_width == 0 {
        return String::new();
    }
    if UnicodeWidthStr::width(s) <= max_width {
        return s.to_string();
    }
    format!("…{}", take_cols_tail(s, max_width - 1))
}

/// 给一整行铺底色：所有 span 上底色，再补同色空格到 width（宽字符按显示
/// 宽度算）。行底色（用户消息块 / 工具卡三档 / 列表选中行 / 代码块）都走它——
/// 各处各补一套时，有的只补到内容宽、有的只给文字上底色、有的补一个空格，
/// 同一屏里看着就不是一套东西
pub(crate) fn fill_bg(line: &mut ratatui::text::Line<'static>, width: usize, bg: Color) {
    for sp in line.spans.iter_mut() {
        sp.style = sp.style.bg(bg);
    }
    let w = line.width();
    if w < width {
        line.spans.push(ratatui::text::Span::styled(
            " ".repeat(width - w),
            ratatui::style::Style::default().bg(bg),
        ));
    }
}

/// 这一行是不是「整行同底色」（所有非空 span 同一个非默认 bg）。
/// wrap 折行后用不到它——续行补白要知道这行本来是不是整块底色
pub(crate) fn row_bg(line: &ratatui::text::Line<'static>) -> Option<Color> {
    let mut bg: Option<Color> = None;
    for s in &line.spans {
        if s.content.is_empty() {
            continue;
        }
        let c = s.style.bg?;
        if c == Color::Reset || bg.is_some_and(|b| b != c) {
            return None;
        }
        bg = Some(c);
    }
    bg
}

/// 按显示宽度把一行切成多段（每段 ≤ max_width；宽字符不撕半）。至多切
/// limit 段——渲染侧有行数上限，不必为一行的尾巴做全量切分；返回段数等于
/// limit 时调用方要当作「还有更多」
pub(crate) fn split_width(s: &str, max_width: usize, limit: usize) -> Vec<String> {
    use unicode_width::UnicodeWidthChar;
    let mut out: Vec<String> = Vec::new();
    if max_width == 0 || limit == 0 {
        return out;
    }
    let mut cur = String::new();
    let mut w = 0usize;
    for c in s.chars() {
        let cw = UnicodeWidthChar::width(c).unwrap_or(0);
        if w + cw > max_width && !cur.is_empty() {
            out.push(std::mem::take(&mut cur));
            if out.len() == limit {
                return out;
            }
            w = 0;
        }
        cur.push(c);
        w += cw;
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// 剥离 ANSI 转义序列（CSI 颜色/光标、OSC 标题等）：进程输出直进 ratatui
/// 会渲染成乱字符。制表符保留，回车丢弃（\r 覆盖语义在滚动视图里无意义）
pub(crate) fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\x1b' => match chars.peek().copied() {
                // CSI：ESC [ 参数字节* 中间字节* 最终字节（0x40-0x7E）
                Some('[') => {
                    chars.next();
                    for n in chars.by_ref() {
                        if ('\x40'..='\x7e').contains(&n) {
                            break;
                        }
                    }
                }
                // OSC：ESC ] ... BEL 或 ST（ESC \）
                Some(']') => {
                    chars.next();
                    while let Some(n) = chars.next() {
                        if n == '\x07' {
                            break;
                        }
                        if n == '\x1b' {
                            if chars.peek() == Some(&'\\') {
                                chars.next();
                            }
                            break;
                        }
                    }
                }
                // 其他双字节转义（ESC c 等）：吃掉一个字符
                Some(_) => {
                    chars.next();
                }
                None => {}
            },
            '\r' => {}
            _ => out.push(c),
        }
    }
    out
}

/// 按显示宽度右侧补空格（列对齐用：中文标题截断后宽度不齐，补到列宽）。
/// 已超宽则原样返回
pub(crate) fn pad_to_width(s: &str, width: usize) -> String {
    use unicode_width::UnicodeWidthStr;
    let w = UnicodeWidthStr::width(s);
    if w >= width {
        return s.to_string();
    }
    format!("{}{}", s, " ".repeat(width - w))
}

/// 已耗时的短格式：12s / 3m12s / 1h03m（工具卡执行中计时用）
pub(crate) fn fmt_elapsed(d: std::time::Duration) -> String {
    let s = d.as_secs();
    if s < 60 {
        return format!("{s}s");
    }
    let m = s / 60;
    if m < 60 {
        return format!("{m}m{}s", s % 60);
    }
    format!("{}h{:02}m", m / 60, m % 60)
}

/// 工具名 + 是否进行中 → 展示动词（进行时 / 完成时）。工具卡标题以它打头（后跟
/// 摘要 / 参数），一眼分得出「在跑 / 跑完了」以及「哪个工具」——对标 Codex 的
/// Exploring / Explored
pub(crate) fn tool_verb(name: &str, running: bool) -> &'static str {
    match (name, running) {
        ("file_read", true) => "Reading",
        ("file_read", false) => "Read",
        ("grep", true) => "Searching",
        ("grep", false) => "Searched",
        ("glob", true) => "Listing",
        ("glob", false) => "Listed",
        ("shell_exec", true) => "Running",
        ("shell_exec", false) => "Ran",
        ("apply_patch", true) => "Editing",
        ("apply_patch", false) => "Edited",
        ("file_write", true) => "Writing",
        ("file_write", false) => "Wrote",
        ("web_fetch", true) => "Fetching",
        ("web_fetch", false) => "Fetched",
        (_, true) => "Running",
        (_, false) => "Ran",
    }
}

const SPINNER_FRAMES: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

/// 执行中工具卡/状态的 spinner 帧（tick 驱动轮播）
pub(crate) fn spinner_char(frame: u32) -> &'static str {
    SPINNER_FRAMES[frame as usize % SPINNER_FRAMES.len()]
}

/// token 数的紧凑格式（footer 用量显示）
pub(crate) fn fmt_tokens(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1_000_000.0)
    } else if n >= 1_000 {
        format!("{:.1}k", n as f64 / 1_000.0)
    } else {
        n.to_string()
    }
}

// Tests

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn elapsed_formats_compactly() {
        assert_eq!(fmt_elapsed(std::time::Duration::from_secs(12)), "12s");
        assert_eq!(fmt_elapsed(std::time::Duration::from_secs(200)), "3m20s");
        assert_eq!(fmt_elapsed(std::time::Duration::from_secs(3900)), "1h05m");
    }

    /// 动词随时态变（进行时 / 完成时）；未知工具落到通用动词
    #[test]
    fn tool_verb_tracks_tense() {
        assert_eq!(tool_verb("file_read", true), "Reading");
        assert_eq!(tool_verb("file_read", false), "Read");
        assert_eq!(tool_verb("shell_exec", true), "Running");
        assert_eq!(tool_verb("shell_exec", false), "Ran");
        assert_eq!(tool_verb("mystery", true), "Running");
    }

    #[test]
    fn truncate_width_counts_display_cells() {
        assert_eq!(truncate_width("hello", 10), "hello");
        assert_eq!(truncate_width("你好世界", 5), "你好…");
        assert_eq!(truncate_width("任何", 0), "");
    }

    /// 尾部截断与头部截断对称：装得下原样、超宽保末尾加前导 …（流式思考尾随用）
    #[test]
    fn truncate_width_tail_keeps_end() {
        assert_eq!(truncate_width_tail("hello", 10), "hello");
        assert_eq!(truncate_width_tail("你好世界", 5), "…世界");
        assert_eq!(truncate_width_tail("任何", 0), "");
    }

    #[test]
    fn split_width_chunks_by_display_width() {
        // 装得下：一段
        assert_eq!(split_width("hello", 10, 8), vec!["hello"]);
        // 按显示宽度切：中文占 2 列
        assert_eq!(split_width("你好世界", 4, 8), vec!["你好", "世界"]);
        // 上限：切满 limit 段就返回（调用方据此判断还有更多）
        let long = "a".repeat(100);
        assert_eq!(split_width(&long, 10, 3).len(), 3);
        // 空串与零宽：不产生段
        assert!(split_width("", 10, 8).is_empty());
        assert!(split_width("abc", 0, 8).is_empty());
    }

    #[test]
    fn truncate_path_keeps_tail() {
        // 装得下原样返回
        assert_eq!(truncate_path("a/b.rs", 20), "a/b.rs");
        // 路径：保头保尾，中间省略——末段文件名要看得见
        let out = truncate_path("C:\\Users\\Mipo\\projects\\wem\\chat.rs", 20);
        assert!(out.contains('…'));
        assert!(out.ends_with("chat.rs"), "{out}");
        assert!(unicode_width::UnicodeWidthStr::width(out.as_str()) <= 20);
        // 非路径：退化成尾部截断
        assert_eq!(truncate_path("abcdefghij", 4), "abc…");
        // 额度太小：退化成普通尾部截断（截断逻辑自己留了省略号的位置）
        assert_eq!(truncate_path("abcdefghij", 2), "a…");
    }

    /// ANSI 剥离：颜色码、OSC 标题、回车都清掉；制表符与正文保留
    #[test]
    fn strip_ansi_removes_control_sequences() {
        assert_eq!(strip_ansi("\x1b[31m红色\x1b[0m 正常"), "红色 正常");
        assert_eq!(strip_ansi("\x1b]0;标题\x07正文"), "正文");
        assert_eq!(strip_ansi("a\rb"), "ab");
        assert_eq!(strip_ansi("纯文本\t保留"), "纯文本\t保留");
    }
}
