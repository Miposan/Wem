//! 视觉行缓存 —— 「键不匹配才重建」的视觉行与它的重建键
//!
//! 对话视图（几百到几千条消息）与任务视图（进程输出流）做的是同一件事：把
//! 内容 render/wrap 成视觉行缓存起来，宽度或内容变了才重建。此前两处各写一套
//! 失效机制——对话用结构化键，任务用手写的 `*_dirty` 布尔加宽度字段。手写失效
//! 的典型故障是「改了内容忘了置脏，缓存于是永不更新」（这个坑真踩过：「有执行
//! 中的工具卡」标记漏置脏，TUI 再也回不到空闲态）。键的比较现在只有一处。
//!
//! 顺带捡回一个旧隐患：任务视图的视觉行里嵌着主题色，但它原先不看主题，
//! 换主题后缓存不重建，颜色会停在旧主题上。

use ratatui::text::Line;

/// 重建键：宽度 + 内容版本 + 主题名 + 动画维度（时间戳只在画面动时参与）
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VisualKey {
    pub width: usize,
    /// 内容版本：写入方每改一次内容 +1（缓存据此感知内容变化）
    pub version: u64,
    /// 主题名（&'static：免每帧 String 分配，键比较在热路径上）
    pub theme: &'static str,
    /// 画面在动吗（spinner / 逐秒耗时）；不动则 secs 不参与比较
    pub animating: bool,
    /// 秒级时间戳
    pub secs: u64,
}

impl VisualKey {
    /// 只有宽度、内容版本、主题参与（没有动画维度的视图用这个）
    pub fn plain(width: usize, version: u64, theme: &'static str) -> Self {
        Self {
            width,
            version,
            theme,
            animating: false,
            secs: 0,
        }
    }
}

/// 视觉行缓存：键相同直接复用，不同才重建
#[derive(Debug, Clone, Default, PartialEq)]
pub struct VisualCache {
    key: Option<VisualKey>,
    visual: Vec<Line<'static>>,
    /// 逻辑行 → 视觉行起始偏移（点击定位用；不需要的视图留空）
    offsets: Vec<usize>,
}

impl VisualCache {
    /// 键相同吗（渲染帧开头问一次；相同就不必构建）
    pub fn matches(&self, key: &VisualKey) -> bool {
        self.key.as_ref() == Some(key)
    }

    /// 重建结果落进缓存
    pub fn set(&mut self, key: VisualKey, visual: Vec<Line<'static>>, offsets: Vec<usize>) {
        self.key = Some(key);
        self.visual = visual;
        self.offsets = offsets;
    }

    pub fn key(&self) -> Option<&VisualKey> {
        self.key.as_ref()
    }

    pub fn visual(&self) -> &[Line<'static>] {
        &self.visual
    }

    pub fn offsets(&self) -> &[usize] {
        &self.offsets
    }

    pub fn len(&self) -> usize {
        self.visual.len()
    }

    pub fn is_empty(&self) -> bool {
        self.visual.is_empty()
    }
}
