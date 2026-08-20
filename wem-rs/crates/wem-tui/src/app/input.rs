//! InputState — 输入编辑状态（文本/光标/历史/命令补全）
//!
//! 纯输入逻辑，不依赖 chat/agent/scroll。所有方法只修改自身字段。
//! 光标是 char 索引（多字节安全）；行编辑键（行首尾/删词/多行上下移动）
//! 都基于「行 = 以 \n 分界」的推导，无需独立行缓存。

/// 斜杠命令补全候选选中索引
pub struct InputState {
    pub text: String,
    pub cursor: usize,
    pub history: Vec<String>,
    pub history_index: usize,
    pub cmd_selected: usize,
}

impl InputState {
    pub fn new() -> Self {
        Self {
            text: String::new(),
            cursor: 0,
            history: Vec::new(),
            history_index: 0,
            cmd_selected: 0,
        }
    }

    pub fn byte_pos(&self, char_idx: usize) -> usize {
        self.text
            .char_indices()
            .nth(char_idx)
            .map(|(i, _)| i)
            .unwrap_or(self.text.len())
    }

    pub fn char_count(&self) -> usize {
        self.text.chars().count()
    }

    // ─── 插入 / 基础删除 ─────────────────────────────────────

    pub fn insert_char(&mut self, c: char) {
        self.text.insert(self.byte_pos(self.cursor), c);
        self.cursor += 1;
    }

    pub fn insert_newline(&mut self) {
        self.text.insert(self.byte_pos(self.cursor), '\n');
        self.cursor += 1;
    }

    /// 粘贴整块插入（bracketed paste；\r\n 归一为 \n，控制字符已由终端层处理）
    pub fn insert_text(&mut self, text: &str) {
        let normalized = text.replace("\r\n", "\n").replace('\r', "");
        let at = self.byte_pos(self.cursor);
        self.text.insert_str(at, &normalized);
        self.cursor += normalized.chars().count();
    }

    pub fn backspace(&mut self) {
        if self.cursor > 0 {
            self.cursor -= 1;
            self.text.remove(self.byte_pos(self.cursor));
        }
    }

    pub fn delete(&mut self) {
        if self.cursor < self.char_count() {
            self.text.remove(self.byte_pos(self.cursor));
        }
    }

    /// 删除 [from, to) char 区间（from <= to；调用方保证边界合法）
    fn delete_range(&mut self, from: usize, to: usize) {
        if from >= to {
            return;
        }
        let b_from = self.byte_pos(from);
        let b_to = self.byte_pos(to);
        self.text.replace_range(b_from..b_to, "");
    }

    // ─── 行推导（行 = 以 \n 分界）────────────────────────────

    /// 光标所在行的 [行首, 行尾) char 区间（不含换行符）
    fn line_bounds(&self) -> (usize, usize) {
        let chars: Vec<char> = self.text.chars().collect();
        let mut start = self.cursor.min(chars.len());
        while start > 0 && chars[start - 1] != '\n' {
            start -= 1;
        }
        let mut end = self.cursor.min(chars.len());
        while end < chars.len() && chars[end] != '\n' {
            end += 1;
        }
        (start, end)
    }

    /// 光标所在行号（0 起）
    fn cursor_line(&self) -> usize {
        self.text.chars().take(self.cursor).filter(|c| *c == '\n').count()
    }

    /// 总行数（布局计算输入框高度用）
    pub fn line_count(&self) -> usize {
        if self.text.is_empty() {
            1
        } else {
            self.text.matches('\n').count() + 1
        }
    }

    pub fn on_first_line(&self) -> bool {
        self.cursor_line() == 0
    }

    pub fn on_last_line(&self) -> bool {
        self.cursor_line() + 1 == self.line_count()
    }

    // ─── 移动 ────────────────────────────────────────────────

    pub fn move_left(&mut self) {
        if self.cursor > 0 {
            self.cursor -= 1;
        }
    }

    pub fn move_right(&mut self) {
        if self.cursor < self.char_count() {
            self.cursor += 1;
        }
    }

    /// Home / Ctrl+A：当前行行首
    pub fn move_home(&mut self) {
        self.cursor = self.line_bounds().0;
    }

    /// End / Ctrl+E：当前行行尾
    pub fn move_end(&mut self) {
        self.cursor = self.line_bounds().1;
    }

    /// Ctrl+Home：整框首
    pub fn move_box_home(&mut self) {
        self.cursor = 0;
    }

    /// Ctrl+End：整框尾
    pub fn move_box_end(&mut self) {
        self.cursor = self.char_count();
    }

