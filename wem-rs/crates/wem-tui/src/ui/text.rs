//! 文本渲染工具 — 展示层截断等共享 helper

/// 按字符数截断加省略号（展示用；与逻辑层截断不同，只为视觉收敛）
pub(crate) fn truncate_display(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut t: String = s.chars().take(max.saturating_sub(1)).collect();
    t.push('…');
    t
}
