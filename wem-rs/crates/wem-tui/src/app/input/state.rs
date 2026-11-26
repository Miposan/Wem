//! InputState — 输入编辑状态（文本/光标/历史/命令补全）
//!
//! 纯输入逻辑，不依赖 chat/agent/scroll。所有方法只修改自身字段。
//!
//! 光标是字节偏移（不变量：始终落在 char 边界上）。此前存 char 索引，
//! 每次编辑与移动都要 char_indices().nth(cursor) 从头数一遍，纵向移动
//! 还把整篇 collect 成 Vec<char>——文本一大，每个按键都是 O(n) 加一次
//! 整篇分配。改成字节偏移后：插入/删除是 O(1) 边界算术（String 的搬运是
//! memmove），左右移动只回看/前看一个字符，行内操作的成本只与「那一行」
//! 有关（line_bounds、上下移动都是行内扫描），整篇扫描只剩渲染侧每帧
//! 一次的行号统计。
//!
//! 行 = 以 \n 分界；列 = 行内第几个字符（纵向移动保持列）。

use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

/// 输入框上下两条横线占的行数。内容可视行数 = 区域高 - 它：渲染取窗口、
/// 输入区高度、鼠标点击定位三处都按这个数算，口径只有一处
pub const INPUT_FRAME_ROWS: u16 = 2;

/// 斜杠命令补全候选选中索引
pub struct InputState {
    pub text: String,
    /// 光标：字节偏移（恒在 char 边界上）
    pub cursor: usize,
    pub history: Vec<String>,
    pub history_index: usize,
    /// 历史导航离开当下草稿时的暂存（翻回「现在」恢复——Esc/Ctrl+C 都有
    /// stash，唯独 ↑↓ 这条路此前没有，误按一次草稿就没了）
    pub history_draft: Option<String>,
    pub cmd_selected: usize,
    /// 大粘贴的原文注册表（输入框里只留 [粘贴#N …] 占位符；提交时展开）
    pub pastes: Vec<String>,
    /// 软换行宽度（内容列数）：渲染层每帧按终端宽度回写，↑/↓ 的视觉行导航按它
    /// 折行。0 = 未知 / 不折行（退回逻辑行语义）
    pub wrap_width: usize,
    /// 选区锚点（字节偏移）：与 cursor 一起构成选区 [min, max)。None = 无选区。
    /// 鼠标按下时把光标落点同时记成锚点，拖动只动 cursor——选区是「按住那一格
    /// 到当前光标」的区间。任何编辑或光标移动都清掉它（编辑器常规语义）
    pub sel_anchor: Option<usize>,
    /// 软换行缓存：折行是 O(全文) 的纯函数，大粘贴时每帧重算就是「一段一段
    /// 增加」的元凶之一（学 Codex composer 的 WrapCache）。键是「内容哈希 +
    /// 宽度」——按内容算而不是靠「谁改谁记得 bump」，直写 text 的路径（含
    /// 测试）也自动失效
    wrap_cache: Option<WrapCache>,
}

/// visual_rows 的缓存条目。hash 连同 len 一起比对（FNV-1a 64 位 + 长度，
/// 自然编辑下碰撞概率为零）
struct WrapCache {
    hash: u64,
    width: usize,
    rows: Vec<(usize, usize)>,
}

impl InputState {
    pub fn new() -> Self {
        Self {
            text: String::new(),
            cursor: 0,
            history: Vec::new(),
            pastes: Vec::new(),
            history_index: 0,
            history_draft: None,
            cmd_selected: 0,
            wrap_width: 0,
            sel_anchor: None,
            wrap_cache: None,
        }
    }

    // ─── 选区（鼠标拖选 + 复制；编辑即覆盖）───────────────────

    /// 当前选区（字节区间，start < end）；锚点与光标重合即无选区
    pub fn selection(&self) -> Option<(usize, usize)> {
        let anchor = self.sel_anchor?.min(self.text.len());
        let cursor = self.cursor.min(self.text.len());
        let (a, b) = if anchor < cursor {
            (anchor, cursor)
        } else {
            (cursor, anchor)
        };
        (a < b).then_some((a, b))
    }

    /// 选区文本（复制用；无选区返回 None）
    pub fn selected_text(&self) -> Option<&str> {
        self.selection().map(|(a, b)| &self.text[a..b])
    }

