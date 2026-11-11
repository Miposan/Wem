//! UnitsState — 执行单元条与观察视图状态
//!
//! 会话名下的执行单元（主 agent / 子 agent / 后台任务）常驻输入框上方一条；
//! Ctrl+←/→ 在环内切换观察视图（主区显示对应单元的流）。取代旧的 /agents
//! 浮层（模态、专门去看）。集合由 daemon 的 roster 推送维护，子 agent 的
//! 实时细节走事件流缓冲。

use std::collections::HashMap;
use std::time::{Duration, Instant};

use ratatui::layout::Rect;

use wem_protocol::session::SessionRoster;

use super::{ChatView, ScrollState};

/// 观察目标：主视图（聊天）/ 某个子 agent / 某个后台任务
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ObserveTarget {
    Main,
    Sub(String),
    Task(String),
}

/// 执行单元条与观察视图状态
pub struct UnitsState {
    /// 当前 roster（daemon 推送维护；None = 尚未收到首次推送/拉取）
    pub roster: Option<SessionRoster>,
    /// 当前观察目标（Main = 聊天视图）
    pub observe: ObserveTarget,
    /// 各子 agent 的观察视图（agent_id → 完整对话视图：内容 + 自己的
    /// 滚动；与主对话同构，渲染走同一管线）
    pub views: HashMap<String, ChatView>,
    /// 任务视图的滚动状态（每个任务一份，与子 agent 的 ChatView 同构：
    /// 滚动模型只有一种——offset 是首行行号，auto_follow 表示贴底跟随）。
    /// 曾经任务视图另立一套「距底行数」+ 一张 HashMap 记忆，两种模型让每个
    /// 滚动操作都得写两遍，语义还相反
    pub task_scrolls: HashMap<String, ScrollState>,
    /// 当前观察任务的输出文本（tail 式增量累积，进入与运行中定时刷新）
    pub task_text: String,
    /// task_text 的字符数（增量维护：截尾与判长都靠它，不每次全串数一遍）
    pub task_chars: usize,
    /// 任务输出已读字符数（增量拉取起点；进任务视图清零）
    pub task_offset: usize,
    /// 任务输出的视觉行缓存（与对话视图同一套：键不匹配才重建）
    pub task_cache: crate::app::visual_cache::VisualCache,
    /// 任务输出内容版本（写入时 +1；缓存键的一部分——手写 dirty 布尔漏置位
    /// 就会永远不重建，版本号也一样要靠写入方，但它与「内容变了」是同一个动作）
    task_version: u64,
    /// 上次任务输出拉取时刻（运行中限频：每秒一次）
    pub task_fetched_at: Option<Instant>,

    // ─── tick 消费（sync 键处理只置位）──────────────────────
    /// 初始拉取 roster（启动一次；此后靠推送）
    pub pending_roster: bool,
    /// 拉观察中子 agent 的存档投影
    pub pending_archive: Option<String>,
    /// 拉观察中任务的输出
    pub pending_task_fetch: bool,
    /// 终止当前观察单元（子 agent 取消 / 任务终止）
    pub pending_stop: Option<ObserveTarget>,

    // ─── 渲染回写（鼠标点击命中）────────────────────────────
    /// 条的区域
    pub bar_area: Option<Rect>,
    /// 条上各段（目标 → 起 x、宽；点击命中用）
    pub bar_segments: Vec<(ObserveTarget, u16, u16)>,
}

impl UnitsState {
    pub fn new() -> Self {
        Self {
            roster: None,
            observe: ObserveTarget::Main,
            views: HashMap::new(),
            task_scrolls: HashMap::new(),
            task_text: String::new(),
            task_chars: 0,
            task_offset: 0,
            task_cache: crate::app::visual_cache::VisualCache::default(),
            task_version: 0,
            task_fetched_at: None,
            pending_roster: true,
            pending_archive: None,
            pending_task_fetch: false,
            pending_stop: None,
            bar_area: None,
            bar_segments: Vec::new(),
        }
    }

