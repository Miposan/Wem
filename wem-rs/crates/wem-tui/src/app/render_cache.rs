//! 渲染缓存的键与失效 —— 「这一份视觉行要不要重建」只有这一处判据。
//!
//! 对话块（app::chat::blocks）与任务视图（app::units）缓存的是同一种东西：
//! 排版好的视觉行。此前两处各有一套键、各有一个版本号来源（对话是条目版本表
//! 加一个手写的置脏日志，任务是一个写入时自增的计数），同一个问题「内容变了吗、
//! 宽和主题变了吗」在两处各答一遍，靠写入方各记各的账。现在键只有 CacheKey
//! 一种，内容版本只有 Revs 一处，推进失效只有 Revs 的方法一个入口。
//!
//! 产物本身的形状不合并：对话缓存的是一块块视觉行加已解析的点击目标，任务缓存
//! 的是整段输出的一串视觉行——粒度与载荷都不同，合并只会逼一方带一堆空字段。

use ratatui::text::Line;

// ─── 键 ─────────────────────────────────────────────────────

/// 版面环境：宽度 + 主题。任一变了，所有缓存的视觉行都要重排，所以它既是键的
/// 第一维，也是「整份缓存作废」的判据（渲染帧开头比一次，比不中就不必逐块算键）
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Layout {
    pub width: usize,
    pub theme: &'static str,
}

/// 一份视觉行产物的重建键：任一项不同即重建，相同则整份复用（连它的视觉行与
/// 点击目标）。键里不出现帧号这类每帧都变的东西，只有真正决定画面的内容事实
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CacheKey {
    /// 版面环境（宽 + 主题）
    pub layout: Layout,
    /// 本产物覆盖的各单元的内容版本（由 Revs 推进）
    pub revs: Vec<u64>,
    /// 覆盖的单元区间 (start, len)：条目插入 / 合并成组会让它变，保证对齐不串
    pub span: (usize, usize),
    /// 影响本产物渲染的开合态。单条目 = [它自己]；工具批 = [整批是否展开,
    /// 批内每张卡是否展开]——只记整批的话，点开批里某张卡时键不变、块被复用，
    /// 画面一动不动；无开合概念的产物（任务输出）留空
    pub open: Vec<bool>,
    /// 首行要不要空一行（与前一块的种类决定，见 ui::chat 的空行规则）。空行算
    /// 本产物自己的首行——产物各自独立缓存，尾巴依赖「下一块是谁」就等于把
    /// 缓存键绑到邻居身上
    pub lead_blank: bool,
    /// 秒级时间戳：**仅当产物含运行中的内容时才非 0**（卡上耗时文本一秒一变，
    /// 需要每秒重建该块）；静态产物恒为 0，不因时间流逝而重建
    pub secs: u64,
}

impl CacheKey {
    /// 单一产物的键：整份内容算一个单元，没有分块、没有开合（任务输出这类视图）
    pub fn whole(layout: Layout, rev: u64) -> Self {
        Self {
            layout,
            revs: vec![rev],
            span: (0, 1),
            open: Vec::new(),
            lead_blank: false,
            secs: 0,
        }
    }
}

// ─── 内容版本与失效单 ───────────────────────────────────────

/// 内容版本表 + 自上次取走以来的改动单。
///
/// 写入方每改一处内容就调一次对应的方法：改哪条 mark 哪条，增删重排用置结构位
/// 的那几个。缓存键的版本维由此而来，渲染帧的失效单（这一帧只该重算哪几块）也
/// 由此而来——「改了内容」与「登记失效」是同一个调用，忘不了。手写置脏布尔的老
/// 故障正是「改了内容忘了置脏，缓存永不更新」（真踩过：最后一个工具跑完后
/// 「有执行中的工具卡」永远为真，TUI 回不到空闲态）。
///
/// 单元索引由写入方给：对话是条目下标，任务输出整份算一个单元。
/// 版本只有相等 / 不等两种用途，不必连号；seq 只是保证每次 mark 都换一个新值。
#[derive(Default)]
pub struct Revs {
    seq: u64,
    revs: Vec<u64>,
    structural: bool,
    changed: Vec<usize>,
}

/// 自上次取走以来的改动。结构变了（条目增删 / 重排 / 整表替换）要重切产物，不只是
/// 重建命中的那几块，所以它与「哪几条被就地改了」分开记
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Changes {
    pub structural: bool,
    pub units: Vec<usize>,
}

impl Revs {
    /// count 个单元、每个一个新版本（新建一份内容时用）
    pub fn units(count: usize) -> Self {
        let mut revs = Self::default();
        revs.replace(count);
        revs
    }

    /// 第 idx 个单元的内容版本（没有这个单元就是 0）
    pub fn rev(&self, idx: usize) -> u64 {
        self.revs.get(idx).copied().unwrap_or(0)
    }

    /// 就地改动了第 idx 个单元：它的内容或它的开合态变了
    pub fn mark(&mut self, idx: usize) {
        let Some(slot) = self.revs.get_mut(idx) else {
            return;
        };
        self.seq += 1;
        *slot = self.seq;
        // 同一帧内同一条改多次只记一次（改动单因此不会长过单元数；消费方本来
        // 也要排序去重）
        if !self.changed.contains(&idx) {
            self.changed.push(idx);
        }
    }

    /// 追加一个单元（新增一条）
    pub fn push(&mut self) {
        self.seq += 1;
        self.revs.push(self.seq);
        self.structural = true;
    }

    /// 在最前面插入 count 个单元（前插历史：原有单元的索引整体后移）
    pub fn insert_front(&mut self, count: usize) {
        let mut fresh = Vec::with_capacity(count);
        for _ in 0..count {
            self.seq += 1;
            fresh.push(self.seq);
        }
        self.revs.splice(0..0, fresh);
        self.structural = true;
    }

    /// 整表替换：count 个单元全部换新（旧的全不作数）
    pub fn replace(&mut self, count: usize) {
        self.revs.clear();
        for _ in 0..count {
            self.seq += 1;
            self.revs.push(self.seq);
        }
        self.structural = true;
    }

    /// 清空（内容没了）
    pub fn clear(&mut self) {
        self.revs.clear();
        self.structural = true;
    }

    /// 有改动还没被取走吗（渲染帧之外问一句：要不要重算依赖内容的派生量）
    pub fn pending(&self) -> bool {
        self.structural || !self.changed.is_empty()
    }

    /// 取走改动单（渲染帧开头调一次）
    pub fn take(&mut self) -> Changes {
        Changes {
            structural: std::mem::take(&mut self.structural),
            units: std::mem::take(&mut self.changed),
        }
    }
}

// ─── 单一产物的缓存 ─────────────────────────────────────────

/// 视觉行缓存：键相同直接复用，不同才重建。整份内容一个产物的视图用它
/// （任务输出）；对话块的分块产物见 app::chat::blocks 的 ChatRender
#[derive(Default)]
pub struct VisualCache {
    key: Option<CacheKey>,
    visual: Vec<Line<'static>>,
}

impl VisualCache {
    /// 键相同吗（渲染帧开头问一次；相同就不必重建）
    pub fn matches(&self, key: &CacheKey) -> bool {
        self.key.as_ref() == Some(key)
    }

    /// 重建结果落进缓存
    pub fn set(&mut self, key: CacheKey, visual: Vec<Line<'static>>) {
        self.key = Some(key);
        self.visual = visual;
    }

    pub fn visual(&self) -> &[Line<'static>] {
        &self.visual
    }

    pub fn is_empty(&self) -> bool {
        self.visual.is_empty()
    }
}
