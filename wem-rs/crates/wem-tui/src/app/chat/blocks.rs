//! 对话区的逐块渲染缓存：块、块键、渲染单元与流式渲染状态。

use ratatui::text::Line;

use super::entry::{ChatEntry, ThinkingKey, ToolCallStatus, group_is_edit, tool_groups};
use super::state::ChatState;
use crate::app::render_cache::{CacheKey, Layout};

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
    pub key: CacheKey,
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
    pub(crate) key: CacheKey,
    /// 上一次重建时的版面环境：变了就整份失效（键里含这两项）
    pub(crate) layout: Layout,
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

/// 把 entries 切成渲染单元（工具组整组算一个，其余条目各一个），填进复用
/// 缓冲。规则：**前后都是工具卡时不空行，其余情况空一行**——连续的读 / 搜 /
/// 跑本来就是一件事的步骤，中间的空行只是把屏占满
pub(crate) fn fill_regions(entries: &[ChatEntry], out: &mut Vec<Region>) {
    out.clear();
    let groups = tool_groups(entries);
    let is_tool = |i: Option<usize>| {
        i.and_then(|i| entries.get(i))
            .is_some_and(|e| matches!(e, ChatEntry::ToolCard { .. }))
    };
    let mut i = 0;
    while i < entries.len() {
        match groups.get(i).copied().flatten() {
            Some((start, len)) if start == i => {
                // 组本身就是一串工具卡：前一块也是工具卡时不空行
                out.push(Region {
                    start,
                    len,
                    lead_blank: i > 0 && !is_tool(i.checked_sub(1)),
                });
                i += len;
            }
            Some(_) => i += 1, // 组员（正常不会走到：组首已按 len 跳过）
            None => {
                out.push(Region {
                    start: i,
                    len: 1,
                    lead_blank: i > 0 && !(is_tool(Some(i)) && is_tool(i.checked_sub(1))),
                });
                i += 1;
            }
        }
    }
}

/// 第 idx 条属于哪一块（regions 按 start 升序且首尾相接，二分即得）
pub(crate) fn block_of(regions: &[Region], idx: usize) -> Option<usize> {
    let i = regions.partition_point(|r| r.start <= idx).checked_sub(1)?;
    let region = regions.get(i)?;
    (idx < region.start + region.len).then_some(i)
}

/// 块内有没有运行中的工具卡：只有这种块需要逐秒重建（卡上耗时一秒一变）
pub(crate) fn region_animating(entries: &[ChatEntry], region: &Region) -> bool {
    entries[region.start..region.start + region.len]
        .iter()
        .any(|e| {
            matches!(
                e,
                ChatEntry::ToolCard {
                    status: ToolCallStatus::Running,
                    ..
                }
            )
        })
}

/// 就地算出块的重建键，填进 out。
///
/// 写成「填进 out」而不是「返回新键」，是因为比较也要一次键：每个键自带两个
/// Vec，全量比较时每个块都分配一次，长对话里就是每帧几毫秒的无谓开销
pub(crate) fn fill_key(
    chat: &ChatState,
    region: &Region,
    layout: Layout,
    now: u64,
    out: &mut CacheKey,
) {
    out.layout = layout;
    out.revs.clear();
    out.revs
        .extend((region.start..region.start + region.len).map(|i| chat.revs.rev(i)));
    out.open.clear();
    if region.len > 1 {
        out.open.push(chat.group_open(
            region.start,
            group_is_edit(&chat.entries, region.start, region.len),
        ));
        // 批内每张卡的开合也要进键：否则点开子卡时键不变、块被复用
        out.open
            .extend(
                (region.start..region.start + region.len).map(|i| match chat.entries.get(i) {
                    Some(ChatEntry::ToolCard { name, .. }) => chat.tool_open(i, name),
                    _ => false,
                }),
            );
    } else {
        out.open.push(match chat.entries.get(region.start) {
            Some(ChatEntry::ToolCard { name, .. }) => chat.tool_open(region.start, name),
            Some(ChatEntry::AssistantText { .. }) => {
                chat.thinking_open(ThinkingKey::Entry(region.start))
            }
            _ => false,
        });
    }
    out.span = (region.start, region.len);
    // 含运行中工具卡的块才带上秒级戳（耗时文本一秒一变）；其余恒 0，不因此重建
    out.secs = if region_animating(&chat.entries, region) {
        now
    } else {
        0
    };
    out.lead_blank = region.lead_blank;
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
