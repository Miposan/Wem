//! 自建鼠标文本选择（对标 Claude Code）
//!
//! 选区锚定**绝对视觉行**（聊天内容中的行索引）+ 列（相对聊天区 x），
//! 而非终端 cell —— 这样虚拟滚动时选区跟随内容（不随 ratatui buffer 重建错位）。
//! apply_highlight/extract_text 按当前 scroll 把绝对行映射回窗口内的 buffer cell。

use ratatui::buffer::{Buffer, Cell};
use ratatui::layout::Rect;

use super::theme;

/// 选区状态：anchor（按下）+ focus（拖拽），均为 (绝对视觉行, 列相对聊天区 x)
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
    let Some(((sr, sc), (er, ec))) = sel.bounds() else { return; };
    let visible = area.height as usize;
    let w = area.width;
    for abs in sr..=er {
        if abs < scroll || abs >= scroll + visible {
            continue; // 窗口外
        }
        let screen_row = area.y + (abs - scroll) as u16;
        let c_start = area.x + if abs == sr { sc } else { 0 };
        let c_end = area.x + if abs == er { ec.min(w.saturating_sub(1)) } else { w.saturating_sub(1) };
        for col in c_start..=c_end {
            let cell = &mut buffer[(col, screen_row)];
            // 固定选区底色（对标 Claude Code selectionBg），保留原 fg —— 比 swap 反色更清晰统一
            cell.bg = theme::SELECT_BG;
        }
    }
}

/// 判断 cell 是否为宽字符（CJK / emoji，显示宽度 > 1）：
/// ratatui 中宽字符占 2 个 cell，后一个占位 cell 的 symbol 是空格，
/// 复制时据此跳过占位，避免中文复制后字间多出空格。
fn is_wide_cell(cell: &Cell) -> bool {
    let s = cell.symbol();
    if s.chars().count() == 1 {
        if let Some(c) = s.chars().next() {
            return unicode_width::UnicodeWidthChar::width(c).map(|w| w > 1).unwrap_or(false);
        }
    }
    false
}

/// 提取选区文本（仅当前窗口内的部分；mouse-up 时选区全在窗口，提取完整）
pub fn extract_text(buffer: &Buffer, sel: &SelectionState, scroll: usize, area: Rect) -> String {
    let Some(((sr, sc), (er, ec))) = sel.bounds() else { return String::new(); };
    let visible = area.height as usize;
    let w = area.width;
    let mut out = String::new();
    let mut first = true;
    for abs in sr..=er {
        if abs < scroll || abs >= scroll + visible {
            continue;
        }
        let screen_row = area.y + (abs - scroll) as u16;
        if !first {
            out.push('\n');
        }
        first = false;
        let c_start = area.x + if abs == sr { sc } else { 0 };
        let c_end = area.x + if abs == er { ec.min(w.saturating_sub(1)) } else { w.saturating_sub(1) };
        let mut line = String::new();
        for col in c_start..=c_end {
            let cell = &buffer[(col, screen_row)];
            // CJK 宽字符占 2 cell：占位 cell 的 symbol 是空格，复制时应跳过，
            // 否则中文会变成"权 限 模 式"这种字间空格。
            if col > area.x && cell.symbol() == " " && is_wide_cell(&buffer[(col - 1, screen_row)]) {
                continue;
            }
            let sym = cell.symbol();
            // 保留 │（表格列分隔/代码块边框，结构清晰），只去行尾 padding
            if !sym.is_empty() {
                line.push_str(sym);
            } else {
                line.push(' ');
            }
        }
        out.push_str(line.trim());
    }
    out
}

/// 复制到系统剪贴板：优先 arboard 原生（跨平台，不依赖终端），失败 fallback OSC 52
pub fn osc52_copy(text: &str) -> std::io::Result<()> {
    if let Ok(mut cb) = arboard::Clipboard::new() {
        if cb.set_text(text).is_ok() {
            return Ok(());
        }
    }
    let b64 = base64_encode(text.as_bytes());
    let seq = format!("\x1b]52;c;{}\x07", b64);
    use std::io::Write;
    let mut out = std::io::stdout();
    out.write_all(seq.as_bytes())?;
    out.flush()?;
    Ok(())
}

/// 标准 base64 编码（OSC 52 用，手写避免依赖）
fn base64_encode(data: &[u8]) -> String {
    const TBL: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity((data.len() + 2) / 3 * 4);
    let mut i = 0;
    while i + 3 <= data.len() {
        let b = ((data[i] as u32) << 16) | ((data[i + 1] as u32) << 8) | (data[i + 2] as u32);
        out.push(TBL[((b >> 18) & 0x3f) as usize] as char);
        out.push(TBL[((b >> 12) & 0x3f) as usize] as char);
        out.push(TBL[((b >> 6) & 0x3f) as usize] as char);
        out.push(TBL[(b & 0x3f) as usize] as char);
        i += 3;
    }
    let rem = data.len() - i;
    if rem == 1 {
        let b = (data[i] as u32) << 16;
        out.push(TBL[((b >> 18) & 0x3f) as usize] as char);
        out.push(TBL[((b >> 12) & 0x3f) as usize] as char);
        out.push_str("==");
    } else if rem == 2 {
        let b = ((data[i] as u32) << 16) | ((data[i + 1] as u32) << 8);
        out.push(TBL[((b >> 18) & 0x3f) as usize] as char);
        out.push(TBL[((b >> 12) & 0x3f) as usize] as char);
        out.push(TBL[((b >> 6) & 0x3f) as usize] as char);
        out.push('=');
    }
    out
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

    #[test]
    fn base64_basic() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode("你好".as_bytes()), "5L2g5aW9");
    }
}
