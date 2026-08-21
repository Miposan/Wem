//! 文本渲染工具 — 展示层截断 / 计时格式化等共享 helper

/// 按字符数截断加省略号（展示用；与逻辑层截断不同，只为视觉收敛）
pub(crate) fn truncate_display(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut t: String = s.chars().take(max.saturating_sub(1)).collect();
    t.push('…');
    t
}

/// 按字节数截断加 "..."（工具结果摘要等长文本用；UTF-8 边界安全）
pub(crate) fn truncate_bytes(s: &str, max: usize) -> String {
    if s.len() > max {
        format!("{}...", &s[..s.floor_char_boundary(max)])
    } else {
        s.to_string()
    }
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

const SPINNER_FRAMES: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

/// 执行中工具卡/状态的 spinner 帧（tick 驱动轮播）
pub(crate) fn spinner_char(frame: u32) -> &'static str {
    SPINNER_FRAMES[frame as usize % SPINNER_FRAMES.len()]
}

/// token 数的紧凑格式（footer 用量显示）
pub(crate) fn fmt_tokens(n: u64) -> String {
    if n >= 1_000_000 { format!("{:.1}M", n as f64 / 1_000_000.0) }
    else if n >= 1_000 { format!("{:.1}k", n as f64 / 1_000.0) }
    else { n.to_string() }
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

    #[test]
    fn truncate_width_counts_display_cells() {
        assert_eq!(truncate_width("hello", 10), "hello");
        assert_eq!(truncate_width("你好世界", 5), "你好…");
        assert_eq!(truncate_width("任何", 0), "");
    }

    #[test]
    fn truncate_bytes_marks_and_keeps_boundary() {
        assert_eq!(truncate_bytes("abc", 5), "abc");
        let out = truncate_bytes(&"你好世界".repeat(10), 12);
        assert!(out.ends_with("..."));
        assert!(out.chars().all(|c| !c.is_control()));
    }
}