    /// 执行单元环：Main + 子 agent + 任务（Ctrl+←/→ 的循环顺序）
    pub fn ring(&self) -> Vec<ObserveTarget> {
        let mut ring = vec![ObserveTarget::Main];
        if let Some(roster) = &self.roster {
            ring.extend(
                roster
                    .sub_agents
                    .iter()
                    .map(|e| ObserveTarget::Sub(e.id.clone())),
            );
            ring.extend(
                roster
                    .tasks
                    .iter()
                    .map(|e| ObserveTarget::Task(e.id.clone())),
            );
        }
        ring
    }

    /// 环内切换（delta = ±1）。观察目标可能在环里已失效（roster 尚未
    /// 刷新），落点用位置匹配、找不到就回 Main
    pub fn cycle(&mut self, delta: isize) {
        let ring = self.ring();
        if ring.len() <= 1 {
            return;
        }
        let cur = ring.iter().position(|t| *t == self.observe).unwrap_or(0);
        let next = (cur as isize + delta).rem_euclid(ring.len() as isize) as usize;
        self.set_observe(ring[next].clone());
    }

    /// 切换观察目标：滚动位置随目标保存 / 恢复（切回时回到原处），
    /// 并按目标类型触发数据拉取（存档 / 任务输出）
    pub fn set_observe(&mut self, target: ObserveTarget) {
        if self.observe == target {
            return;
        }
        // 滚动状态随视图常驻：子 agent 的在 ChatView 里，任务的在这张表里
        //（切走再切回，位置还在）。没有记忆的从贴底开始（ScrollState 默认）
        self.observe = target;
        match &self.observe {
            ObserveTarget::Main => {}
            ObserveTarget::Sub(id) => {
                // 视图先建好（空）——滚动状态要有落点（否则存档到达前的滚动
                // 落空）；存档到达后填内容，实时事件续接
                self.views.entry(id.clone()).or_default();
                // 存档每次进入都重拉（子 agent 存档小，省缓存一致性）
                self.pending_archive = Some(id.clone());
            }
            ObserveTarget::Task(_) => {
                self.task_offset = 0;
                self.set_task_text(String::new());
                self.task_fetched_at = None;
                self.pending_task_fetch = true;
            }
        }
    }

    /// roster 更新（推送 / 拉取到达）：替换快照；观察目标已结束（不在新
    /// 名册）→ 立即回主视图（条上条目同步消失，与「结束立即消失」同拍）
    pub fn apply_roster(&mut self, roster: SessionRoster) {
        let alive = match &self.observe {
            ObserveTarget::Main => true,
            ObserveTarget::Sub(id) => roster.sub_agents.iter().any(|e| &e.id == id),
            ObserveTarget::Task(id) => roster.tasks.iter().any(|e| &e.id == id),
        };
        // 已释放的子 agent 的观察视图不再引用，随推送清掉（防随会话时长累积）
        self.views
            .retain(|id, _| roster.sub_agents.iter().any(|e| &e.id == id));
        if !alive {
            self.set_observe(ObserveTarget::Main);
        }
        self.roster = Some(roster);
    }

    /// 条上是否有运行中的单元（子 agent / 任务各段；Main 的状态看 phase）。
    /// tick 用——有在跑的保持活跃刷新（spinner 动画要帧率）
    pub fn has_running_unit(&self) -> bool {
        self.roster.as_ref().is_some_and(|r| {
            r.sub_agents
                .iter()
                .chain(r.tasks.iter())
                .any(|e| EntityStatus::parse(&e.status).is_running())
        })
    }

    /// 当前观察的单元是否运行中（观察视图的活动指示与任务 tail 续读用）
    pub fn observed_running(&self) -> bool {
        let hit = |list: &[wem_protocol::session::RosterEntry], id: &str| {
            list.iter()
                .any(|e| e.id == id && EntityStatus::parse(&e.status).is_running())
        };
        match (&self.observe, &self.roster) {
            (ObserveTarget::Main, _) | (_, None) => false,
            (ObserveTarget::Sub(id), Some(r)) => hit(&r.sub_agents, id),
            (ObserveTarget::Task(id), Some(r)) => hit(&r.tasks, id),
        }
    }