    /// 上移一行（保持列，钳到行尾）。已在首行返回 false（调用方转历史/命令菜单）
    pub fn move_up(&mut self) -> bool {
        let (start, _) = self.line_bounds();
        if start == 0 {
            return false;
        }
        let col = self.cursor - start;
        let chars: Vec<char> = self.text.chars().collect();
        let prev_end = start - 1; // 上一行结尾后的 \n 位置
        let mut prev_start = prev_end;
        while prev_start > 0 && chars[prev_start - 1] != '\n' {
            prev_start -= 1;
        }
        self.cursor = (prev_start + col).min(prev_end);
        true
    }

    /// 下移一行（保持列，钳到行尾）。已在末行返回 false
    pub fn move_down(&mut self) -> bool {
        let chars: Vec<char> = self.text.chars().collect();
        let (start, end) = self.line_bounds();
        if end >= chars.len() {
            return false; // 末行（end 停在文本尾）
        }
        let col = self.cursor - start;
        let next_start = end + 1; // 跳过 \n
        let mut next_end = next_start;
        while next_end < chars.len() && chars[next_end] != '\n' {
            next_end += 1;
        }
        self.cursor = (next_start + col).min(next_end);
        true
    }

    /// Alt+B：左移一个词（WORD 语义：先跳空白再跳非空白段）
    pub fn move_word_left(&mut self) {
        self.cursor = self.word_back_pos();
    }

    /// Alt+F：右移一个词（WORD 语义）
    pub fn move_word_right(&mut self) {
        let chars: Vec<char> = self.text.chars().collect();
        let mut i = self.cursor;
        while i < chars.len() && chars[i].is_whitespace() {
            i += 1;
        }
        while i < chars.len() && !chars[i].is_whitespace() {
            i += 1;
        }
        self.cursor = i;
    }

    /// 光标左侧一个词的起点（WORD 语义；删词与词移共用）
    fn word_back_pos(&self) -> usize {
        let chars: Vec<char> = self.text.chars().collect();
        let mut i = self.cursor;
        while i > 0 && chars[i - 1].is_whitespace() {
            i -= 1;
        }
        while i > 0 && !chars[i - 1].is_whitespace() {
            i -= 1;
        }
        i
    }

    // ─── 行级删除 ────────────────────────────────────────────

    /// Ctrl+U：删至行首
    pub fn delete_to_line_start(&mut self) {
        let start = self.line_bounds().0;
        self.delete_range(start, self.cursor);
        self.cursor = start;
    }

    /// Ctrl+K：删至行尾
    pub fn delete_to_line_end(&mut self) {
        let end = self.line_bounds().1;
        self.delete_range(self.cursor, end);
    }

    /// Ctrl+W / Alt+Backspace：删前一个词
    pub fn delete_word_back(&mut self) {
        let target = self.word_back_pos();
        self.delete_range(target, self.cursor);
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
        if self.history_index < self.history.len() {
            self.history_index += 1;
        }
        let idx = self.history.len().saturating_sub(self.history_index);
        self.text = self.history[idx].clone();
        self.cursor = self.char_count();
    }

    /// 历史下翻（↓）
    pub fn history_next(&mut self) {
        if self.history_index > 1 {
            self.history_index -= 1;
            let idx = self.history.len().saturating_sub(self.history_index);
            self.text = self.history[idx].clone();
            self.cursor = self.char_count();
        } else {
            self.history_index = 0;
            self.text.clear();
            self.cursor = 0;
        }
    }

    /// 清空（cancel/clear 等）
    pub fn clear(&mut self) {
        self.text.clear();
        self.cursor = 0;
        self.history_index = 0;
    }
}

impl Default for InputState {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 快捷构造：文本 + 光标位置（char 索引）
    fn input(text: &str, cursor: usize) -> InputState {
        InputState { cursor, ..InputState::new() }.with_text(text)
    }

    impl InputState {
        fn with_text(mut self, text: &str) -> Self {
            self.text = text.to_string();
            if self.cursor > self.char_count() {
                self.cursor = self.char_count();
            }
            self
        }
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

        // 下移到末行（"ab\nlonger\nc"：第二行从 char 3 起，col 2 → 3+2=5）
        let mut s = input("ab\nlonger\nc", 2);
        assert!(s.move_down());
        assert_eq!(s.cursor, 5, "保持列（第 2 列）");
        assert!(s.move_down());
        assert_eq!(s.cursor, 11, "下移钳到末行行尾（col 2 < 行长 1）");
        assert!(!s.move_down(), "末行再下移返回 false");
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
        // cursor 12 = "baz" 词尾；删词删到词首（index 9），保留前导空白（readline 语义）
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
}
