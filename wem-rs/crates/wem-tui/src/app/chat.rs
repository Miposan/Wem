//! ChatState — 对话条目状态（消息列表/流式缓冲/折叠状态）
//!
//! 纯对话显示逻辑，不依赖 input/scroll/agent。

use std::cell::OnceCell;
use std::collections::HashSet;
use std::sync::Arc;

use crate::ui::markdown::ParsedMarkdown;

/// 对话条目（对齐 TUI 的 ChatEntry）
#[derive(Debug, Clone)]
pub enum ChatEntry {
    UserMessage { text: String },
    AssistantText {
        text: String,
        thinking: Option<String>,
        #[allow(clippy::type_complexity)]
        parsed: OnceCell<Arc<ParsedMarkdown>>,
    },
    ToolCard {
        id: String,
        name: String,
        args_summary: String,
        status: ToolCallStatus,
        result: Option<String>,
        /// 开始时刻（执行中的卡片显示已耗时；历史重建的卡片用占位值，不显示）
        started: std::time::Instant,
    },
    SystemInfo { text: String },
    Error { text: String },
}

#[derive(Debug, Clone, PartialEq)]
pub enum ToolCallStatus {
    Running,
    Done,
    Error,
}

pub struct ChatState {
    pub entries: Vec<ChatEntry>,
    pub streaming_text: String,
    pub streaming_thinking: String,
    pub step: u32,
    pub max_steps: u32,
    /// 已展开 thinking 的 entry 索引集合（默认全折叠）
    pub thinking_expanded: HashSet<usize>,
    /// 已展开工具调用的 entry 索引集合（默认全折叠）
    pub tool_expanded: HashSet<usize>,
    /// 本帧 thinking 折叠行的 (row, entry_idx)，渲染时重建，供鼠标点击命中
    pub thinking_click_rows: Vec<(u16, usize)>,
    /// 本帧工具调用折叠行的 (row, entry_idx)，渲染时重建，供鼠标点击命中
    pub tool_click_rows: Vec<(u16, usize)>,
}

impl ChatState {
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
            streaming_text: String::new(),
            streaming_thinking: String::new(),
            step: 0,
            max_steps: 0,
            thinking_expanded: HashSet::new(),
            tool_expanded: HashSet::new(),
            thinking_click_rows: Vec::new(),
            tool_click_rows: Vec::new(),
        }
    }

    /// 流式文本 → 正式 entry（Done/ToolCallBegin/Error 时调用）
    pub fn finalize_streaming(&mut self) {
        let text = std::mem::take(&mut self.streaming_text);
        let thinking = if self.streaming_thinking.is_empty() {
            None
        } else {
            Some(std::mem::take(&mut self.streaming_thinking))
        };
        if !text.is_empty() || thinking.is_some() {
            self.entries.push(ChatEntry::AssistantText {
                text,
                thinking,
                parsed: OnceCell::new(),
            });
        }
    }

    /// 清空对话
    pub fn clear(&mut self) {
        self.entries.clear();
        self.streaming_text.clear();
        self.streaming_thinking.clear();
        self.thinking_expanded.clear();
        self.tool_expanded.clear();
    }

    /// 鼠标单击 thinking 折叠行 → toggle 展开
    pub fn toggle_thinking_at_row(&mut self, row: u16) -> bool {
        if let Some((_, idx)) = self.thinking_click_rows.iter().find(|(r, _)| *r == row).copied() {
            if self.thinking_expanded.contains(&idx) {
                self.thinking_expanded.remove(&idx);
            } else {
                self.thinking_expanded.insert(idx);
            }
            return true;
        }
        false
    }

    /// 鼠标单击工具卡片折叠行 → toggle 展开
    pub fn toggle_tool_at_row(&mut self, row: u16) -> bool {
        if let Some((_, idx)) = self.tool_click_rows.iter().find(|(r, _)| *r == row).copied() {
            if self.tool_expanded.contains(&idx) {
                self.tool_expanded.remove(&idx);
            } else {
                self.tool_expanded.insert(idx);
            }
            return true;
        }
        false
    }
}

impl Default for ChatState {
    fn default() -> Self {
        Self::new()
    }
}

/// JSON 参数 → "key: value" 摘要（工具卡片显示，非原始 JSON）
pub fn format_args_json(args: &serde_json::Value) -> String {
    if let Some(obj) = args.as_object() {
        obj.iter()
            .map(|(k, v)| format!("{}: {}", k, format_json_value(v)))
            .collect::<Vec<_>>()
            .join(", ")
    } else {
        args.to_string()
    }
}

fn format_json_value(v: &serde_json::Value) -> String {
    match v {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Null => "null".into(),
        other => other.to_string(),
    }
}