    pub fn clear_selection(&mut self) {
        self.sel_anchor = None;
    }

    /// 有选区就先删掉（打字 / 退格 / 删除都覆盖选区）。返回是否删过
    fn take_selection(&mut self) -> bool {
        let Some((a, b)) = self.selection() else {
            self.sel_anchor = None;
            return false;
        };
        self.text.replace_range(a..b, "");
        self.cursor = a;
        self.sel_anchor = None;
        true
    }

    /// 终端坐标 → 文本字节偏移：点击定位光标、拖动扩展选区都靠它。
    /// 与渲染共用同一份折行（visual_rows）与同一份行偏移规则
    pub fn byte_at_screen(&mut self, area: ratatui::layout::Rect, col: u16, row: u16) -> usize {
        let rows = self.visual_rows();
        let visible = area.height.saturating_sub(INPUT_FRAME_ROWS).max(1) as usize;
        let cursor_row = rows
            .iter()
            .rposition(|(start, _)| *start <= self.cursor.min(self.text.len()))
            .unwrap_or(0);
        let row_off = cursor_row.saturating_sub(visible - 1);
        let rel = row.saturating_sub(area.y + 1) as usize;
        let idx = (row_off + rel).min(rows.len().saturating_sub(1));
        let (start, end) = rows[idx];
        // 内容从 area.x + 2 起（左边框 1 列 + 行首空格 1 列）
        let target = col.saturating_sub(area.x + 2) as usize;
        self.byte_at_display_width(start, end, target)
    }

    // ─── 字符边界（UTF-8 单字符 ≤ 4 字节，都是常数步）─────────

    /// 见自由函数 char_start_before（提问自由文本编辑位复用同一份）
    fn prev_char_start(&self, at: usize) -> usize {
        char_start_before(&self.text, at)
    }

    /// 见自由函数 char_end_at
    fn next_char_end(&self, at: usize) -> usize {
        char_end_at(&self.text, at)
    }

    // ─── 插入 / 基础删除 ─────────────────────────────────────

    pub fn insert_char(&mut self, c: char) {
        self.take_selection();
        self.text.insert(self.cursor, c);
        self.cursor += c.len_utf8();
    }

    pub fn insert_newline(&mut self) {
        self.take_selection();
        self.text.insert(self.cursor, '\n');
        self.cursor += 1;
    }

    /// 粘贴整块插入（bracketed paste；\r\n 归一为 \n，控制字符已由终端层处理）
    /// 大粘贴折叠（CC/Pi 范式）：超过 10 行或 1000 字符的粘贴只留一个
    /// 占位符 [粘贴#N +M行]，原文进注册表、提交时展开——大段文本不再把
    /// 输入框与光标计算撑住，视野干净；小粘贴照常直插
    pub fn insert_paste(&mut self, text: &str) {
        let normalized = text.replace("\r\n", "\n").replace('\r', "");
        let lines = normalized.lines().count();
        if normalized.chars().count() <= 1000 && lines <= 10 {
            self.insert_text(&normalized);
            return;
        }
        self.pastes.push(normalized);
        let placeholder = format!("[粘贴#{} +{lines}行]", self.pastes.len());
        self.insert_text(&placeholder);
    }

    /// 展开占位符为粘贴原文（提交时调用）。占位符被用户改坏则保留字面——
    /// 改动是用户主动做的，不猜测意图
    pub fn expand_pastes(&self) -> String {
        let mut out = self.text.clone();
        for (i, p) in self.pastes.iter().enumerate() {
            out = out.replace(&format!("[粘贴#{} +{}行]", i + 1, p.lines().count()), p);
        }
        out
    }

    pub fn insert_text(&mut self, text: &str) {
        let normalized = text.replace("\r\n", "\n").replace('\r', "");
        self.take_selection();
        self.text.insert_str(self.cursor, &normalized);
        self.cursor += normalized.len();
    }

    pub fn backspace(&mut self) {
        if self.take_selection() {
            return;
        }
        if self.cursor > 0 {
            let prev = self.prev_char_start(self.cursor);
            self.text.replace_range(prev..self.cursor, "");
            self.cursor = prev;
        }
    }

