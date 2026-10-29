//! Overlay — 居中浮层状态（会话恢复 / 模型选择 / 帮助）
//!
//! 一个浮层容器三种内容（kind 决定按键路由与渲染）：
//! - Session：/resume 会话列表（scope 过滤 + 字符过滤 + d 删除）
//! - Model：/model 模型选择（数据源 agent.models）
//! - Help：? / /help 按键速查
//!
//! 数据留在原处（resume_items / agent.models），浮层只持选中索引与过滤词。

use wem_protocol::session::{RewindPoint, SessionSummary};

/// 浮层内容类型
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverlayKind {
    /// /resume 会话列表
    Session,
    /// /model 模型选择
    Model,
    /// ? / /help 按键速查
    Help,
    /// /config 模型配置表单（状态在 App.config_form，本枚举只管路由）
    Config,
    /// Ctrl+R 历史搜索（数据源 input.history）
    History,
    /// /rewind 回退点列表（数据源 picker.rewind_points）
    Rewind,
}

/// 用户选中的回退目标。快照点由服务端预先绑定到消息边界，
/// 客户端不根据时间自行推断。
#[derive(Debug, Clone)]
pub struct PendingRewind {
    pub point_id: String,
}

/// Session 浮层的列表范围（对齐 Codex 的 Cwd ↔ All；Tab 切换）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverlayScope {
    /// 只看当前项目的会话（working_dir 过滤）
    Project,
    /// 全部项目的会话
    All,
}

pub struct OverlayState {
    /// 浮层是否打开。**与运行状态正交**：浮层开着时回复可能仍在进行，
    /// 关掉浮层不该影响「轮次跑到哪了」。此前浮层开合用 AppPhase::Picking
    /// 表示，关浮层一律写成 Idle——运行中打开 /resume 再关掉，TUI 就以为
    /// 自己空闲了（footer 显示 ready、回车不再排队、Ctrl+C 变成退出）
    pub open: bool,
    pub kind: OverlayKind,
    /// Session 列表范围（默认只看当前项目）
    pub scope: OverlayScope,
    /// Session 数据源（拉取后常驻；过滤视图按 title 即时计算）
    pub resume_items: Vec<SessionSummary>,
    /// 选中索引（基于过滤后的可见列表）
    pub selected: usize,
    /// Session 过滤词（title 子串匹配，大小写不敏感）
    pub filter: String,
    /// History 浮层过滤词（Ctrl+R；子串匹配，大小写不敏感）
    pub history_filter: String,
    pub pending_resume: Option<String>,
    /// Session 浮层的删除确认态：首次 d 只进入确认（提示再按一次），第二击
    /// 才真删——删除会话不可恢复，参考产品的会话选择器都要求确认
    pub confirm_delete: bool,
    /// Session 浮层中按 d 删除的会话（tick 异步消费）
    pub pending_destroy: Option<String>,
    pub pending_resume_picker: bool,
    /// scope 切换后的懒重拉（Session 浮层，tick 异步消费）
    pub pending_scope_reload: bool,
    pub pending_new_session: bool,
    pub pending_stats: bool,
    pub pending_permissions: bool,
    pub pending_compact: bool,
    pub pending_diff: bool,
    /// /rewind 回退点列表（拉取后常驻）
    pub rewind_points: Vec<RewindPoint>,
    /// /rewind 选中后待执行的恢复（tick 异步消费）
    pub pending_rewind: Option<PendingRewind>,
    /// /rewind 打开请求（tick 拉列表后开浮层）
    pub pending_rewind_picker: bool,
}

impl OverlayState {
    pub fn new() -> Self {
        Self {
            open: false,
            kind: OverlayKind::Session,
            scope: OverlayScope::Project,
            resume_items: Vec::new(),
            selected: 0,
            filter: String::new(),
            history_filter: String::new(),
            pending_resume: None,
            confirm_delete: false,
            pending_destroy: None,
            pending_resume_picker: false,
            pending_scope_reload: false,
            pending_new_session: false,
            pending_stats: false,
            pending_permissions: false,
            pending_compact: false,
            pending_diff: false,
            rewind_points: Vec::new(),
            pending_rewind: None,
            pending_rewind_picker: false,
        }
    }

    /// 打开浮层（kind 决定内容与按键路由）。选中项由调用方按需设置
    pub fn open(&mut self, kind: OverlayKind) {
        self.kind = kind;
        self.open = true;
        self.confirm_delete = false;
    }

    /// 关闭浮层（运行状态不动——浮层与「回复是否进行中」是两件事）
    pub fn close(&mut self) {
        self.open = false;
        self.confirm_delete = false;
    }

    /// 过滤后的会话可见列表（filter 空 = 全部）
    pub fn filtered_sessions(&self) -> Vec<&SessionSummary> {
        let needle = self.filter.to_lowercase();
        self.resume_items
            .iter()
            .filter(|s| fuzzy_contains(&s.title, &needle))
            .collect()
    }

    /// 历史搜索可见列表（原历史索引，逆序 = 最近优先；filter 空 = 全部）
    pub fn filtered_history(&self, history: &[String]) -> Vec<usize> {
        let needle = self.history_filter.to_lowercase();
        history
            .iter()
            .enumerate()
            .rev()
            .filter(|(_, h)| fuzzy_contains(h, &needle))
            .map(|(i, _)| i)
            .collect()
    }
}

impl Default for OverlayState {
    fn default() -> Self {
        Self::new()
    }
}