    /// 当前观察的子 agent 的展示标签（输入框标题提示用）：有名用名字，
    /// 无名回退任务摘要。非子 agent 视图返回 None
    pub fn observed_sub_label(&self) -> Option<String> {
        let ObserveTarget::Sub(id) = &self.observe else {
            return None;
        };
        self.roster
            .as_ref()
            .and_then(|r| r.sub_agents.iter().find(|e| &e.id == id))
            .map(|e| {
                if e.name.is_empty() {
                    e.summary.clone()
                } else {
                    e.name.clone()
                }
            })
    }

    /// Ctrl+X：终止当前观察单元（Main 视图下无对象，忽略）
    pub fn request_stop(&mut self) {
        if matches!(self.observe, ObserveTarget::Sub(_) | ObserveTarget::Task(_)) {
            self.pending_stop = Some(self.observe.clone());
        }
    }

    /// 任务输出内容版本（缓存键；渲染层读它）
    pub fn task_version(&self) -> u64 {
        self.task_version
    }

    /// 任务输出写入（快照替换 / 增量追加共用）
    pub fn set_task_text(&mut self, text: String) {
        self.task_chars = text.chars().count();
        self.task_text = text;
        self.task_version += 1;
    }

    /// 任务输出追加（长跑防无限增长：超限保留尾部——offset 是自任务开始
    /// 的累计读数，与本地截尾无关，照常自洽）。
    /// 字符数按增量维护：任务运行中每秒追加一次，逐次全量 chars().count()
    /// 是 O(n)、越限时还要整个重建 String，长任务下这段开销随输出线性增长
    pub fn append_task_text(&mut self, text: &str) {
        const TASK_TEXT_MAX: usize = 200_000;
        self.task_text.push_str(text);
        self.task_chars += text.chars().count();
        if self.task_chars > TASK_TEXT_MAX {
            let skip = self.task_chars - TASK_TEXT_MAX;
            // 只需往后数 skip 个字符（越限后每次追加的正是这一小段），
            // 不用扫全串
            let cut = self
                .task_text
                .char_indices()
                .nth(skip)
                .map(|(i, _)| i)
                .unwrap_or(self.task_text.len());
            self.task_text.drain(..cut);
            self.task_chars -= skip;
        }
        self.task_version += 1;
    }

    /// 条上点击命中：坐标落在某段内 → 该段的目标
    pub fn hit_test(&self, col: u16, row: u16) -> Option<ObserveTarget> {
        let area = self.bar_area?;
        if row != area.y || col < area.x || col >= area.x.saturating_add(area.width) {
            return None;
        }
        self.bar_segments
            .iter()
            .find(|(_, start, width)| col >= *start && col < start.saturating_add(*width))
            .map(|(t, _, _)| t.clone())
    }
}

impl Default for UnitsState {
    fn default() -> Self {
        Self::new()
    }
}

/// 执行单元状态。内核给的是字符串（子 agent 是 RunState 的 Debug 小写、
/// 任务是 TaskStatus::label()），界面这边解析一次，**词 / 字形 / 是否在跑**都
/// 从它派生——此前同一个状态域有四五份判断（两条各自 starts_with 的 if 链、
/// 两处 == "running"、一处 status_word），内核新增或改名一个状态时只改一处
/// 就会出「条上是 ✓ 而观察视图标题还是英文」
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntityStatus {
    Running,
    WaitingApproval,
    Idle,
    Hibernated,
    Completed,
    Failed,
    Cancelled,
    Unknown,
}

impl EntityStatus {
    pub fn parse(status: &str) -> Self {
        if status == "running" {
            Self::Running
        } else if status == "waitingapproval" {
            Self::WaitingApproval
        } else if status == "idle" {
            Self::Idle
        } else if status == "hibernated" {
            Self::Hibernated
        } else if status == "settled" || status == "completed" || status.starts_with("done") {
            Self::Completed
        } else if status == "error" || status.starts_with("failed") {
            Self::Failed
        } else if status == "cancelled" {
            Self::Cancelled
        } else {
            Self::Unknown
        }
    }

    pub fn is_running(self) -> bool {
        matches!(self, Self::Running)
    }
}

// ─── App 扩展：异步操作（tick 消费）────────────────────────────

use crate::app::{App, ChatEntry};