    pub fn delete(&mut self) {
        if self.take_selection() {
            return;
        }
        if self.cursor < self.text.len() {
            let next = self.next_char_end(self.cursor);
            self.text.replace_range(self.cursor..next, "");
        }
    }

    /// 删除 [from, to) 字节区间（from <= to 且都在边界上；调用方保证合法）
    fn delete_bytes(&mut self, from: usize, to: usize) {
        if from < to {
            self.text.replace_range(from..to, "");
        }
    }

    // ─── 行推导（行 = 以 \n 分界；成本只与本行有关）────────────

    /// 光标所在行的 [行首, 行尾) 字节区间（不含换行符）
    pub fn line_bounds(&self) -> (usize, usize) {
        let start = self.text[..self.cursor]
            .rfind('\n')
            .map(|i| i + 1)
            .unwrap_or(0);
        let end = self.text[self.cursor..]
            .find('\n')
            .map(|i| self.cursor + i)
            .unwrap_or(self.text.len());
        (start, end)
    }

    /// 总行数（测试观察量：长文本编辑断言行数没有跑偏）
    #[cfg(test)]
    pub fn line_count(&self) -> usize {
        if self.text.is_empty() {
            1
        } else {
            self.text.matches('\n').count() + 1
        }
    }

    /// 光标是否在首行（测试观察量）
    #[cfg(test)]
    pub fn on_first_line(&self) -> bool {
        !self.text[..self.cursor].contains('\n')
    }

    /// 光标是否在末行（测试观察量）
    #[cfg(test)]
    pub fn on_last_line(&self) -> bool {
        !self.text[self.cursor..].contains('\n')
    }

    // ─── 视觉行（软换行；导航与渲染共用同一份折行）──────────────

    /// 当前折行结果（软换行；wrap_width 为 0 时退化成逻辑行——一行一条）。
    /// 未变时直接克隆缓存（折行是大头，克隆只是行区间元组的浅拷贝）
    pub fn visual_rows(&mut self) -> Vec<(usize, usize)> {
        let hash = fnv1a(&self.text);
        if let Some(c) = &self.wrap_cache
            && c.hash == hash
            && c.width == self.wrap_width
        {
            return c.rows.clone();
        }
        let rows = wrap_rows(&self.text, self.wrap_width);
        self.wrap_cache = Some(WrapCache {
            hash,
            width: self.wrap_width,
            rows: rows.clone(),
        });
        rows
    }

    /// 光标所在的视觉行下标（起始字节 ≤ cursor 的最后一行）
    fn cursor_row(&self, rows: &[(usize, usize)]) -> usize {
        visual_row_of(rows, self.cursor)
    }

    /// 光标在本视觉行内的显示列（自该行起点算）
    fn display_col(&self, row: (usize, usize)) -> usize {
        display_col(&self.text, row, self.cursor)
    }

    /// 视觉行 [start, end) 内「显示列 target」处的字节位置：钳到行尾，宽字符
    /// 不撕半（加上该字符会超过 target 就停在这之前）
    fn byte_at_display_width(&self, start: usize, end: usize, target: usize) -> usize {
        byte_at_display_width(&self.text, start, end, target)
    }

    // ─── 移动 ────────────────────────────────────────────────

    pub fn move_left(&mut self) {
        self.sel_anchor = None;
        if self.cursor > 0 {
            self.cursor = self.prev_char_start(self.cursor);
        }
    }

    pub fn move_right(&mut self) {
        self.sel_anchor = None;
        if self.cursor < self.text.len() {
            self.cursor = self.next_char_end(self.cursor);
        }
    }

    /// Home / Ctrl+A：当前行行首
    pub fn move_home(&mut self) {
        self.sel_anchor = None;
        self.cursor = self.line_bounds().0;
    }

    /// End / Ctrl+E：当前行行尾
    pub fn move_end(&mut self) {
        self.sel_anchor = None;
        self.cursor = self.line_bounds().1;
    }

    /// Ctrl+Home：整框首
    pub fn move_box_home(&mut self) {
        self.sel_anchor = None;
        self.cursor = 0;
    }

    /// Ctrl+End：整框尾
    pub fn move_box_end(&mut self) {
        self.sel_anchor = None;
        self.cursor = self.text.len();
    }

