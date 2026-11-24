//! ChatState — 对话条目状态（消息列表/流式缓冲/折叠状态）
//!
//! 纯对话显示逻辑，不依赖 input/scroll/agent。

use std::cell::OnceCell;
use std::collections::HashSet;
use std::sync::Arc;

use ratatui::text::Line;

use crate::ui::markdown::ParsedMarkdown;

use super::StreamPacer;
use wem_protocol::agent::event::AgentEvent;

use super::scroll::ScrollState;
use super::tool_display::{is_edit_tool, key_arg};

/// 对话条目（对齐 TUI 的 ChatEntry）
#[derive(Debug, Clone)]
pub enum ChatEntry {
    UserMessage {
        text: String,
    },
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
        /// 终态耗时（started → 结束）；运行中为 None，由 started 现算。
        /// 历史重建的卡没有真实时长，也是 None——完成态本来就不报耗时
        duration: Option<std::time::Duration>,
    },
    SystemInfo {
        text: String,
    },
    Error {
        text: String,
    },
    /// 子 agent 进度卡（主对话里的一行树形摘要；派发时创建、事件流原地
    /// 更新、落定转完成态——取代此前的「已派发/已结束」两条提示条）
    SubAgentCard {
        id: String,
        /// 标题：派发名优先、任务首行兜底（渲染按剩余宽度截断，不折行）
        title: String,
        done: bool,
        failed: bool,
        tool_count: u32,
        /// 最近动作（运行中显示；落定清空）
        last_action: String,
        started: std::time::Instant,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub enum ToolCallStatus {
    Running,
    Done,
    Error,
}

/// idx 处的卡所属的「批」：相邻（中间无其他条目）、数量 ≥2 的一串工具卡。
/// 返回 (组首 idx, 组长)；不成组返回 None。渲染（组头 + 成员）和点击
/// （toggle 整批）共用，保证两边对「谁是组首」判断一致。
///
/// 一次助手回复常连着十几次工具调用（读 → 搜 → 改 → 跑），逐张成卡就是一屏
/// 结构相同的行，对话本身被顶出视野。整批折成一行组头（🛠 7 次工具 ·
/// 全部完成）：安静优先，异常（失败计数 / 运行中）才跳出来
pub fn tool_group_at(entries: &[ChatEntry], idx: usize) -> Option<(usize, usize)> {
    if !is_tool_card(entries.get(idx)?) {
        return None;
    }
    let mut start = idx;
    while start > 0 && is_tool_card(&entries[start - 1]) {
        start -= 1;
    }
    let mut end = idx;
    while entries.get(end + 1).is_some_and(is_tool_card) {
        end += 1;
    }
    let len = end - start + 1;
    (len >= 2).then_some((start, len))
}

/// 这张条目是不是工具卡（相邻的一串工具卡成一批）
fn is_tool_card(entry: &ChatEntry) -> bool {
    matches!(entry, ChatEntry::ToolCard { .. })
}

/// 单趟算出每个 entry 所属的批（渲染整份列表时用）。逐个条目调
/// tool_group_at 是 O(N²)：一组 N 张卡会被算 N 次，每次还向两侧扫一遍。
/// 语义与 tool_group_at 必须一致——有测试盯着两者
pub fn tool_groups(entries: &[ChatEntry]) -> Vec<Option<(usize, usize)>> {
    let mut out: Vec<Option<(usize, usize)>> = vec![None; entries.len()];
    let mut i = 0;
    while i < entries.len() {
        // 非工具条目逐条可见，不并批
        if !is_tool_card(&entries[i]) {
            i += 1;
            continue;
        }
        let mut j = i;
        while entries.get(j + 1).is_some_and(is_tool_card) {
            j += 1;
        }
        let len = j - i + 1;
        if len >= 2 {
            for slot in out.iter_mut().take(j + 1).skip(i) {
                *slot = Some((i, len));
            }
        }
        i = j + 1;
    }
    out
}

/// thinking 展开集合的键：已完成 thinking 挂在条目下标上，流式 thinking（还不是
/// 正式 entry）用 Streaming 单列。两者共用同一套「默认折叠 / 手动展开」的
/// 规则，但键类型把「这条思考是谁的」说清楚，不借哨兵下标冒充
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub enum ThinkingKey {
    Entry(usize),
    Streaming,
}

pub struct ChatState {
    pub entries: Vec<ChatEntry>,
    pub streaming_text: String,
    pub streaming_thinking: String,
    /// 流式正文的增量渲染状态（见 StreamingRender；每帧由 ui::streaming 维护）
    pub streaming: Option<StreamingRender>,
    /// 流式匀速显形的泵：TextDelta 先进这里，渲染帧按节奏放进 streaming_text
    ///（见 stream_pacer.rs——突发 delta 与上屏解耦，消除阶梯感）
    pub stream_pacer: StreamPacer,
    pub step: u32,
    pub max_steps: u32,
    /// 逐条目内容版本（就地变更的条目 +1）。渲染按「块」缓存，块键含块内
    /// 各条目的版本——只有真正变了的块重建。取代此前「任一写入即全量重建」
    pub entry_rev: Vec<u64>,
    /// 上面的单调递增源（`entry_rev` 的值只有相等/不等两种用途，无需从 0 连号）
    rev_seq: u64,
    /// 已展开 thinking 的键集合（默认全折叠）
    pub thinking_expanded: HashSet<ThinkingKey>,
    /// 已展开工具调用的 entry 索引集合（默认全折叠）
    pub tool_expanded: HashSet<usize>,
    /// 用户手动折叠的「编辑类工具卡」（apply_patch 默认展开，手动点折叠后记这里）
    pub tool_collapsed: HashSet<usize>,
    /// 已展开的「批」的组首索引集合（相邻工具卡默认全折叠成一行组头）
    pub tool_groups_open: HashSet<usize>,
    /// 用户手动折叠的「编辑类批」（含 apply_patch 的批默认展开）
    pub tool_groups_collapsed: HashSet<usize>,
    /// 本帧 thinking 折叠行的 (row, key)，渲染时重建，供鼠标点击命中
    pub thinking_click_rows: Vec<(u16, ThinkingKey)>,
    /// 本帧工具调用折叠行的 (row, entry_idx)，渲染时重建，供鼠标点击命中
    pub tool_click_rows: Vec<(u16, usize)>,
    /// 本帧「批组头」行的 (row, start, len)：组头与批内第一张卡登记的是同一个
    /// entry 索引，只看 tool_click_rows 会分不清——点第一张卡被当成点组头，
    /// 整批反而收起。组头单独记在这里，点击时优先认它
    pub group_click_rows: Vec<(u16, usize, usize)>,
    /// entries 部分的逐块渲染缓存（见 ChatRender；render_view 维护）
    pub render: ChatRender,
    /// 块缓存的失效粒度：「有什么变了」还不够，得知道「哪一条变了」——
    /// 长对话里每来一个事件就整表重算块键，是 4000 条时每帧 5ms 的来源
    pub(crate) dirty: Dirty,
    /// 「有执行中工具卡」的缓存（渲染帧读；写入入口置 dirty——键构造
    /// 从此不再每帧扫全量 entries）
    pub tools_running: bool,
    pub tools_running_dirty: bool,
    /// Run 进行中；用于收口时统一折叠本轮过程细节。
    live_run_active: bool,
    /// 本轮出现过的工具卡索引。
    live_tool_indices: HashSet<usize>,
    /// 本轮出现过的工具组首索引。
    live_group_starts: HashSet<usize>,
    /// 本轮出现过的已完成 thinking 条目索引。
    live_thinking_entries: HashSet<usize>,
}

// ─── 逐块渲染缓存（entries 部分的渲染产物）────────────────────
//
// 缓存单元是「块」：一个非工具条目，或一个同类工具组。块键含宽度、主题、
// 全局展开、块内各条目的内容版本与展开态；键相同即整体复用（连同它的视觉
// 行与点击目标）。这是长对话不再每帧全量 rebuild+wrap 的关键——此前任一
// 写入都让整份 entries 重建（实测 3000 条 ≈ 170ms/帧）。

/// 一个块的渲染产物：视觉行 + 已解析成「块内相对视觉行」的点击目标。
///
/// 目标在构建时就把「逻辑行 → 视觉行」映射做完（块内 wrap 后行号确定），
/// 帧内只需 + 块的起始视觉行即得绝对行，无需再查 offsets。
#[derive(Default)]
pub struct VisualBlock {
    pub key: BlockKey,
    /// 本块的视觉行（markdown 渲染 + gutter + wrap 都已做完）
    pub visual: Vec<Line<'static>>,
    /// thinking 折叠行（相对本块起点的视觉行）
    pub thinking_targets: Vec<(usize, ThinkingKey)>,
    /// 工具卡/组头可点击行（相对视觉行，target = entry 索引）
    pub tool_targets: Vec<(usize, usize)>,
    /// 批组头行（相对视觉行，target = 组首索引 + 组长度）：与单卡分开登记，
    /// 否则「组头」与「批内第一张卡」都是同一个 entry 索引，点击无从区分
    pub group_targets: Vec<(usize, usize, usize)>,
    /// 用户消息首行（相对视觉行，供顶部吸附 pin）
    pub user_targets: Vec<(usize, usize)>,
    /// 首列是 spinner 字形的行（相对视觉行）——渲染时按帧补丁当前字形
    pub spinner_rows: Vec<usize>,
    /// 块内有没有运行中的工具卡：只有这种块需要逐秒重建
    pub(crate) animating: bool,
}

/// 块的重建键：任一字段变化即重建该块。`span` 是块覆盖的 entry 区间
///（start, len）——结构变化（条目插入/合并成组）会让它变，保证对齐不串。
#[derive(Debug, Default, PartialEq, Eq, Clone)]
pub struct BlockKey {
    pub width: usize,
    pub theme: &'static str,
    /// 块内各条目的内容版本（就地变更 +1）
    pub revs: Vec<u64>,
    /// 影响本块渲染的展开态。单条目 = [它自己]；工具批 = [整批是否展开,
    /// 批内每张卡是否展开]——只记整批的话，点开批里某张卡时键不变、块被
    /// 复用，画面不动（「点击展开子折叠没反应」正是这个）
    pub open: Vec<bool>,
    /// 块覆盖的 entry 区间 (start, len)
    pub span: (usize, usize),
    /// 秒级时间戳：**仅当块含运行中的工具卡时才参与比较**（卡上耗时文本一秒一变，
    /// 需要每秒重建该块）；静态块恒为 0，不因此重建
    pub secs: u64,
    /// 块首要不要空一行（与前一块的种类决定，见 ui::chat 的空行规则）。
    /// 空行算块自己的首行、不算前一块的尾巴——块是独立缓存的，尾巴依赖
    /// 「下一块是谁」就等于把缓存键绑到邻居身上
    pub lead_blank: bool,
}

/// 逐块渲染缓存的容器（挂在 ChatState 上，render_view 每帧重建）
#[derive(Default)]
pub struct ChatRender {
    pub blocks: Vec<VisualBlock>,
    /// entries 的渲染单元划分：只有结构变化时才重切（见 ensure_blocks）
    pub(crate) regions: Vec<Region>,
    /// 含运行中工具卡的块索引（逐秒重建名单）：每帧只为它们重建，
    /// 不再扫全量块做过滤
    pub(crate) animating: Vec<usize>,
    /// 构造块键的复用缓冲：键没变的块不该因为「算了一次键」而分配两个 Vec
    pub(crate) key_scratch: BlockKey,
    /// 上一次重建时的宽度 / 主题：变了就整份失效（键里含这两项）
    pub(crate) width: usize,
    pub(crate) theme: &'static str,
}

/// 块级缓存的失效粒度。
///
/// 分三档是因为代价差得远：`Clean` 只需看一眼逐秒的动画块；`Entries` 只重建
/// 命中的那几块（二分定位）；`All` 要重切区块并逐块比键。写入方按「我到底
/// 改了哪一条」如实报，别一律报 `All`——那等于没有粒度
#[derive(Default)]
pub(crate) enum Dirty {
    /// 没变
    #[default]
    Clean,
    /// 只有这几条被就地改动（消费方排序去重）
    Entries(Vec<usize>),
    /// 结构变了：新增 / 删除 / 重排 / 展开集合变化
    All,
}

impl Dirty {
    /// 记录「第 idx 条被就地改动」
    fn entry(&mut self, idx: usize) {
        match self {
            Dirty::All => {}
            Dirty::Entries(v) => v.push(idx),
            Dirty::Clean => *self = Dirty::Entries(vec![idx]),
        }
    }

    /// 这一帧有没有东西要重建（测试用）
    #[cfg(test)]
    pub(crate) fn is_clean(&self) -> bool {
        matches!(self, Dirty::Clean)
    }
}

/// 渲染单元：一个非工具条目，或一个工具组（组首 + 组员）——逐块缓存的粒度。
///
/// `lead_blank`：块首要不要空一行。空行归属「下一块的首行」而不算上一块的
/// 尾巴——块各自独立缓存，尾巴要靠「下一块是谁」才能决定的话，缓存键就得
/// 跟着邻居一起变
#[derive(Clone)]
pub(crate) struct Region {
    pub(crate) start: usize,
    pub(crate) len: usize,
    pub(crate) lead_blank: bool,
}

/// 流式正文的增量渲染状态（挂在 ChatState 上，ui::streaming 每帧维护）。
///
/// 两区：稳定前缀（已确认的顶层块，渲染一次即缓存）+ 可变尾部（每帧现算，
/// 至多一个段落或一条未闭合围栏）。未闭合围栏走增量高亮——这是流式期最大
/// 的性能坑：整段围栏每帧从第 0 行重高亮是 O(n²)（实测 64KB 围栏 277ms/帧）。
pub struct StreamingRender {
    /// 上次渲染时的内容宽度（变化即整体重排）
    pub width: usize,
    /// 稳定前缀的字节长度（stable_prefix_len 的产物）
    pub committed_len: usize,
    /// 稳定前缀渲染出的视觉行（含助手 gutter）
    pub committed_visual: Vec<Line<'static>>,
    /// 尾部未闭合围栏的增量状态（尾部不是围栏时为 None）
    pub fence: Option<FenceRender>,
}

/// 未闭合围栏的增量渲染状态：携带 syntect 续高亮状态，只对新增行高亮。
#[derive(Default)]
pub struct FenceRender {
    pub lang: String,
    pub hl: Option<crate::ui::markdown::IncrementalHighlighter>,
    /// 已高亮的正文行（spans），与已消费的源码行一一对应
    pub body: Vec<Vec<ratatui::text::Span<'static>>>,
    /// 已消费的尾部字节数（到最后一个换行为止；未完成行留待下一帧）
    pub consumed: usize,
}

/// 对话视图：对话内容 + 它自己的滚动状态。系统里真实存在多份——主对话
/// 一份（App.main）、每个子 agent 的观察视图各一份（UnitsState.views）；
/// 渲染管线（ui::chat::render_view）对两者一视同仁
pub struct ChatView {
    pub chat: ChatState,
    pub scroll: ScrollState,
}

impl ChatView {
    pub fn new() -> Self {
        Self {
            chat: ChatState::new(),
            scroll: ScrollState::new(),
        }
    }
}

impl Default for ChatView {
    fn default() -> Self {
        Self::new()
    }
}

impl ChatState {
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
            streaming_text: String::new(),
            streaming: None,
            streaming_thinking: String::new(),
            stream_pacer: StreamPacer::default(),
            step: 0,
            max_steps: 0,
            entry_rev: Vec::new(),
            rev_seq: 0,
            thinking_expanded: HashSet::new(),
            tool_expanded: HashSet::new(),
            tool_collapsed: HashSet::new(),
            tool_groups_open: HashSet::new(),
            tool_groups_collapsed: HashSet::new(),
            thinking_click_rows: Vec::new(),
            tool_click_rows: Vec::new(),
            group_click_rows: Vec::new(),
            render: ChatRender::default(),
            // 首帧没有任何缓存：必须走一次全量重建
            dirty: Dirty::All,
            tools_running: false,
            tools_running_dirty: true,
            live_run_active: false,
            live_tool_indices: HashSet::new(),
            live_group_starts: HashSet::new(),
            live_thinking_entries: HashSet::new(),
        }
    }

    // ─── 写入入口（统一走这里 bump version，布局缓存据此失效）──

    /// 结构变了（新增 / 删除 / 重排 / 展开集合变化）：整表重切重建。
    ///
    /// **所有**改 entries / 流式缓冲 / 展开集合的路径都必须经这里。版本号与
    /// 「有执行中的工具卡」是同一件事（画面内容变了）的两份记录，靠「谁写谁
    /// 记得置脏」的约定迟早漏——finish_tool 与 finalize_streaming 就漏过：
    /// 最后一个工具跑完之后 tools_running 永远为真，TUI 再也回不到空闲态
    ///（80ms 空转），历史布局缓存也每分钟无条件重建
    fn touch(&mut self) {
        self.tools_running_dirty = true;
        self.dirty = Dirty::All;
    }

    /// 就地改动了第 idx 个条目：推进它自己的内容版本，使含它的块重建。
    /// 与全局 `touch` 分工——`touch` 管「结构变了」，这个管「哪一条变了」：
    /// 前者重切区块，后者只重建命中的那一块
    fn mark_entry(&mut self, idx: usize) {
        if let Some(slot) = self.entry_rev.get_mut(idx) {
            self.rev_seq += 1;
            *slot = self.rev_seq;
            self.dirty.entry(idx);
        }
    }

    /// 这段对话有没有内容（欢迎卡与观察视图空态共用一份判断：两处互为
    /// 反写时，加一种流式来源就会只改一处）
    pub fn has_content(&self) -> bool {
        !self.entries.is_empty()
            || !self.streaming_text.is_empty()
            || !self.streaming_thinking.is_empty()
            || !self.stream_pacer.is_empty()
    }

    /// 有执行中的工具卡吗（渲染帧开头调）。脏了才重算，所以布局缓存的键
    /// 构造不必每帧扫全量 entries
    pub fn refresh_running_tools(&mut self) {
        if self.tools_running_dirty {
            self.tools_running = self.entries.iter().any(|e| {
                matches!(
                    e,
                    ChatEntry::ToolCard {
                        status: ToolCallStatus::Running,
                        ..
                    }
                )
            });
            self.tools_running_dirty = false;
        }
    }

    pub fn push_entry(&mut self, entry: ChatEntry) {
        self.entries.push(entry);
        self.rev_seq += 1;
        let rev = self.rev_seq;
        self.entry_rev.push(rev);
        self.touch();
    }

    /// 整表替换（恢复会话重建）
    pub fn set_entries(&mut self, entries: Vec<ChatEntry>) {
        self.entries = entries;
        self.reset_live_run_state();
        // 全表重建：每条给一个独立版本（值只需互不相同，不必连号）
        self.entry_rev = (0..self.entries.len())
            .map(|_| {
                self.rev_seq += 1;
                self.rev_seq
            })
            .collect();
        self.touch();
    }

    /// 向历史前端追加一页。索引整体后移，展开集合按旧下标已经失效；
    /// 清掉它们并让下一帧按新表重建块缓存。
    pub fn prepend_entries(&mut self, entries: Vec<ChatEntry>) {
        if entries.is_empty() {
            return;
        }
        let count = entries.len();
        let mut revs = Vec::with_capacity(count);
        for _ in 0..count {
            self.rev_seq += 1;
            revs.push(self.rev_seq);
        }
        self.entry_rev.splice(0..0, revs);
        self.entries.splice(0..0, entries);
        self.thinking_expanded.clear();
        self.tool_expanded.clear();
        self.tool_collapsed.clear();
        self.tool_groups_open.clear();
        self.tool_groups_collapsed.clear();
        self.render.blocks.clear();
        self.reset_live_run_state();
        self.touch();
    }

    /// Run 落定：停止“实时过程默认展开”的覆盖，让本轮 thinking、工具卡和
    /// 工具组回到折叠摘要。用户之后仍可点击或 Ctrl+O 展开最新一批。
    pub fn settle_run_details(&mut self) {
        for idx in &self.live_tool_indices {
            self.tool_expanded.remove(idx);
            self.tool_collapsed.insert(*idx);
        }
        for start in &self.live_group_starts {
            self.tool_groups_open.remove(start);
            self.tool_groups_collapsed.insert(*start);
        }
        for idx in &self.live_thinking_entries {
            self.thinking_expanded.remove(&ThinkingKey::Entry(*idx));
        }
        self.settle_stuck_tools("（本步结束，未收到工具结果）");
        self.reset_live_run_state();
        self.touch();
    }

    /// 未收到结果的工具卡收尾：转 Error（✗）而不是 Done（✓）——结果未知
    /// 不能标成成功。落定（事件滞后被丢 / 本轮中断）与历史重建（进程中断）
    /// 共用这一入口，reason 说明「为什么没有结果」
    pub fn settle_stuck_tools(&mut self, reason: &str) {
        let stale: Vec<usize> = self
            .entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| {
                matches!(
                    entry,
                    ChatEntry::ToolCard {
                        status: ToolCallStatus::Running,
                        ..
                    }
                )
            })
            .map(|(idx, _)| idx)
            .collect();
        if stale.is_empty() {
            return;
        }
        settle_stuck_entries(&mut self.entries, reason);
        for idx in stale {
            self.mark_entry(idx);
        }
    }

    fn reset_live_run_state(&mut self) {
        self.live_run_active = false;
        self.live_tool_indices.clear();
        self.live_group_starts.clear();
        self.live_thinking_entries.clear();
        self.thinking_expanded.remove(&ThinkingKey::Streaming);
    }

    // ─── 子 agent 卡（规则跟着卡片走：谁改卡片谁调这里）─────────

    /// 已有该子 agent 的卡吗。卡片自己就是「见过这个 agent」的记录——
    /// 另存一个 spawned 集合等于把同一事实记两遍，且两份会漂移
    pub fn has_sub_agent_card(&self, id: &str) -> bool {
        self.entries
            .iter()
            .any(|e| matches!(e, ChatEntry::SubAgentCard { id: card_id, .. } if card_id == id))
    }

    /// 唤醒复活：待机（本轮完成）的卡收到新事件即转回运行态——同一实体可以
    /// 再派活，卡片不做「死」。返回是否真的改了（没改就不推进版本号）
    pub fn sub_agent_revive(&mut self, id: &str) -> bool {
        self.update_sub_agent(id, |e| {
            if let ChatEntry::SubAgentCard { done, failed, .. } = e
                && (*done || *failed)
            {
                *done = false;
                *failed = false;
                return true;
            }
            false
        })
    }

    /// 工具开跑：计数 + 最近动作（顺带唤醒）
    pub fn sub_agent_tool_begin(&mut self, id: &str, name: &str) {
        self.update_sub_agent(id, |e| {
            if let ChatEntry::SubAgentCard {
                tool_count,
                last_action,
                done,
                failed,
                ..
            } = e
            {
                *done = false;
                *failed = false;
                *tool_count += 1;
                *last_action = name.to_string();
                true
            } else {
                false
            }
        });
    }

    /// 工具结束：刷新最近动作（顺带唤醒）
    pub fn sub_agent_tool_end(&mut self, id: &str, summary: &str) {
        self.update_sub_agent(id, |e| {
            if let ChatEntry::SubAgentCard {
                last_action,
                done,
                failed,
                ..
            } = e
            {
                *done = false;
                *failed = false;
                *last_action = summary.to_string();
                true
            } else {
                false
            }
        });
    }

    /// 本轮落定：转终态（└─ 完成 / 失败，清最近动作）。卡片留着——它同时
    /// 是「这个 agent 出现过」的记录，下一次派活在这张卡上复活
    pub fn sub_agent_settle(&mut self, id: &str, failed: bool) {
        self.update_sub_agent(id, |e| {
            if let ChatEntry::SubAgentCard {
                done,
                failed: f,
                last_action,
                ..
            } = e
            {
                *done = true;
                *f = failed;
                last_action.clear();
                true
            } else {
                false
            }
        });
    }

    /// 原地更新子 agent 卡。闭包返回「真的改了吗」——没改就不推进版本号：
    /// 版本号一推进整份 entries 布局缓存失效，而流式期间同一张卡每秒要收
    /// 上百个事件，其中绝大多数（文本增量）并不改卡内容。返回是否命中并修改
    pub fn update_sub_agent(&mut self, id: &str, f: impl FnOnce(&mut ChatEntry) -> bool) -> bool {
        let Some(idx) = self
            .entries
            .iter()
            .rposition(|e| matches!(e, ChatEntry::SubAgentCard { id: cid, .. } if cid == id))
        else {
            return false;
        };
        if f(&mut self.entries[idx]) {
            self.mark_entry(idx);
            self.touch();
            return true;
        }
        false
    }

    /// 工具执行完成：按 id 回填状态和结果（原地改卡，也必须 bump）。
    /// 是否标红由事件的结构化字段说了算，不猜文案前缀
    pub fn finish_tool(
        &mut self,
        id: &str,
        result_summary: String,
        is_error: bool,
        ui_summary: String,
    ) {
        if let Some(idx) = self
            .entries
            .iter()
            .rposition(|e| matches!(e, ChatEntry::ToolCard { id: cid, .. } if cid == id))
        {
            if let ChatEntry::ToolCard {
                status,
                result,
                summary,
                progress,
                started,
                duration,
                ..
            } = &mut self.entries[idx]
            {
                *status = if is_error {
                    ToolCallStatus::Error
                } else {
                    ToolCallStatus::Done
                };
                *result = Some(result_summary);
                *summary = (!ui_summary.is_empty()).then_some(ui_summary);
                *progress = None; // 终态不留进度行
                // 终态耗时记在卡上：慢调用 / 失败时标题要报它
                *duration = Some(started.elapsed());
            }
            if self.live_run_active && self.live_tool_indices.contains(&idx) {
                self.tool_expanded.remove(&idx);
                self.tool_collapsed.insert(idx);
                if let Some((start, _)) = tool_group_at(&self.entries, idx) {
                    self.tool_groups_open.remove(&start);
                    self.tool_groups_collapsed.insert(start);
                }
            }
            self.mark_entry(idx);
        }
        self.touch();
    }

    /// 工具执行进度（ToolProgress 事件）：写进对应卡的进度行。
    /// 终态卡忽略（迟到的事件不再改画面）；对不上卡的（历史重建无 id）静默丢弃
    pub fn set_tool_progress(&mut self, id: &str, text: String) {
        let Some(idx) = self.entries.iter().rposition(|e| {
            matches!(e, ChatEntry::ToolCard { id: cid, status, .. }
                if cid == id && *status == ToolCallStatus::Running)
        }) else {
            return;
        };
        if let ChatEntry::ToolCard { progress, .. } = &mut self.entries[idx] {
            *progress = Some(text);
            self.mark_entry(idx);
            self.touch();
        }
    }

    fn begin_live_run(&mut self) {
        self.live_run_active = true;
    }

    fn register_live_tool(&mut self, idx: usize) {
        self.begin_live_run();
        self.live_tool_indices.insert(idx);
        if let Some((start, _)) = tool_group_at(&self.entries, idx) {
            self.live_group_starts.insert(start);
        }
        self.touch();
    }

    /// 应用一条对话内容类事件（文本 / 思考 / 工具调用系）。主对话与子
    /// agent 观察视图共用同一投影——两处渲染同一份 ChatState 结构，投影
    /// 也必须同一份。编排类事件（phase 转换 / 浮层 / 环境）不在这里，
    /// 由各自的调用方处理
    pub fn apply_event(&mut self, event: &AgentEvent) {
        match event {
            AgentEvent::TextDelta { text } => {
                self.begin_live_run();
                // 先进匀速泵，渲染帧按节奏放出（stream_pacer.rs）——
                // 直接 push 是「模型甩多少屏多少」，一屏几百字就是阶梯感
                self.stream_pacer.push(text);
            }
            AgentEvent::ThinkingDelta { text } => {
                self.begin_live_run();
                // 新一轮思考开始（缓冲区此前为空）：复位展开槽位，重新默认折叠。
                // 覆盖 finalize 之外那些直接清空缓冲的路径（取消 / 切会话 / 新轮），
                // 让「哪一轮的思考展开着」不会串到下一轮
                if self.streaming_thinking.is_empty() {
                    self.thinking_expanded.remove(&ThinkingKey::Streaming);
                }
                self.streaming_thinking.push_str(text);
            }
            AgentEvent::ToolCallBegin { id, name, args } => {
                // 参数摘要与恢复会话时的重建共用一份（summarize_args）——
                // 两套写法会让同一张卡在恢复前后显示成两个样子
                let summary = summarize_args(name, args);
                self.finalize_streaming();
                let tool_idx = self.entries.len();
                self.push_entry(ChatEntry::ToolCard {
                    id: id.clone(),
                    name: name.clone(),
                    args_summary: summary,
                    status: ToolCallStatus::Running,
                    result: None,
                    // 模型的一句话说明（shell 的 description 参数）在**调用发起时**
                    // 就有——运行中即可显示（`⠋ Running 跑一遍测试`），不必等结束；
                    // 完成时 ToolCallEnd 的 summary（「完成：…」/「失败：…」）覆盖它。
                    // 历史重建同样从参数取（session_ops::rebuild），两处一致
                    summary: args_description(args),
                    progress: None,
                    started: std::time::Instant::now(),
                    duration: None,
                });
                self.register_live_tool(tool_idx);
            }
            AgentEvent::ToolProgress { call_id, text } => {
                self.set_tool_progress(call_id, text.clone())
            }
            AgentEvent::ToolCallEnd {
                id,
                result_summary,
                summary,
                is_error,
            } => {
                self.finish_tool(id, result_summary.clone(), *is_error, summary.clone());
            }
            _ => {}
        }
    }

    /// 流式文本 → 正式 entry（Done/ToolCallBegin/Error 时调用）
    pub fn finalize_streaming(&mut self) {
        self.streaming = None;
        // 收尾必须先放光泵里的字符：定稿的 entry 是完整文本，不能留在泵里
        let tail = self.stream_pacer.take_all();
        self.streaming_text.push_str(&tail);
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
            self.rev_seq += 1;
            let rev = self.rev_seq;
            self.entry_rev.push(rev);
            let idx = self.entries.len() - 1;
            // 流式期展开着的那条思考，定稿后仍展开（键从 Streaming 换成 Entry）
            if self.thinking_open(ThinkingKey::Streaming) {
                self.thinking_expanded.insert(ThinkingKey::Entry(idx));
            }
            self.thinking_expanded.remove(&ThinkingKey::Streaming);
            self.live_thinking_entries.insert(idx);
            self.touch();
        }
        // 一条流结束：复位流式槽位
        self.thinking_expanded.remove(&ThinkingKey::Streaming);
    }

    /// 清空对话
    pub fn clear(&mut self) {
        self.entries.clear();
        self.entry_rev.clear();
        self.streaming_text.clear();
        self.streaming_thinking.clear();
        self.stream_pacer.clear();
        self.reset_live_run_state();
        self.thinking_expanded.clear();
        self.tool_expanded.clear();
        self.tool_collapsed.clear();
        self.tool_groups_open.clear();
        self.tool_groups_collapsed.clear();
        self.render.blocks.clear();
        self.touch();
    }

    /// 鼠标单击 thinking 折叠行 → toggle 展开（点击目标携带的键直接决定是哪条）
    pub fn toggle_thinking_at_row(&mut self, row: u16) -> bool {
        let Some((_, key)) = self
            .thinking_click_rows
            .iter()
            .find(|(r, _)| *r == row)
            .copied()
        else {
            return false;
        };
        self.toggle_thinking(key);
        true
    }

    /// 鼠标单击工具卡行 → 翻转展开。**组头行**翻转整组（它单独登记在
    /// group_click_rows 里），卡行翻转单卡——包括批内第一张：此前靠「索引
    /// 等于组首」猜，点第一张卡被当成点组头，整批反而收起
    pub fn toggle_tool_at_row(&mut self, row: u16) -> bool {
        if let Some((_, start, len)) = self
            .group_click_rows
            .iter()
            .find(|(r, _, _)| *r == row)
            .copied()
        {
            self.toggle_group(start, len);
            return true;
        }
        let Some((_, idx)) = self
            .tool_click_rows
            .iter()
            .find(|(r, _)| *r == row)
            .copied()
        else {
            return false;
        };
        let Some(ChatEntry::ToolCard { name, .. }) = self.entries.get(idx) else {
            return false;
        };
        let name = name.clone();
        self.toggle_tool(idx, &name);
        true
    }

    // ─── 展开状态（读与翻转同源）────────────────────────────
    //
    // 「这张卡 / 这个组现在展开吗」的规则只有这一处：默认值由工具类型决定
    // （编辑类 apply_patch 默认展开，其余默认折叠），用户的手动开合作为
    // 例外记在 override 集合里。
    // 渲染与点击翻转都调这里——此前渲染的单卡分支、组头分支、点击翻转分支
    // 各写一遍同一条判断，任一处漂移的表现就是「点不动」或「点了不收」

    /// 工具卡是否展开（卡所属条目索引 + 工具名）
    pub fn tool_open(&self, idx: usize, name: &str) -> bool {
        if is_edit_tool(name) {
            !self.tool_collapsed.contains(&idx)
        } else {
            self.tool_expanded.contains(&idx)
        }
    }

    pub fn toggle_tool(&mut self, idx: usize, name: &str) {
        if is_edit_tool(name) {
            flip(&mut self.tool_collapsed, idx);
        } else {
            flip(&mut self.tool_expanded, idx);
        }
        self.touch();
    }

    /// 一批工具卡是否展开（组首索引 + 批内是否含编辑类）
    pub fn group_open(&self, start: usize, edit: bool) -> bool {
        if edit {
            !self.tool_groups_collapsed.contains(&start)
        } else {
            self.tool_groups_open.contains(&start)
        }
    }

    pub fn toggle_group(&mut self, start: usize, len: usize) {
        let edit = group_is_edit(&self.entries, start, len);
        if edit {
            flip(&mut self.tool_groups_collapsed, start);
        } else {
            flip(&mut self.tool_groups_open, start);
        }
        self.touch();
    }

    /// 强制设定一张卡的展开态（不走翻转）：批量展开时用，翻转会让「本来就
    /// 展开的」反而收起来
    fn set_tool_open(&mut self, idx: usize, name: &str, open: bool) {
        if is_edit_tool(name) {
            if open {
                self.tool_collapsed.remove(&idx);
            } else {
                self.tool_collapsed.insert(idx);
            }
        } else if open {
            self.tool_expanded.insert(idx);
        } else {
            self.tool_expanded.remove(&idx);
        }
    }

    /// Ctrl+O：**逐级展开**最新一批工具卡。chat 视图没有焦点模型，键盘只能
    /// 作用在「刚发生的事」上——最新一批正是用户此刻要看的。
    ///
    /// 三档，每按一次多露一层：收起 → 摊开清单 → 全部明细 → 收起。
    /// 此前只有前两档：清单摊开后按第二下直接整批收起，于是「批里的子卡
    /// 折叠着，键盘打不开」（鼠标单击子卡一直可以，键盘用户却没有通路）
    pub fn toggle_latest_group(&mut self) {
        let latest = tool_groups(&self.entries).into_iter().flatten().next_back();
        let Some((start, len)) = latest else {
            return;
        };
        if !self.group_open(start, group_is_edit(&self.entries, start, len)) {
            self.toggle_group(start, len);
            return;
        }
        // 清单已摊开：把批里还折叠着的卡全部展开（第一档露出「有哪些卡」，
        // 这一档露出「卡里跑出了什么」）
        let collapsed: Vec<(usize, String)> = (start..start + len)
            .filter_map(|i| match self.entries.get(i) {
                Some(ChatEntry::ToolCard { name, .. }) => Some((i, name.clone())),
                _ => None,
            })
            .filter(|(i, name)| !self.tool_open(*i, name))
            .collect();
        if !collapsed.is_empty() {
            for (i, name) in collapsed {
                self.set_tool_open(i, &name, true);
            }
            self.touch();
            return;
        }
        // 明细也全开了：这一下才是收起
        self.toggle_group(start, len);
    }

    /// thinking 折叠行是否展开（默认折叠，翻转即开合）
    pub fn thinking_open(&self, key: ThinkingKey) -> bool {
        self.thinking_expanded.contains(&key)
    }

    pub fn toggle_thinking(&mut self, key: ThinkingKey) {
        flip(&mut self.thinking_expanded, key);
        self.touch();
    }
}