impl App {
    /// 初始拉取 roster（启动一次；此后由 daemon 推送维护）
    pub async fn fetch_initial_roster(&mut self) {
        match self
            .agent
            .client
            .session_roster(&self.agent.session_id)
            .await
        {
            Ok(roster) => self.units.apply_roster(roster),
            Err(e) => {
                self.main.chat.push_entry(ChatEntry::Error {
                    text: format!("获取执行单元名单失败: {e}"),
                });
            }
        }
    }

    /// 拉观察中子 agent 的存档（重建为对话条目进视图）。结果只在观察
    /// 目标仍是它时落地（用户切换过快时丢弃过期结果）；实时事件在后续
    /// 续接——set_entries 不动 streaming，正在流的那条不丢
    pub async fn fetch_agent_archive(&mut self, agent_id: String) {
        let messages = match self.agent.client.agent_log(&agent_id, 200).await {
            Ok(m) => m,
            Err(e) => {
                // 失败不覆盖已有内容（此前 unwrap_or_default 把视图清成
                // 「（暂无输出）」——一次瞬时失败看起来像子 agent 什么都没干）
                if matches!(&self.units.observe, ObserveTarget::Sub(id) if *id == agent_id)
                    && let Some(view) = self.units.views.get_mut(&agent_id)
                {
                    view.chat.push_entry(ChatEntry::SystemInfo {
                        text: format!("存档读取失败：{e}（重进视图可重试）"),
                    });
                }
                return;
            }
        };
        if matches!(&self.units.observe, ObserveTarget::Sub(id) if *id == agent_id) {
            let entries = crate::app::session_ops::rebuild_entries(&messages);
            let view = self.units.views.entry(agent_id).or_default();
            view.chat.set_entries(entries);
        }
    }

    /// 拉观察中任务的输出（tail 式增量；结果同样校验观察目标）：
    /// 首拉从头（offset None），之后带已读偏移只拿增量——不每秒全量重拉
    pub async fn fetch_task_output(&mut self) {
        let ObserveTarget::Task(id) = &self.units.observe else {
            return;
        };
        let id = id.clone();
        let offset = (self.units.task_offset > 0).then_some(self.units.task_offset);
        match self
            .agent
            .client
            .task_output(&self.agent.session_id, &id, offset)
            .await
        {
            Ok(text) => {
                if matches!(&self.units.observe, ObserveTarget::Task(t) if *t == id) {
                    self.units.task_offset += text.chars().count();
                    self.units.append_task_text(&text);
                    self.units.task_fetched_at = Some(Instant::now());
                }
            }
            Err(e) => {
                if matches!(&self.units.observe, ObserveTarget::Task(t) if *t == id) {
                    self.units.set_task_text(format!("（读取输出失败：{e}）"));
                    self.units.task_fetched_at = Some(Instant::now());
                }
            }
        }
    }

    /// tick：观察中的任务运行中且距上次拉取 ≥1s → 触发续读（tail 跟随）
    pub fn maybe_refresh_task_view(&mut self) {
        if !matches!(self.units.observe, ObserveTarget::Task(_))
            || !self.units.observed_running()
            || self.units.pending_task_fetch
        {
            return;
        }
        let due = self
            .units
            .task_fetched_at
            .map(|t| t.elapsed() >= Duration::from_secs(1))
            .unwrap_or(true);
        if due {
            self.units.pending_task_fetch = true;
        }
    }

    /// 终止当前观察单元（Ctrl+X 的 tick 消费；与模型侧同一停止入口）
    pub async fn apply_pending_stop(&mut self) {
        let Some(target) = self.units.pending_stop.take() else {
            return;
        };
        let sid = self.agent.session_id.clone();
        match target {
            ObserveTarget::Sub(agent_id) => {
                if let Err(e) = self.agent.client.cancel_agent(&sid, &agent_id).await {
                    self.main.chat.push_entry(ChatEntry::Error {
                        text: format!("取消子 agent 失败: {e}"),
                    });
                }
            }
            ObserveTarget::Task(task_id) => {
                match self.agent.client.terminate_task(&sid, &task_id).await {
                    Ok(true) => self.main.chat.push_entry(ChatEntry::SystemInfo {
                        text: format!("已终止任务 {task_id}"),
                    }),
                    Ok(false) => self.main.chat.push_entry(ChatEntry::SystemInfo {
                        text: format!("任务 {task_id} 已结束"),
                    }),
                    Err(e) => self.main.chat.push_entry(ChatEntry::Error {
                        text: format!("终止任务失败：{e}"),
                    }),
                }
            }
            ObserveTarget::Main => {}
        }
    }
}

