//! InputState — 输入编辑状态（文本/光标/历史/命令补全）
//!
//! 纯输入逻辑，不依赖 chat/agent/scroll。所有方法只修改自身字段。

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

    pub fn insert_char(&mut self, c: char) {
        self.text.insert(self.byte_pos(self.cursor), c);
        self.cursor += 1;
    }

    pub fn insert_newline(&mut self) {
        self.text.insert(self.byte_pos(self.cursor), '\n');
        self.cursor += 1;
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

    pub fn move_home(&mut self) {
        self.cursor = 0;
    }

    pub fn move_end(&mut self) {
        self.cursor = self.char_count();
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