    /// 上移一个视觉行（保持列，钳到行尾）。已在首视觉行返回 false
    ///（调用方转历史/命令菜单）。软换行宽度取 wrap_width——为 0 时即逻辑行
    ///（等价旧行为）
    pub fn move_up(&mut self) -> bool {
        self.sel_anchor = None;
        let rows = self.visual_rows();
        let cur = self.cursor_row(&rows);
        if cur == 0 {
            return false;
        }
        let col = self.display_col(rows[cur]);
        let (start, end) = rows[cur - 1];
        self.cursor = self.byte_at_display_width(start, end, col);
        true
    }

    /// 下移一个视觉行（保持列，钳到行尾）。已在末视觉行返回 false
    pub fn move_down(&mut self) -> bool {
        self.sel_anchor = None;
        let rows = self.visual_rows();
        let cur = self.cursor_row(&rows);
        if cur + 1 >= rows.len() {
            return false;
        }
        let col = self.display_col(rows[cur]);
        let (start, end) = rows[cur + 1];
        self.cursor = self.byte_at_display_width(start, end, col);
        true
    }

    /// Alt+B：左移一个词（WORD 语义：先跳空白再跳非空白段）
    pub fn move_word_left(&mut self) {
        self.sel_anchor = None;
        self.cursor = self.word_back_byte();
    }

    /// Alt+F：右移一个词（WORD 语义）
    pub fn move_word_right(&mut self) {
        self.sel_anchor = None;
        self.cursor = self.word_forward_byte();
    }

    /// 光标右侧一个词的终点（WORD 语义；词移与删词共用）
    fn word_forward_byte(&self) -> usize {
        let mut i = self.cursor;
        while let Some(c) = self.char_at(i) {
            if !c.is_whitespace() {
                break;
            }
            i = self.next_char_end(i);
        }
        while let Some(c) = self.char_at(i) {
            if c.is_whitespace() {
                break;
            }
            i = self.next_char_end(i);
        }
        i
    }

    /// Alt+D：删后一个词（与 Ctrl+W / Alt+Backspace 的删前词对称）
    pub fn delete_word_forward(&mut self) {
        let end = self.word_forward_byte();
        self.delete_bytes(self.cursor, end);
    }

    /// 某个字节位置上的字符（边界处）
    fn char_at(&self, at: usize) -> Option<char> {
        self.text[at..].chars().next()
    }

    /// 光标左侧一个词的起点（WORD 语义；删词与词移共用）
    fn word_back_byte(&self) -> usize {
        let mut i = self.cursor;
        while i > 0 {
            let prev = self.prev_char_start(i);
            if !self.text[prev..i].starts_with(char::is_whitespace) {
                break;
            }
            i = prev;
        }
        while i > 0 {
            let prev = self.prev_char_start(i);
            if self.text[prev..i].starts_with(char::is_whitespace) {
                break;
            }
            i = prev;
        }
        i
    }

    // ─── 行级删除 ────────────────────────────────────────────

    /// Ctrl+U：删至行首；已在行首则吃掉上一行末尾的换行（readline 语义）
    ///
    /// 第二下开始逐行清空——只删「行首→光标」的话，光标到行首后
    /// 后面每一按都是空操作，多行输入根本清不干净
    pub fn delete_to_line_start(&mut self) {
        let start = self.line_bounds().0;
        if self.cursor == start {
            if start > 0 {
                self.delete_bytes(start - 1, self.cursor);
                self.cursor = start - 1;
            }
            return;
        }
        self.delete_bytes(start, self.cursor);
        self.cursor = start;
    }

    /// Ctrl+K：删至行尾；已在行尾则吃掉行尾换行（与 Ctrl+U 对称）
    pub fn delete_to_line_end(&mut self) {
        let end = self.line_bounds().1;
        if self.cursor == end {
            if end < self.text.len() {
                self.delete_bytes(self.cursor, end + 1);
            }
            return;
        }
        self.delete_bytes(self.cursor, end);
    }

    /// Ctrl+W / Alt+Backspace：删前一个词
    pub fn delete_word_back(&mut self) {
        let target = self.word_back_byte();
        self.delete_bytes(target, self.cursor);
        self.cursor = target;
    }

    // ─── 历史 ────────────────────────────────────────────────