// ─── 测试 ─────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use wem_protocol::session::RosterEntry;

    fn entry(id: &str, status: &str) -> RosterEntry {
        RosterEntry {
            id: id.into(),
            agent_id: Some(id.into()),
            name: String::new(),
            summary: format!("任务 {id}"),
            status: status.into(),
        }
    }

    /// 任务输出缓存键：内容一变键就变（缓存据此重建）。此前是手写的 dirty
    /// 布尔——漏置一次就永远显示旧内容，这类「手写失效」正是抽 VisualCache
    /// 要消掉的东西
    #[test]
    fn task_cache_key_follows_content_version() {
        use crate::app::visual_cache::{VisualCache, VisualKey};
        let mut u = UnitsState::new();
        let v0 = u.task_version();
        u.set_task_text("abc".into());
        assert_ne!(u.task_version(), v0, "覆盖写入推进版本");
        u.append_task_text("more");
        let v1 = u.task_version();

        let key = VisualKey::plain(80, v1, "fresh");
        u.task_cache = VisualCache::default();
        u.task_cache.set(key.clone(), vec![], vec![]);
        assert!(u.task_cache.matches(&key), "同版本命中");
        u.append_task_text("!");
        assert_ne!(u.task_version(), v1, "追加推进版本");
        // 用「当前版本的新键」问缓存：内容变了就不该再命中
        let fresh = VisualKey::plain(80, u.task_version(), "fresh");
        assert!(!u.task_cache.matches(&fresh), "内容变了缓存必须失效");
        // 宽度变同样失效
        assert!(
            !u.task_cache
                .matches(&VisualKey::plain(60, u.task_version(), "fresh"))
        );
    }

    /// 任务输出越限保留尾部，且字符计数与文本始终一致（计数是增量维护的，
    /// 一旦漂移，截尾就会多切或漏切）
    #[test]
    fn task_text_trim_keeps_tail_and_count_in_sync() {
        let mut u = UnitsState::new();
        let chunk = "行".repeat(250_000); // 单块就超上限（上限 20 万字符）
        u.append_task_text(&chunk);
        assert_eq!(u.task_text.chars().count(), 200_000);
        assert_eq!(u.task_chars, 200_000);
        // 再追加：仍保留尾部，且是刚写进去的内容
        u.append_task_text("尾巴");
        assert_eq!(u.task_text.chars().count(), 200_000);
        assert_eq!(u.task_chars, u.task_text.chars().count());
        assert!(u.task_text.ends_with("尾巴"));
        // 覆盖写入同样同步计数
        u.set_task_text("短文".into());
        assert_eq!(u.task_chars, 2);
    }

    fn roster_with(subs: &[&str], tasks: &[&str]) -> SessionRoster {
        SessionRoster {
            main_agent: entry("main", "idle"),
            sub_agents: subs.iter().map(|id| entry(id, "running")).collect(),
            tasks: tasks.iter().map(|id| entry(id, "running")).collect(),
        }
    }

    /// 环序：Main → 子 agent → 任务 → 回 Main（Ctrl+← 反向同理）
    #[test]
    fn cycle_ring_order() {
        let mut u = UnitsState::new();
        u.apply_roster(roster_with(&["s1", "s2"], &["t1"]));
        assert_eq!(u.observe, ObserveTarget::Main);
        u.cycle(1);
        assert_eq!(u.observe, ObserveTarget::Sub("s1".into()));
        u.cycle(1);
        assert_eq!(u.observe, ObserveTarget::Sub("s2".into()));
        u.cycle(1);
        assert_eq!(u.observe, ObserveTarget::Task("t1".into()));
        u.cycle(1);
        assert_eq!(u.observe, ObserveTarget::Main, "环形回到主视图");
        u.cycle(-1);
        assert_eq!(
            u.observe,
            ObserveTarget::Task("t1".into()),
            "反向从主视图到最后一项"
        );
    }

    /// 只有 Main 时切换是空操作
    #[test]
    fn cycle_single_target_noop() {
        let mut u = UnitsState::new();
        u.apply_roster(roster_with(&[], &[]));
        u.cycle(1);
        assert_eq!(u.observe, ObserveTarget::Main);
    }

    /// 观察目标结束（不在新名册）→ 立即回主视图；缓冲随推送清理
    #[test]
    fn apply_roster_drops_dead_observation() {
        let mut u = UnitsState::new();
        u.apply_roster(roster_with(&["s1"], &[]));
        u.set_observe(ObserveTarget::Sub("s1".into()));
        u.views.insert("s1".into(), crate::app::ChatView::new());
        // s1 结束：新名册里没有它
        u.apply_roster(roster_with(&[], &[]));
        assert_eq!(u.observe, ObserveTarget::Main);
        assert!(u.views.is_empty(), "结束的子 agent 观察视图被清理");
    }

    /// 进入子 agent / 任务视图触发对应拉取；切回主视图滚动归零
    #[test]
    fn set_observe_triggers_fetch() {
        let mut u = UnitsState::new();
        u.set_observe(ObserveTarget::Sub("s9".into()));
        assert_eq!(u.pending_archive.as_deref(), Some("s9"));
        u.set_observe(ObserveTarget::Task("t9".into()));
        assert!(u.pending_task_fetch);
        u.set_observe(ObserveTarget::Main);
        assert!(u.task_scrolls.is_empty(), "没滚过的任务不留状态");
    }

    /// 任务视图滚动随切换保存 / 恢复（子 agent 视图的滚动由视图自己的
    /// ScrollState 承担，不在此测）
    #[test]
    fn task_scroll_roundtrip() {
        let mut u = UnitsState::new();
        u.apply_roster(roster_with(&[], &["t1", "t2"]));
        u.set_observe(ObserveTarget::Task("t1".into()));
        u.task_scrolls.entry("t1".into()).or_default().offset = 7;
        u.set_observe(ObserveTarget::Task("t2".into()));
        assert!(
            !u.task_scrolls.contains_key("t2"),
            "新任务没有滚动状态 → 渲染时按默认贴底开始"
        );
        u.task_scrolls.entry("t2".into()).or_default().offset = 3;
        u.set_observe(ObserveTarget::Task("t1".into()));
        assert_eq!(
            u.task_scrolls.get("t1").map(|s| s.offset),
            Some(7),
            "切回恢复原滚动位置"
        );
        // 主视图用的是 App.main.scroll，与任务视图互不影响
        u.set_observe(ObserveTarget::Main);
        assert_eq!(u.task_scrolls.get("t2").map(|s| s.offset), Some(3));
    }

    /// 条命中：落在段内 → 目标；行不对/段外 → None
    #[test]
    fn bar_hit_test() {
        let mut u = UnitsState::new();
        u.bar_area = Some(Rect {
            x: 0,
            y: 10,
            width: 80,
            height: 1,
        });
        u.bar_segments = vec![
            (ObserveTarget::Main, 1, 10),
            (ObserveTarget::Sub("s1".into()), 12, 8),
        ];
        assert_eq!(u.hit_test(3, 10), Some(ObserveTarget::Main));
        assert_eq!(u.hit_test(15, 10), Some(ObserveTarget::Sub("s1".into())));
        assert_eq!(u.hit_test(11, 10), None, "段间空隙不算命中");
        assert_eq!(u.hit_test(3, 9), None, "行不匹配");
    }

    /// Ctrl+X：观察子 agent / 任务可终止；主视图无对象
    #[test]
    fn request_stop_only_for_observed_unit() {
        let mut u = UnitsState::new();
        u.request_stop();
        assert!(u.pending_stop.is_none(), "主视图下无终止对象");
        u.set_observe(ObserveTarget::Task("t1".into()));
        u.request_stop();
        assert_eq!(u.pending_stop, Some(ObserveTarget::Task("t1".into())));
    }
}
