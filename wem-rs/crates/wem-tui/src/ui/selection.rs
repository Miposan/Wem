//! 自建鼠标文本选择（对标 Claude Code）
//!
//! 选区锚定绝对视觉行（聊天内容中的行索引）+ 列（相对聊天区 x），
//! 而非终端 cell —— 这样虚拟滚动时选区跟随内容（不随 ratatui buffer 重建错位）。
//! apply_highlight/extract_text 按当前 scroll 把绝对行映射回窗口内的 buffer cell。

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::text::Line;

/// 选区状态：anchor（按下）+ focus（拖拽），均为 (绝对视觉行, 列相对聊天区 x)。
///
/// 句柄挂在 app 的 ScrollState 上（每个对话视图一份，跨帧存活），类型定义在这里
/// 因为它只服务本文件的绘制——app 持有的渲染缓存类型与其绘制逻辑同处，
/// 是有意的安排（见 lib.rs 的分层说明）
#[derive(Default, Clone)]
pub struct SelectionState {
    pub anchor: Option<(usize, u16)>,
    pub focus: Option<(usize, u16)>,
    pub is_dragging: bool,
}

impl SelectionState {
    pub fn start(&mut self, abs_row: usize, col: u16) {
        self.anchor = Some((abs_row, col));
        self.focus = None;
        self.is_dragging = true;
    }

    pub fn update(&mut self, abs_row: usize, col: u16) {
        if !self.is_dragging {
            return;
        }
        // 首次拖动落在 anchor 同位视为未拖（避免单击变 1 cell 选区）
        if self.focus.is_none() && self.anchor == Some((abs_row, col)) {
            return;
        }
        self.focus = Some((abs_row, col));
    }

    pub fn finish(&mut self) {
        self.is_dragging = false;
    }

    /// 清空选区（单击展开折叠时调用，避免残留选区干扰后续判定）
    pub fn clear(&mut self) {
        self.anchor = None;
        self.focus = None;
        self.is_dragging = false;
    }

    /// 归一化边界（start ≤ end，先 row 后 col）
    pub fn bounds(&self) -> Option<((usize, u16), (usize, u16))> {
        let a = self.anchor?;
        let b = self.focus?;
        let ord = (a.0, a.1).cmp(&(b.0, b.1));
        if ord != std::cmp::Ordering::Greater {
            Some((a, b))
        } else {
            Some((b, a))
        }
    }

    pub fn has_selection(&self) -> bool {
        self.anchor.is_some() && self.focus.is_some()
    }
}

/// 反色高亮：选区绝对视觉行落在当前窗口 [scroll, scroll+visible) 内的，
/// 映射到 buffer cell 反色。窗口外的选区行不高亮（滚动后仍保留选区数据）。
pub fn apply_highlight(buffer: &mut Buffer, sel: &SelectionState, scroll: usize, area: Rect) {
    // 布局退化路径（终端极矮时 chat_area 高 0）不得进入算术——曾 usize 下溢 panic
    if area.height == 0 || area.width == 0 {
        return;
    }
    let Some(((sr, sc), (er, ec))) = sel.bounds() else {
        return;
    };
    let visible = area.height as usize;
    let w = area.width;
    // 直接算选区与窗口的交集（大段选中时跳过窗外行的空转比较）
    let first = sr.max(scroll);
    let last = er.min(scroll + visible - 1);
    for abs in first..=last {
        let screen_row = area.y + (abs - scroll) as u16;
        let c_start = area.x + if abs == sr { sc } else { 0 };
        let c_end = area.x
            + if abs == er {
                ec.min(w.saturating_sub(1))
            } else {
                w.saturating_sub(1)
            };
        for col in c_start..=c_end {
            let cell = &mut buffer[(col, screen_row)];
            // 反色（fg/bg 互换）：任何主题、任何终端背景下都一眼可见。
            // 此前铺 select_bg 底色——深色终端里它与背景几乎同色，实测
            // 用户根本看不出「选中了」（数据在、画面像没选）
            cell.modifier.insert(ratatui::style::Modifier::REVERSED);
        }
    }
}

/// 提取选区文本（从完整视觉行数据源提取，不受滚动窗口限制）。
///
/// 选区锚定绝对视觉行 + 相对聊天区列，视觉行缓存里全量存在；
/// 窗口外的选中行同样能提取（buffer 只含可见行，故改用数据源）。
pub fn extract_text(lines: &[Line], sel: &SelectionState) -> String {
    let Some(((sr, sc), (er, ec))) = sel.bounds() else {
        return String::new();
    };
    let mut out = String::new();
    let mut first = true;
    for abs in sr..=er {
        if !first {
            out.push('\n');
        }
        first = false;
        let line = lines.get(abs).map(|l| l.to_string()).unwrap_or_default();
        // 选中列区间：首行从 sc、末行到 ec，中间行全取
        let col_start = if abs == sr { sc as usize } else { 0 };
        let col_end = if abs == er { ec as usize } else { usize::MAX };
        out.push_str(slice_by_width(&line, col_start, col_end).trim_end());
    }
    out
}

/// 按显示宽度切片：取 [start_col, end_col) 内的字符（CJK/emoji 显示宽度 2 计）。
/// 视觉行的列坐标即显示宽度坐标（与 buffer cell 对齐）。
fn slice_by_width(s: &str, start_col: usize, end_col: usize) -> String {
    if start_col == 0 && end_col == usize::MAX {
        return s.to_string();
    }
    let mut out = String::new();
    let mut w = 0usize;
    for c in s.chars() {
        let cw = unicode_width::UnicodeWidthChar::width(c).unwrap_or(0);
        // 字符占显示区间 [w, w+cw)，与选中区间有重叠才保留
        if w + cw > start_col && w < end_col {
            out.push(c);
        }
        w += cw;
    }
    out
}

/// 复制到系统剪贴板：优先 arboard 原生（跨平台，不依赖终端），失败 fallback OSC 52
pub fn osc52_copy(text: &str) -> std::io::Result<()> {
    if let Ok(mut cb) = arboard::Clipboard::new()
        && cb.set_text(text).is_ok()
    {
        return Ok(());
    }
    use base64::Engine as _;
    let b64 = base64::engine::general_purpose::STANDARD.encode(text.as_bytes());
    let seq = format!("\x1b]52;c;{}\x07", b64);
    use std::io::Write;
    let mut out = std::io::stdout();
    out.write_all(seq.as_bytes())?;
    out.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selection_bounds_normalizes() {
        let mut s = SelectionState::default();
        s.start(5, 3);
        s.update(2, 1);
        let ((sr, sc), (er, ec)) = s.bounds().unwrap();
        assert_eq!((sr, sc), (2, 1));
        assert_eq!((er, ec), (5, 3));
    }

    #[test]
    fn selection_single_click_no_select() {
        let mut s = SelectionState::default();
        s.start(5, 5);
        s.update(5, 5); // 同位，视为未拖
        assert!(!s.has_selection()); // focus 未设
    }
}
