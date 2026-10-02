//! ChatState — 对话条目状态（消息列表/流式缓冲/折叠状态）
//!
//! 纯对话显示逻辑，不依赖 input/scroll/agent。

use std::cell::OnceCell;
use std::collections::HashSet;
use std::sync::Arc;

use ratatui::text::Line;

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
        /// 工具自报的界面摘要（ToolCallEnd 事件携带；历史重建的卡为 None，
        /// 渲染退回按工具名计算）
        summary: Option<String>,
        /// 执行中的进度行（ToolProgress 事件；终态清空）——
        /// 「编译 50%」「端口就绪」这类，卡内展示不再走消息流
        progress: Option<String>,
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

/// 编辑类工具：结果含 diff，默认展开显示（对标 Claude Code 编辑调用直接展示变更）
pub fn is_edit_tool(name: &str) -> bool {
    name == "apply_patch"
}

/// idx 处的卡所属的「同类工具组」：相邻（中间无其他条目）、同名、数量 ≥2
/// 的一串工具卡。返回 (组首 idx, 组长)；不成组返回 None。渲染（折叠行）
/// 和点击（toggle 组）共用，保证两边对「谁是组首」判断一致
pub fn tool_group_at(entries: &[ChatEntry], idx: usize) -> Option<(usize, usize)> {
    let ChatEntry::ToolCard { name, .. } = entries.get(idx)? else {
        return None;
    };
    let same = |e: &ChatEntry| matches!(e, ChatEntry::ToolCard { name: n, .. } if n == name);
    let mut start = idx;
    while start > 0 && same(&entries[start - 1]) {
        start -= 1;
    }
    let mut end = idx;
    while entries.get(end + 1).is_some_and(same) {
        end += 1;
    }
    let len = end - start + 1;
    (len >= 2).then_some((start, len))
}

pub struct ChatState {
    pub entries: Vec<ChatEntry>,
    pub streaming_text: String,
    pub streaming_thinking: String,
    pub step: u32,
    pub max_steps: u32,
    /// entries 内容版本（任何写入 +1；布局缓存据此失效——滚动/空闲时
    /// 不再每帧全量重建+wrap 几千行，这是长对话卡顿的结构性根治）
    pub version: u64,
    /// 已展开 thinking 的 entry 索引集合（默认全折叠）
    pub thinking_expanded: HashSet<usize>,
    /// 已展开工具调用的 entry 索引集合（默认全折叠）
    pub tool_expanded: HashSet<usize>,
    /// 用户手动折叠的「编辑类工具卡」（apply_patch 默认展开，手动点折叠后记这里）
    pub tool_collapsed: HashSet<usize>,
    /// 已展开「同类工具组」的组首索引集合（默认全折叠成一行 name ×N）
    pub tool_groups_open: HashSet<usize>,
    /// 用户手动折叠的「编辑类工具组」（apply_patch 组默认展开）
    pub tool_groups_collapsed: HashSet<usize>,
    /// 本帧 thinking 折叠行的 (row, entry_idx)，渲染时重建，供鼠标点击命中
    pub thinking_click_rows: Vec<(u16, usize)>,
    /// 本帧工具调用折叠行的 (row, entry_idx)，渲染时重建，供鼠标点击命中
    pub tool_click_rows: Vec<(u16, usize)>,
    /// entries 部分的布局缓存（render_in_area 维护；键不匹配时重建）
    pub layout: LayoutCache,
}

// ─── 布局缓存（entries 部分的历史渲染产物）────────────────────

/// 布局缓存键：任一字段变化即重建。Running 卡的 spinner 帧由 tick 驱动，
/// 所以有卡执行中时键含 tick——等于放弃缓存（执行中内容本来每帧在变，
/// 与现状一致；执行完恢复缓存收益）
#[derive(Debug, Clone, PartialEq)]
pub struct LayoutKey {
    pub version: u64,
    pub width: usize,
    pub theme: String,
    pub has_running: bool,
    pub tick: u32,
}

#[derive(Default)]
pub struct LayoutCache {
    pub key: Option<LayoutKey>,
    /// entries 部分的视觉行（wrap 后）
    pub visual: Vec<Line<'static>>,
    /// entries 逻辑行 → 视觉行起始偏移（点击映射用）
    pub offsets: Vec<usize>,
    pub thinking_targets: Vec<(usize, usize)>,
    pub tool_targets: Vec<(usize, usize)>,
    pub user_targets: Vec<(usize, usize)>,
}