/// 子串匹配（大小写不敏感；needle 为空 = 恒真）。浮层过滤共用谓词：
/// 会话过滤 / 历史搜索 / config 选择层（filtered_pick_items）
pub(crate) fn fuzzy_contains(haystack: &str, needle_lower: &str) -> bool {
    needle_lower.is_empty() || haystack.to_lowercase().contains(needle_lower)
}

/// 列表浮层的公共导航键：↑↓ / j/k 移动选中、字符进过滤词、Backspace 退格。
/// 返回 true = 已消费（调用方只再处理自己特有的键：Enter / d / Tab / Esc…）。
///
/// 五个列表浮层（会话 / 历史 / 模型 / 快照 / 配置选择）此前各写一遍这套语义，
/// 修饰键守卫与 typing 规则已经分叉——History 走了 ⌃ 守卫、Session 没走，
/// ⌃D 删会话就是这么漏出来的。现在语义只在这里定义一次。
///
/// - filter 为 None 的浮层（模型 / 快照）没有可输入的地方，字符键落回调用方
/// - reserved 是调用方保留的字符键（如会话浮层的 d 删除）：未在过滤输入时
///   不进过滤词、交回调用方；正在过滤时它们照旧是普通字符
pub fn list_nav_key(
    key: crossterm::event::KeyEvent,
    selected: &mut usize,
    len: usize,
    filter: Option<&mut String>,
    reserved: &[char],
) -> bool {
    use crossterm::event::{KeyCode, KeyModifiers};
    // 未绑定的 ⌃/⌥ 组合不插入字符（主输入框同款守卫）
    let bare = !key
        .modifiers
        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
    // 过滤中（已有过滤词）时 j/k 让位为普通字符——否则含这两个字母的条目
    // 永远搜不到
    let typing = filter.as_deref().is_some_and(|f| !f.is_empty());
    match key.code {
        KeyCode::Up => {
            *selected = selected.saturating_sub(1);
            true
        }
        KeyCode::Down => {
            if *selected + 1 < len {
                *selected += 1;
            }
            true
        }
        KeyCode::Char('k') if bare && !typing => {
            *selected = selected.saturating_sub(1);
            true
        }
        KeyCode::Char('j') if bare && !typing => {
            if *selected + 1 < len {
                *selected += 1;
            }
            true
        }
        // 调用方保留的字符（如 d 删除）：未在过滤时交回调用方
        KeyCode::Char(c) if bare && !typing && reserved.contains(&c) => false,
        KeyCode::Backspace => match filter {
            Some(f) => {
                f.pop();
                *selected = 0;
                true
            }
            None => false,
        },
        KeyCode::Char(_) if !bare => true, // 组合键到此为止，不落进过滤词
        KeyCode::Char(c) => match filter {
            Some(f) => {
                f.push(c);
                *selected = 0;
                true
            }
            None => false,
        },
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::{fuzzy_contains, list_nav_key};

    /// 公共列表导航：↑↓ 夹紧、无过滤词时字符交回、有过滤词时进词、
    /// 保留键（d）交回、⌃ 组合不插入
    #[test]
    fn list_nav_key_covers_common_semantics() {
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        let mut sel = 0usize;
        assert!(list_nav_key(
            KeyEvent::from(KeyCode::Down),
            &mut sel,
            3,
            None,
            &[]
        ));
        assert_eq!(sel, 1);
        assert!(list_nav_key(
            KeyEvent::from(KeyCode::Up),
            &mut sel,
            3,
            None,
            &[]
        ));
        assert_eq!(sel, 0);
        assert!(
            list_nav_key(KeyEvent::from(KeyCode::Up), &mut sel, 3, None, &[]),
            "首项上移不越界、仍算消费"
        );
        assert_eq!(sel, 0);

        // 没有过滤词的列表：字符键交回调用方
        assert!(!list_nav_key(
            KeyEvent::from(KeyCode::Char('x')),
            &mut sel,
            3,
            None,
            &[]
        ));

        // 有过滤词：字符进词、选中归零
        let mut filter = String::new();
        sel = 2;
        assert!(list_nav_key(
            KeyEvent::from(KeyCode::Char('a')),
            &mut sel,
            3,
            Some(&mut filter),
            &['d']
        ));
        assert_eq!((filter.as_str(), sel), ("a", 0));
        // 保留键 d：未在过滤时交回调用方；已在过滤时它是普通字符
        let mut empty = String::new();
        assert!(
            !list_nav_key(
                KeyEvent::from(KeyCode::Char('d')),
                &mut sel,
                3,
                Some(&mut empty),
                &['d']
            ),
            "未过滤时交回调用方"
        );
        assert!(empty.is_empty());
        assert!(
            list_nav_key(
                KeyEvent::from(KeyCode::Char('d')),
                &mut sel,
                3,
                Some(&mut filter),
                &['d']
            ),
            "已在过滤时 d 照旧进词"
        );
        assert_eq!(filter, "ad");

        // ⌃ 组合：消费但不插入
        let ctrl_x = KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL);
        assert!(list_nav_key(ctrl_x, &mut sel, 3, Some(&mut filter), &[]));
        assert_eq!(filter, "ad", "⌃ 组合不进过滤词");
    }

    #[test]
    fn fuzzy_contains_case_insensitive_and_empty() {
        assert!(fuzzy_contains("Hello Wem", ""));
        assert!(fuzzy_contains("Hello Wem", "hello"));
        assert!(fuzzy_contains("你好世界", "好世"));
        assert!(!fuzzy_contains("Hello", "xyz"));
    }
}