    /// 记录历史（Ctrl+R 搜索数据源）：相邻去重（连发同一条只记一次）+
    /// 上限 500 条（防无限增长；搜索列表随之收敛）
    pub fn push_history(&mut self, text: &str) {
        if self.history.last().map(String::as_str) == Some(text) {
            return;
        }
        self.history.push(text.to_string());
        if self.history.len() > 500 {
            self.history.remove(0);
        }
    }

    /// 历史上翻（↑）
    pub fn history_prev(&mut self) {
        if self.history.is_empty() {
            return;
        }
        if self.history_index == 0 {
            self.history_draft = Some(self.text.clone());
        }
        if self.history_index < self.history.len() {
            self.history_index += 1;
        }
        let idx = self.history.len().saturating_sub(self.history_index);
        self.text = self.history[idx].clone();
        self.cursor = self.text.len();
    }

    /// 历史下翻（↓）
    pub fn history_next(&mut self) {
        // 没在翻历史：↓ 不动草稿（否则正在打的字会被空历史清掉）
        if self.history_index == 0 {
            return;
        }
        if self.history_index > 1 {
            self.history_index -= 1;
            let idx = self.history.len().saturating_sub(self.history_index);
            self.text = self.history[idx].clone();
            self.cursor = self.text.len();
        } else {
            self.history_index = 0;
            // 回到「现在」：恢复离开时的草稿（没有暂存才落空）
            self.text = self.history_draft.take().unwrap_or_default();
            self.cursor = self.text.len();
        }
    }

    /// 清空（cancel/clear 等）
    pub fn clear(&mut self) {
        self.text.clear();
        self.cursor = 0;
        self.history_index = 0;
        self.history_draft = None;
        self.pastes.clear();
    }
}