/// 集合翻转：在里面就移出、不在就插入（工具 / 组 / thinking 各处展开集合共用）
fn flip<T: Eq + std::hash::Hash>(set: &mut HashSet<T>, key: T) {
    if !set.remove(&key) {
        set.insert(key);
    }
}

/// 工具组是否编辑类（看组内任意一张卡的工具名）：渲染与点击翻转共用
pub fn group_is_edit(entries: &[ChatEntry], start: usize, len: usize) -> bool {
    entries[start..(start + len).min(entries.len())]
        .iter()
        .any(|e| matches!(e, ChatEntry::ToolCard { name, .. } if is_edit_tool(name)))
}

impl Default for ChatState {
    fn default() -> Self {
        Self::new()
    }
}

/// JSON 参数 → "key: value" 摘要（工具卡片显示，非原始 JSON）
/// 模型给用户看的一句话说明（参数里的 `description`，shell 类工具带）。
/// 实时路径由工具自报的 summary 带上来；历史重建的卡没有事件摘要，
/// 从这里补——否则恢复之后同一张卡显示的是裸命令，与实时不一致
pub fn args_description(args: &serde_json::Value) -> Option<String> {
    args.get("description")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// 工具调用参数的展示摘要：按工具展示表取最有信息量的那个键（命令 / 路径 /
/// 查询…），取不到再退回整个 JSON。**实时投影与恢复会话重建共用这一份**——
/// 两套写法会让同一张卡在恢复前后显示成两个样子
pub fn summarize_args(name: &str, args: &serde_json::Value) -> String {
    // 模型偶发发 null args（协议异常）：摘要显示空，不让 "(null)" 上屏
    if args.is_null() {
        return String::new();
    }
    // apply_patch 的关键参数是整段补丁正文：标题里放 `*** Begin Patch` 没有
    // 信息量，换成「改了什么」的摘要（单文件给路径，多文件给数量）
    if name == "apply_patch"
        && let Some(patch) = args.get("patch").and_then(|v| v.as_str())
    {
        return crate::ui::text::truncate_width(&patch_digest(patch), 60);
    }
    // 关键参数键来自工具展示表（与审批卡同一份，键序只有一处定义）
    if let Some((_, v)) = key_arg(name, args) {
        return crate::ui::text::truncate_width(v, 60);
    }
    crate::ui::text::truncate_width(&args.to_string(), 60)
}

/// 补丁摘要：目标文件数——单文件给路径（读起来知道改了哪儿），多文件给
/// 「N files」（一补丁改多处时列全路径反而糊成一片）
fn patch_digest(patch: &str) -> String {
    const TAGS: [&str; 3] = ["*** Update File: ", "*** Add File: ", "*** Delete File: "];
    let files: Vec<&str> = patch
        .lines()
        .filter_map(|line| {
            let line = line.trim();
            TAGS.iter().find_map(|tag| line.strip_prefix(tag))
        })
        .collect();
    match files.as_slice() {
        [] => String::new(),
        [only] => only.trim().to_string(),
        many => format!("{} files", many.len()),
    }
}

/// apply_patch 标题摘要：单文件给路径、多文件给数量——不再把补丁头
/// （`*** Begin Patch *** Update File: ...`）当摘要展示
#[test]
fn apply_patch_args_summary_is_file_digest() {
    let one = serde_json::json!({
        "patch": "*** Begin Patch\n*** Update File: src/run.rs\n@@\n-a\n+b\n*** End Patch"
    });
    assert_eq!(summarize_args("apply_patch", &one), "src/run.rs");
    let two = serde_json::json!({
        "patch": "*** Begin Patch\n*** Update File: a.rs\n*** Add File: b.rs\n*** End Patch"
    });
    assert_eq!(summarize_args("apply_patch", &two), "2 files");
}

/// timer 的标题摘要取 note（为什么唤醒），不是数字参数、也不是整段 JSON
#[test]
fn timer_args_summary_is_note_not_json() {
    let args = serde_json::json!({"after_secs": 240, "note": "读测试结果，绿了就提交"});
    assert_eq!(summarize_args("timer", &args), "读测试结果，绿了就提交");
}

// ─── 未收到结果的工具卡收尾 ──────────────────────────────────

/// 把仍处于 Running 的工具卡标成 Error 并写入原因——结果未知不能标成功
///（用户实拍：报错显示成「Ran …」、未知结果显示成 ✓）。实时落定
///（ChatState::settle_stuck_tools）与历史重建（构造 ChatState 之前只有
/// entries）共用这一份实现，避免两处出现两种结论
pub(crate) fn settle_stuck_entries(entries: &mut [ChatEntry], reason: &str) {
    for entry in entries.iter_mut() {
        if let ChatEntry::ToolCard {
            status,
            result,
            progress,
            ..
        } = entry
            && *status == ToolCallStatus::Running
        {
            *status = ToolCallStatus::Error;
            *progress = None;
            result.get_or_insert_with(|| reason.to_string());
        }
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
            duration: None,
        }
    }

    fn sub_card(id: &str) -> ChatEntry {
        ChatEntry::SubAgentCard {
            id: id.into(),
            title: "任务".into(),
            done: false,
            failed: false,
            tool_count: 0,
            last_action: String::new(),
            started: std::time::Instant::now(),
        }
    }

    /// 子 agent 卡复用：落定后再来事件必须**复活同一张卡**，不是新建一张。
    /// 此前 spawned 集合在落定时被清，下一个事件就命不中「首次见到」以外的
    /// 分支——实际是每次再派活多一张卡，而卡片自己写着「本轮完成 · 待机
    /// （可再派活）」
    #[test]
    fn sub_agent_card_revives_instead_of_duplicating() {
        let mut chat = ChatState::new();
        chat.push_entry(sub_card("a1"));
        assert!(chat.has_sub_agent_card("a1"));
        chat.sub_agent_tool_begin("a1", "read_file");
        chat.sub_agent_settle("a1", false);
        assert!(
            matches!(
                &chat.entries[0],
                ChatEntry::SubAgentCard {
                    done: true,
                    tool_count: 1,
                    ..
                }
            ),
            "落定后卡转终态、计数留在卡上"
        );

        // 再派活：同一张卡复活，计数在原来的基础上继续
        chat.sub_agent_tool_begin("a1", "grep");
        assert!(
            matches!(
                &chat.entries[0],
                ChatEntry::SubAgentCard {
                    done: false,
                    tool_count: 2,
                    ..
                }
            ),
            "复活同一张卡并继续计数"
        );
        assert_eq!(chat.entries.len(), 1, "不该多出一张卡");

        // 非工具事件同样复活
        chat.sub_agent_settle("a1", true);
        assert!(chat.sub_agent_revive("a1"));
        assert!(
            matches!(
                &chat.entries[0],
                ChatEntry::SubAgentCard {
                    done: false,
                    failed: false,
                    ..
                }
            ),
            "唤醒要连失败标记一起清"
        );
    }

    fn running_card(id: &str) -> ChatEntry {
        ChatEntry::ToolCard {
            id: id.into(),
            name: "read_file".into(),
            args_summary: "a.md".into(),
            status: ToolCallStatus::Running,
            result: None,
            summary: None,
            progress: None,
            started: std::time::Instant::now(),
            duration: None,
        }
    }

    /// 相邻的工具卡成一批（读 / 搜 / 命令 / 写入一视同仁）：一次回复里的
    /// 十几次调用折成一行组头才谈得上安静。中间夹一条非工具条目就断开
    #[test]
    fn tool_group_at_batches_adjacent_tool_cards() {
        let entries = vec![
            card("read_file"),
            card("read_file"),
            card("read_file"),
            ChatEntry::SystemInfo {
                text: "打断".into(),
            },
            card("read_file"),
            card("shell_exec"),
        ];
        // 三连：任意位置问都得到同一组 (0, 3)
        assert_eq!(tool_group_at(&entries, 0), Some((0, 3)));
        assert_eq!(tool_group_at(&entries, 2), Some((0, 3)));
        // 被打断之后：读 + 命令仍是一批（跨工具名）
        assert_eq!(tool_group_at(&entries, 4), Some((4, 2)));
        assert_eq!(tool_group_at(&entries, 5), Some((4, 2)));
        // 非工具条目：None
        assert_eq!(tool_group_at(&entries, 3), None);
    }

    /// 单张卡不套组：组头只在 ≥2 张时出现（一张卡折成「🛠 1 次工具」是纯噪声）
    #[test]
    fn single_tool_card_is_not_a_group() {
        let entries = vec![
            ChatEntry::UserMessage { text: "hi".into() },
            card("shell_exec"),
            ChatEntry::SystemInfo {
                text: "note".into(),
            },
            card("apply_patch"),
        ];
        for i in [1, 3] {
            assert_eq!(tool_group_at(&entries, i), None, "第 {i} 条是孤卡，不成批");
        }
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

    /// 最后一个工具跑完 → 「有执行中的工具卡」必须跟着变假。曾经 finish_tool
    /// 与 finalize_streaming 只推进版本号、不置脏，缓存就永远停在 true：TUI
    /// 回不到空闲态（80ms 空转）、历史布局缓存每秒重建——这条测试盯住那个漏
    #[test]
    fn finishing_last_tool_clears_running_flag() {
        let mut chat = ChatState::new();
        chat.push_entry(running_card("c1"));
        chat.refresh_running_tools();
        assert!(chat.tools_running, "有卡在跑时应为真");

        chat.finish_tool("c1", "done".into(), false, String::new());
        chat.refresh_running_tools();
        assert!(!chat.tools_running, "最后一个工具跑完应变假");

        // 流式落定也是一条写入路径（曾绕过 push_entry，漏置脏）
        chat.push_entry(running_card("c2"));
        chat.streaming_text.push_str("尾巴");
        chat.finalize_streaming();
        chat.refresh_running_tools();
        assert!(chat.tools_running, "还有卡在跑就仍为真");
        chat.finish_tool("c2", "done".into(), false, String::new());
        chat.finalize_streaming();
        chat.refresh_running_tools();
        assert!(!chat.tools_running);
    }

    /// 落定时仍未收尾的工具卡（ToolCallEnd 丢失 / 本轮被中断）要被收尾——
    /// 不能让本轮结束后卡片永远转圈（用户实拍：Running shell 一直挂着）
    #[test]
    fn settle_finalizes_stuck_running_cards() {
        let mut chat = ChatState::new();
        chat.push_entry(running_card("c1"));
        chat.push_entry(running_card("c2"));
        chat.settle_run_details();

        for entry in &chat.entries {
            let ChatEntry::ToolCard {
                status,
                result,
                progress,
                ..
            } = entry
            else {
                panic!("entries 里应只有工具卡");
            };
            assert_eq!(*status, ToolCallStatus::Error, "结果未知不能标成成功");
            assert!(result.is_some(), "应收尾并标注未收到结果");
            assert!(progress.is_none(), "进度行应清空");
        }
        chat.refresh_running_tools();
        assert!(!chat.tools_running, "收尾后不应还有执行中的工具");

        // 迟到的真结果仍按 id 覆盖（finish_tool 只按 id 找卡，不看状态）
        chat.finish_tool("c1", "真结果".into(), false, String::new());
        assert!(matches!(
            &chat.entries[0],
            ChatEntry::ToolCard {
                result: Some(text),
                ..
            } if text == "真结果"
        ));
    }

    /// 参数里的「一句话说明」：给用户看的，空白等于没给
    #[test]
    fn args_description_reads_model_note() {
        let with = serde_json::json!({"command": "cargo test", "description": " 跑一遍测试 "});
        assert_eq!(args_description(&with).as_deref(), Some("跑一遍测试"));
        let blank = serde_json::json!({"command": "ls", "description": "   "});
        assert_eq!(args_description(&blank), None, "空白说明等于没给");
        assert_eq!(
            args_description(&serde_json::json!({"command": "ls"})),
            None
        );
    }

    /// 展开判据与翻转同源：翻转一次，判据必须跟着变。此前渲染（单卡 / 组头）
    /// 与点击翻转各写一遍同一条规则，漂移的表现就是「点不动」或「点了不收」
    #[test]
    fn open_predicate_matches_toggle() {
        let mut chat = ChatState::new();
        chat.push_entry(card("read_file")); // 默认折叠
        chat.push_entry(card("apply_patch")); // 编辑类：默认展开
        assert!(!chat.tool_open(0, "read_file"));
        chat.toggle_tool(0, "read_file");
        assert!(chat.tool_open(0, "read_file"));
        chat.toggle_tool(0, "read_file");
        assert!(!chat.tool_open(0, "read_file"));
        assert!(chat.tool_open(1, "apply_patch"));
        chat.toggle_tool(1, "apply_patch");
        assert!(
            !chat.tool_open(1, "apply_patch"),
            "编辑类默认展开，点一次收起"
        );

        // 组：默认折叠，翻转集合即开合
        let mut g = ChatState::new();
        g.push_entry(card("grep"));
        g.push_entry(card("grep"));
        assert!(!g.group_open(0, false));
        g.toggle_group(0, 2);
        assert!(g.group_open(0, false));
        g.toggle_group(0, 2);
        assert!(!g.group_open(0, false));
        // Ctrl+O 的键盘通路：逐级展开最新一批（清单 → 明细 → 收起）
        g.toggle_latest_group();
        assert!(g.group_open(0, false), "第一档：摊开清单");
        g.toggle_latest_group();
        assert!(
            g.tool_open(0, "grep") && g.tool_open(1, "grep"),
            "第二档：批里的卡全部展开"
        );
        g.toggle_latest_group();
        assert!(!g.group_open(0, false), "第三档：收起整批");

        // thinking：翻转即开合
        let mut t = ChatState::new();
        let k = ThinkingKey::Entry(0);
        assert!(!t.thinking_open(k));
        t.toggle_thinking(k);
        assert!(t.thinking_open(k));
        t.toggle_thinking(k);
        assert!(!t.thinking_open(k));
    }

    /// 实时 thinking 默认一行摘要；用户可展开，Run 落定后回到折叠。
    #[test]
    fn live_thinking_expands_then_collapses_at_run_end() {
        let mut c = ChatState::new();
        c.apply_event(&AgentEvent::ThinkingDelta { text: "想".into() });
        assert!(
            !c.thinking_open(ThinkingKey::Streaming),
            "推理进行中默认只显示摘要"
        );
        c.toggle_thinking(ThinkingKey::Streaming);
        assert!(
            c.thinking_open(ThinkingKey::Streaming),
            "用户可展开实时推理"
        );
        c.streaming_text = "答案".into();
        c.finalize_streaming();
        assert!(
            c.thinking_open(ThinkingKey::Entry(0)),
            "同 Run 内的后续工具执行期间继续保持可见"
        );
        c.settle_run_details();
        assert!(!c.thinking_open(ThinkingKey::Entry(0)), "Run 落定后应收起");

        // 下一条流同样从折叠摘要开始
        c.apply_event(&AgentEvent::ThinkingDelta {
            text: "再想".into(),
        });
        assert_eq!(c.streaming_thinking, "再想");
        assert!(!c.thinking_open(ThinkingKey::Streaming), "新 Run 默认折叠");
    }

    #[test]
    fn live_tool_details_expand_then_collapse_at_run_end() {
        let mut chat = ChatState::new();
        chat.apply_event(&AgentEvent::ToolCallBegin {
            id: "t1".into(),
            name: "read_file".into(),
            args: serde_json::json!({"path": "a.md"}),
        });
        assert!(!chat.tool_open(0, "read_file"), "运行中默认只显示标题");
        chat.toggle_tool(0, "read_file");
        assert!(chat.tool_open(0, "read_file"), "用户可展开运行中的工具");

        chat.finish_tool("t1", "ok".into(), false, "读取 a.md".into());
        assert!(!chat.tool_open(0, "read_file"), "工具结束后立即收回详情");

        chat.settle_run_details();
        assert!(!chat.tool_open(0, "read_file"), "Run 落定后收起");
        chat.toggle_tool(0, "read_file");
        assert!(chat.tool_open(0, "read_file"), "用户仍可手动展开");
    }

    #[test]
    fn live_tools_stay_compact_across_the_whole_run() {
        let mut chat = ChatState::new();
        for (id, name) in [("t1", "read_file"), ("t2", "grep")] {
            chat.apply_event(&AgentEvent::ToolCallBegin {
                id: id.into(),
                name: name.into(),
                args: serde_json::json!({"path": "a.md"}),
            });
            chat.finish_tool(id, "ok".into(), false, String::new());
        }

        assert!(!chat.tool_open(0, "read_file"));
        assert!(!chat.tool_open(1, "grep"));
        chat.settle_run_details();
        assert!(!chat.tool_open(0, "read_file"));
        assert!(!chat.tool_open(1, "grep"));
    }

    /// 单趟的 tool_groups 与逐条问的 tool_group_at 必须同解——渲染走前者、
    /// 点击走后者，两处对「谁是组首」判断不一致就会出现点开一张卡、另一处
    /// 不认的情况
    #[test]
    fn tool_groups_matches_tool_group_at() {
        let entries = vec![
            ChatEntry::UserMessage { text: "hi".into() },
            card("grep"),
            card("grep"),
            ChatEntry::SystemInfo {
                text: "打断".into(),
            },
            card("read_file"),
            card("read_file"),
            card("read_file"),
            card("grep"),
        ];
        let groups = tool_groups(&entries);
        assert_eq!(groups.len(), entries.len());
        for (i, group) in groups.iter().enumerate() {
            assert_eq!(*group, tool_group_at(&entries, i), "第 {i} 条不一致");
        }
    }

    /// TextDelta 先进匀速泵（渲染帧按节奏放出）；定稿时必须放光——
    /// 定稿的 entry 是完整文本，字符不能留在泵里
    #[test]
    fn text_delta_goes_through_the_pacer_and_finalize_drains_it() {
        let mut chat = ChatState::new();
        chat.apply_event(&AgentEvent::TextDelta {
            text: "hello world".into(),
        });
        assert!(
            chat.streaming_text.is_empty(),
            "delta 不直接上屏（匀速泵在中间）"
        );
        assert!(!chat.stream_pacer.is_empty(), "字符应在泵里等放行");
        assert!(chat.has_content(), "泵里有字符就算有内容（欢迎卡不该闪现）");

        chat.finalize_streaming();
        assert!(chat.stream_pacer.is_empty(), "定稿要放光泵");
        assert!(matches!(
            chat.entries.last(),
            Some(ChatEntry::AssistantText { text, .. }) if text == "hello world"
        ));
    }
}
