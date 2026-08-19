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
}