/// FNV-1a 64 位内容哈希（折行缓存的键）：O(全文) 但只有一次字节扫 + 整数乘，
/// 比折行本身便宜两个数量级
fn fnv1a(s: &str) -> u64 {
    s.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

/// 软换行：把文本按内容宽度折成视觉行，返回每行的字节区间 [start, end)。
///
/// 逻辑行以 \n 分界。同一逻辑行内相邻视觉行的字节相邻（end == 下一行 start），
/// 跨逻辑行之间隔着那个 \n（字节不相邻）——光标定位据此区分「行尾」与「下一
/// 行行首」。空逻辑行占一条空区间（start == end）。宽度 0 不折行（退化逻辑行）。
/// 逐字符按显示宽度累加（中文占 2 列），行首单个超宽字符放行以免空行死循环。
/// 导航（InputState::visual_rows）与渲染（ui::input）共用这一份实现。
pub fn wrap_rows(text: &str, width: usize) -> Vec<(usize, usize)> {
    let mut rows = Vec::new();
    let mut row_start = 0usize;
    let mut w = 0usize;
    for (i, ch) in text.char_indices() {
        if ch == '\n' {
            rows.push((row_start, i));
            row_start = i + 1;
            w = 0;
            continue;
        }
        let cw = UnicodeWidthChar::width(ch).unwrap_or(0);
        if width > 0 && w + cw > width && row_start < i {
            rows.push((row_start, i));
            row_start = i;
            w = 0;
        }
        w += cw;
    }
    rows.push((row_start, text.len()));
    rows
}

// ─── 文本编辑原语（字符边界 + 显示列）─────────────────────────
//
// 单行文本字段的公共动作：中文按显示宽度算列、任何位置都不切进多字节字符。
// 主输入框（InputState）与提问自由文本（agent_comm::FreeText）共用——两处
// 折行都由 wrap_rows 出，这里再给「光标落在哪个视觉行 / 第几显示列 / 回到某列」
// 三个换算，保证渲染、左右移、上下移口径一致。

/// at 处字符的起始字节（at 必须是边界且 > 0 时才调用）。UTF-8 的续字节
/// 形如 10xxxxxx——从 at-1 往前跳过它们即得字符起点
pub fn char_start_before(text: &str, at: usize) -> usize {
    let b = text.as_bytes();
    let mut i = at.saturating_sub(1);
    while i > 0 && (b[i] & 0xC0) == 0x80 {
        i -= 1;
    }
    i
}

/// at 处字符的结束字节（at 必须是边界且 < len 时才调用）
pub fn char_end_at(text: &str, at: usize) -> usize {
    let b = text.as_bytes();
    let mut i = at + 1;
    while i < b.len() && (b[i] & 0xC0) == 0x80 {
        i += 1;
    }
    i
}

/// 光标所在的视觉行下标（起始字节 ≤ cursor 的最后一行）
pub fn visual_row_of(rows: &[(usize, usize)], cursor: usize) -> usize {
    rows.iter()
        .rposition(|(start, _)| *start <= cursor)
        .unwrap_or(0)
}

/// 光标在视觉行 row 内的显示列（自该行起点算，中文占 2 列）
pub fn display_col(text: &str, row: (usize, usize), cursor: usize) -> usize {
    text[row.0..cursor.min(row.1)].width()
}

/// 视觉行 [start, end) 内「显示列 target」处的字节位置：钳到行尾，宽字符不撕半
///（加上该字符会超过 target 就停在它之前）
pub fn byte_at_display_width(text: &str, start: usize, end: usize, target: usize) -> usize {
    let mut i = start;
    let mut w = 0;
    while i < end {
        // i 恒在字符边界上（起点是行首、每次经 char_end_at 前移），next 不落空
        let c = text[i..].chars().next().expect("i 在字符边界上");
        let cw = UnicodeWidthChar::width(c).unwrap_or(0);
        if w + cw > target {
            break;
        }
        w += cw;
        i = char_end_at(text, i);
    }
    i
}

impl Default for InputState {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 快捷构造：文本 + 光标（字节偏移；测试全用 ASCII 与中文两种）
    fn input(text: &str, cursor: usize) -> InputState {
        InputState {
            cursor: cursor.min(text.len()),
            ..InputState::new()
        }
        .with_text(text)
    }

    impl InputState {
        fn with_text(mut self, text: &str) -> Self {
            self.text = text.to_string();
            if self.cursor > self.text.len() {
                self.cursor = self.text.len();
            }
            self
        }
    }

    /// Ctrl+U 连按逐行清空：行首再按吃掉上一行的换行（readline 语义）。
    /// 只删「行首→光标」时，光标到行首后每按一次都是空操作——
    /// 多行输入清不干净（用户实拍）
    #[test]
    fn ctrl_u_clears_lines_one_by_one() {
        let mut s = input("abc\ndef\ngh", 11);
        s.delete_to_line_start();
        assert_eq!(s.text, "abc\ndef\n", "第一按清掉末行内容");
        s.delete_to_line_start();
        assert_eq!(s.text, "abc\ndef", "第二按在行首：吃掉上一行的换行");
        s.delete_to_line_start();
        assert_eq!(s.text, "abc\n", "第三按清掉上一行内容");
    }

    /// Ctrl+K 与 Ctrl+U 对称：光标已在行尾时吃掉行尾换行
    #[test]
    fn ctrl_k_joins_lines_at_line_end() {
        let mut s = input("abc\ndef", 3);
        s.delete_to_line_end();
        assert_eq!(s.text, "abcdef");
    }

    #[test]
    fn line_bounds_and_moves() {
        // 三行：行首 0；第二行 [4, 7)
        let mut s = input("abc\ndef\ngh", 5);
        s.move_home();
        assert_eq!(s.cursor, 4, "Home 到当前行首");
        s.move_end();
        assert_eq!(s.cursor, 7, "End 到当前行行尾");

        let mut s = input("abcdef", 3);
        s.move_box_home();
        assert_eq!(s.cursor, 0);
        s.move_box_end();
        assert_eq!(s.cursor, 6);
    }

    #[test]
    fn vertical_moves_keep_column_clamped() {
        // 光标在第二行行尾，上移后列被钳到首行行尾
        let mut s = input("ab\nlonger\nc", 9);
        assert!(s.move_up());
        assert_eq!(s.cursor, 2, "上移钳到首行行尾");
        assert!(s.on_first_line());
        assert!(!s.move_up(), "首行再上移返回 false");

        // 下移到末行（"ab\nlonger\nc"：第二行从 3 起，col 2 → 5）
        let mut s = input("ab\nlonger\nc", 2);
        assert!(s.move_down());
        assert_eq!(s.cursor, 5, "保持列（第 2 列）");
        assert!(s.move_down());
        assert_eq!(s.cursor, 11, "下移钳到末行行尾（col 2 < 行长 1）");
        assert!(!s.move_down(), "末行再下移返回 false");
    }

    /// 软换行下的 ↑/↓：按视觉行移动并保持显示列（wrap_width 由渲染层每帧回写）
    #[test]
    fn vertical_moves_cross_soft_wrapped_rows() {
        let mut s = InputState::new();
        s.wrap_width = 4;
        s.text = "abcdefgh".into(); // 折成 [0,4) 与 [4,8)
        assert_eq!(s.visual_rows(), vec![(0, 4), (4, 8)]);
        s.cursor = 6; // 第 2 视觉行、行内第 2 显示列
        assert!(s.move_up());
        assert_eq!(s.cursor, 2, "上移到上一视觉行的同一显示列");
        assert!(s.move_down());
        assert_eq!(s.cursor, 6, "下移回原列");
        s.cursor = 8;
        assert!(!s.move_down(), "末视觉行再下移返回 false");
        s.cursor = 1;
        assert!(!s.move_up(), "首视觉行再上移返回 false");
    }

    /// 软换行按显示宽度断（中文占 2 列）；逻辑换行与软换行并存；空行占一行；
    /// 宽度 0 退化不折行
    #[test]
    fn wrap_rows_breaks_by_display_width() {
        assert_eq!(wrap_rows("hello", 10), vec![(0, 5)], "装得下：一行");
        assert_eq!(
            wrap_rows("你好世界", 4),
            vec![(0, 6), (6, 12)],
            "中文按显示宽度折"
        );
        assert_eq!(
            wrap_rows("abcd\nxy", 4),
            vec![(0, 4), (5, 7)],
            "逻辑换行 + 软换行并存（\n 处字节不相邻）"
        );
        assert_eq!(wrap_rows("", 4), vec![(0, 0)], "空文本占一行");
        assert_eq!(
            wrap_rows("a\n\nb", 4),
            vec![(0, 1), (2, 2), (3, 4)],
            "空逻辑行占一行"
        );
        assert_eq!(wrap_rows("abc", 0), vec![(0, 3)], "宽度 0 不折行");
    }

    #[test]
    fn line_deletes() {
        let mut s = input("hello world", 8);
        s.delete_to_line_start();
        assert_eq!(s.text, "rld");
        assert_eq!(s.cursor, 0);

        let mut s = input("hello world", 5);
        s.delete_to_line_end();
        assert_eq!(s.text, "hello");
        assert_eq!(s.cursor, 5);
    }

    #[test]
    fn word_back_delete_and_moves() {
        // cursor 12 = "baz" 词尾；删词删到词首（9），保留前导空白（readline 语义）
        let mut s = input("foo bar  baz", 12);
        s.delete_word_back();
        assert_eq!(s.text, "foo bar  ");
        assert_eq!(s.cursor, 9);

        let mut s = input("foo bar baz", 7);
        s.move_word_left();
        assert_eq!(s.cursor, 4, "回到 bar 词首");
        s.move_word_right();
        assert_eq!(s.cursor, 7, "词首跳到词尾（停空格前）");
        s.move_word_right();
        assert_eq!(s.cursor, 11, "跳空白再跳整个词到 baz 词尾");
    }

    #[test]
    fn paste_normalizes_crlf_and_moves_cursor() {
        let mut s = input("ab", 2);
        s.insert_text("x\r\ny");
        assert_eq!(s.text, "abx\ny");
        assert_eq!(s.cursor, 5, "光标随粘贴内容推进");
    }

    /// 中文（多字节）：左右移动、插入、删除都落在 char 边界上——
    /// 光标改字节偏移后最容易出的错就是把一个汉字劈成两半
    #[test]
    fn multibyte_edits_stay_on_char_boundaries() {
        // 选区与编辑的关系在 selection_basics 里单独覆盖
        let mut s = input("中文ab", 0);
        s.move_end();
        assert_eq!(s.cursor, 8, "行尾 = 字节长度");
        s.move_left();
        assert_eq!(s.cursor, 7, "左移一个 ASCII");
        s.move_left();
        assert_eq!(s.cursor, 6, "左移一个汉字（3 字节）");
        assert!(s.text.is_char_boundary(s.cursor));
        s.backspace();
        assert_eq!(s.text, "中ab", "退格吃掉整个汉字");
        s.insert_char('文');
        assert_eq!(s.text, "中文ab");
        assert_eq!(s.cursor, 6);
        s.delete();
        assert_eq!(s.text, "中文b");
        // 行内列按显示宽度算（中文占 2 列）：三行各含汉字，纵向移动保持显示列
        let mut s = input("中文\nabcd\n哈哈", 0);
        s.move_end();
        assert_eq!(s.cursor, 6);
        assert!(s.move_down());
        assert_eq!(s.cursor, 6 + 1 + 4, "下移保持第 4 显示列（中文各占 2 列）");
        assert!(s.move_down());
        assert_eq!(s.cursor, 6 + 1 + 4 + 1 + 6, "末行钳到行尾（该行只有 2 字）");
    }

    #[test]
    fn push_history_dedupes_adjacent_and_caps() {
        let mut s = InputState::new();
        // 相邻重复只记一次
        s.push_history("hi");
        s.push_history("hi");
        s.push_history("world");
        assert_eq!(s.history, vec!["hi", "world"]);
        // 不相邻重复保留（搜索时两条都可见，符合 shell 历史语义）
        s.push_history("hi");
        assert_eq!(s.history, vec!["hi", "world", "hi"]);
        // 上限 500：超出后从头部淘汰
        let mut s = InputState::new();
        for i in 0..520 {
            s.push_history(&format!("cmd-{i}"));
        }
        assert_eq!(s.history.len(), 500);
        assert_eq!(s.history.first().map(String::as_str), Some("cmd-20"));
        assert_eq!(s.history.last().map(String::as_str), Some("cmd-519"));
    }

    /// 大文本下的编辑正确性：几千行、几十万字符里逐字编辑，光标与文本
    /// 始终自洽（这是 O(1) 边界算术最容易在长文本边界上出错的地方）
    #[test]
    fn large_text_edits_stay_consistent() {
        let mut s = InputState::new();
        let block = "中文行内容 abcdef\n";
        s.insert_text(&block.repeat(2000));
        assert_eq!(s.line_count(), 2001);
        s.move_box_home();
        // 在开头插入、删掉、再删除一个汉字
        s.insert_char('首');
        assert_eq!(&s.text[..3], "首");
        s.delete();
        s.delete();
        assert_eq!(s.line_count(), 2001);
        // 末尾退格：删掉换行后行数减一
        s.move_box_end();
        s.backspace();
        assert_eq!(s.line_count(), 2000);
        assert_eq!(s.cursor, s.text.len());
        // 纵向移动跨过整篇：行号语义在长文本上仍然对
        s.move_box_home();
        assert!(s.on_first_line());
        let mut down = 0;
        while s.move_down() {
            down += 1;
        }
        assert_eq!(down, 1999, "从首行能下移到第 2000 行");
        assert!(s.on_last_line());
    }

    /// 选区：锚点到光标之间即选区；打字 / 退格 / 删除都先吃掉选区（编辑器常规
    /// 语义）；任何光标移动都清掉选区——否则「点了别处却还在选区里」很怪
    #[test]
    fn selection_basics() {
        let mut s = input("hello world", 5);
        assert!(s.selection().is_none(), "只有光标没有锚点 = 无选区");

        s.sel_anchor = Some(0);
        assert_eq!(s.selection(), Some((0, 5)), "选区 = 锚点到光标");
        assert_eq!(s.selected_text(), Some("hello"));

        // 反向拖选（锚点在后）同样归一成 (小, 大)
        s.cursor = 11;
        s.sel_anchor = Some(6);
        assert_eq!(s.selection(), Some((6, 11)));

        // 打字覆盖选区
        s.sel_anchor = Some(0);
        s.cursor = 5;
        s.insert_char('X');
        assert_eq!(s.text, "X world");
        assert_eq!(s.cursor, 1);
        assert!(s.selection().is_none(), "编辑后选区清空");

        // 退格覆盖选区
        s.cursor = 7;
        s.sel_anchor = Some(1);
        s.backspace();
        assert_eq!(s.text, "X", "整段选区被一个退格吃掉");
        assert_eq!(s.cursor, 1);

        // 移动光标清选区
        s.text = "abcd".into();
        s.cursor = 2;
        s.sel_anchor = Some(0);
        s.move_right();
        assert!(s.selection().is_none(), "移动光标应清掉选区");
    }
}
