//! 对话区的逐块渲染缓存：块、块键、失效粒度与流式渲染状态。

use ratatui::text::Line;

use super::entry::ThinkingKey;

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
    pub(super) fn entry(&mut self, idx: usize) {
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