impl ChatState {
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
            streaming_text: String::new(),
            streaming_thinking: String::new(),
            step: 0,
            max_steps: 0,
            version: 0,
            thinking_expanded: HashSet::new(),
            tool_expanded: HashSet::new(),
            tool_collapsed: HashSet::new(),
            tool_groups_open: HashSet::new(),
            tool_groups_collapsed: HashSet::new(),
            thinking_click_rows: Vec::new(),
            tool_click_rows: Vec::new(),
            layout: LayoutCache::default(),
        }
    }

    // ─── 写入入口（统一走这里 bump version，布局缓存据此失效）──

    pub fn push_entry(&mut self, entry: ChatEntry) {
        self.entries.push(entry);
        self.version += 1;
    }

    /// 整表替换（恢复会话重建）
    pub fn set_entries(&mut self, entries: Vec<ChatEntry>) {
        self.entries = entries;
        self.version += 1;
    }

    /// 工具执行完成：按 id 回填状态和结果（原地改卡，也必须 bump）。
    /// 是否标红由事件的结构化字段说了算，不猜文案前缀
    pub fn finish_tool(&mut self, id: &str, result_summary: String, is_error: bool, ui_summary: String) {
        for entry in self.entries.iter_mut().rev() {
            if let ChatEntry::ToolCard { id: card_id, status, result, summary, progress, .. } = entry
                && card_id == id {
                    *status = if is_error { ToolCallStatus::Error } else { ToolCallStatus::Done };
                    *result = Some(result_summary);
                    *summary = (!ui_summary.is_empty()).then_some(ui_summary);
                    *progress = None; // 终态不留进度行
                    break;
                }
        }
        self.version += 1;
    }

    /// 工具执行进度（ToolProgress 事件）：写进对应卡的进度行。
    /// 终态卡忽略（迟到的事件不再改画面）；对不上卡的（历史重建无 id）静默丢弃
    pub fn set_tool_progress(&mut self, id: &str, text: String) {
        for entry in self.entries.iter_mut().rev() {
            if let ChatEntry::ToolCard { id: card_id, status, progress, .. } = entry
                && card_id == id
                && *status == ToolCallStatus::Running
            {
                *progress = Some(text);
                self.version += 1;
                break;
            }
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
            self.version += 1;
        }
    }

    /// 清空对话
    pub fn clear(&mut self) {
        self.entries.clear();
        self.streaming_text.clear();
        self.streaming_thinking.clear();
        self.thinking_expanded.clear();
        self.tool_expanded.clear();
        self.tool_collapsed.clear();
        self.tool_groups_open.clear();
        self.tool_groups_collapsed.clear();
        self.version += 1;
    }

    /// 鼠标单击 thinking 折叠行 → toggle 展开
    pub fn toggle_thinking_at_row(&mut self, row: u16) -> bool {
        if let Some((_, idx)) = self.thinking_click_rows.iter().find(|(r, _)| *r == row).copied() {
            if self.thinking_expanded.contains(&idx) {
                self.thinking_expanded.remove(&idx);
            } else {
                self.thinking_expanded.insert(idx);
            }
            self.version += 1;
            return true;
        }
        false
    }

    /// 鼠标单击工具卡片折叠行 → toggle 展开。组首行 toggle 整组，
    /// 组内卡行 toggle 单卡。编辑类工具（apply_patch）默认展开，
    /// 点击切换的是「手动折叠」集合；其他工具仍是默认折叠切换「展开」集合
    pub fn toggle_tool_at_row(&mut self, row: u16) -> bool {
        if let Some((_, idx)) = self.tool_click_rows.iter().find(|(r, _)| *r == row).copied() {
            let edit = self.entries.get(idx).is_some_and(|e| {
                matches!(e, ChatEntry::ToolCard { name, .. } if is_edit_tool(name))
            });
            if let Some((start, _)) = tool_group_at(&self.entries, idx)
                && start == idx {
                if edit {
                    if self.tool_groups_collapsed.contains(&idx) {
                        self.tool_groups_collapsed.remove(&idx);
                    } else {
                        self.tool_groups_collapsed.insert(idx);
                    }
                } else if self.tool_groups_open.contains(&idx) {
                    self.tool_groups_open.remove(&idx);
                } else {
                    self.tool_groups_open.insert(idx);
                }
                self.version += 1;
                return true;
            }
            if edit {
                if self.tool_collapsed.contains(&idx) {
                    self.tool_collapsed.remove(&idx);
                } else {
                    self.tool_collapsed.insert(idx);
                }
            } else if self.tool_expanded.contains(&idx) {
                self.tool_expanded.remove(&idx);
            } else {
                self.tool_expanded.insert(idx);
            }
            self.version += 1;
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

// Tests

#[cfg(test)]
mod tests {
    use super::*;

    fn card(name: &str) -> ChatEntry {
        ChatEntry::ToolCard {
            id: String::new(),
            name: name.into(),
            args_summary: String::new(),
            status: ToolCallStatus::Done,
            result: None,
            summary: None,
            progress: None,
            started: std::time::Instant::now(),
        }
    }

    #[test]
    fn tool_group_at_groups_adjacent_same_name() {
        let entries = vec![
            card("file_read"),
            card("file_read"),
            card("file_read"),
            ChatEntry::SystemInfo { text: "打断".into() },
            card("file_read"),
            card("grep"),
        ];
        // 三连：任意位置问都得到同一组 (0, 3)
        assert_eq!(tool_group_at(&entries, 0), Some((0, 3)));
        assert_eq!(tool_group_at(&entries, 2), Some((0, 3)));
        // 被打断的单张：不成组
        assert_eq!(tool_group_at(&entries, 4), None);
        assert_eq!(tool_group_at(&entries, 5), None);
        // 非工具条目：None
        assert_eq!(tool_group_at(&entries, 3), None);
    }

    #[test]
    fn tool_group_at_finds_middle_group_start() {
        let entries = vec![
            ChatEntry::UserMessage { text: "hi".into() },
            card("grep"),
            card("grep"),
        ];
        assert_eq!(tool_group_at(&entries, 1), Some((1, 2)));
        assert_eq!(tool_group_at(&entries, 2), Some((1, 2)));
    }
}
