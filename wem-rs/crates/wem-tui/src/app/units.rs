//! UnitsState — 执行单元条与观察视图状态
//!
//! 会话名下的执行单元（主 agent / 子 agent / 后台任务）常驻输入框上方一条；
//! Alt+←/→ 在环内切换观察视图（主区显示对应单元的流）。取代旧的 /agents
//! 浮层（模态、专门去看）。集合由 daemon 的 roster 推送维护，子 agent 的
//! 实时细节走事件流缓冲。

use std::collections::HashMap;
use std::time::{Duration, Instant};

use ratatui::layout::Rect;

use wem_protocol::session::{SessionRoster, TaskOutputResult};

use super::{ChatView, ScrollState};

/// 观察目标：主视图（聊天）/ 某个子 agent / 某个后台任务
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ObserveTarget {
    Main,
    Sub(String),
    Task(String),
}

/// 单元条是否展示该状态的行——环序与渲染共用的唯一可见性判据。
/// 两处各写一份字符串比较，改规则时必然漂移（切得到看不见的单元）
pub(crate) fn unit_shown(status: &str) -> bool {
    status != "hibernated"
}

/// 单个子 agent 的用量（header 芯片数据源）：上下文占用 + 累计 token 与
/// 缓存命中。都来自这个 agent 自己的 Usage 事件——不拿主 agent 的数冒充
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SubUsage {
    pub context_used: u32,
    pub context_max: u32,
    /// 累计输入 token（Usage 事件可累加，与主视图 env 同口径）
    pub total_input_tokens: u64,
    /// 累计命中缓存的输入 token
    pub total_cached_input_tokens: u64,
}

impl SubUsage {
    /// 占用百分比（算式与主视图同一个，缺窗口时回 None）
    pub fn context_percent(&self) -> Option<u32> {
        crate::app::env::context_percent(self.context_used, self.context_max)
    }

    /// 缓存命中率（与主视图同一个算式；无观测回 None 不显示）
    pub fn cache_hit_percent(&self) -> Option<u32> {
        crate::app::env::cache_hit_percent(self.total_input_tokens, self.total_cached_input_tokens)
    }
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
    /// 各子 agent 的用量（agent_id → 最近一条 Usage 事件）。观察子 agent
    /// 时 header 的 ctx% 读这里：没有这条记录就不显示，不用主 agent 的顶替
    pub usage: HashMap<String, SubUsage>,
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

    // ─── 渲染回写（鼠标点击命中）────────────────────────────
    /// 条的区域（一或两行：agents / 任务）
    pub bar_area: Option<Rect>,
    /// 条上各段（目标 → 行 y、起 x、宽；点击命中用）
    pub bar_segments: Vec<(ObserveTarget, u16, u16, u16)>,
}

impl UnitsState {
    pub fn new() -> Self {
        Self {
            roster: None,
            observe: ObserveTarget::Main,
            views: HashMap::new(),
            usage: HashMap::new(),
            task_scrolls: HashMap::new(),
            task_text: String::new(),
            task_chars: 0,
            task_offset: 0,
            task_cache: crate::app::visual_cache::VisualCache::default(),
            task_version: 0,
            task_fetched_at: None,
            bar_area: None,
            bar_segments: Vec::new(),
        }
    }

    /// 执行单元环：Main + 子 agent + 任务（Alt+←/→ 的循环顺序）
    /// 只收录单元条上可见的成员（unit_shown 同一判据）：切到看不见的单元，
    /// 条上无高亮、视图近乎空，用户看到的就是「切换不灵」
    pub fn ring(&self) -> Vec<ObserveTarget> {
        let mut ring = vec![ObserveTarget::Main];
        if let Some(roster) = &self.roster {
            ring.extend(
                roster
                    .sub_agents
                    .iter()
                    .filter(|e| unit_shown(&e.status))
                    .map(|e| ObserveTarget::Sub(e.id.clone())),
            );
            // 第二行只显示当前选中单元的后台任务——环也只收录这些（可见性
            // 与渲染同一判据：环里切得到、条上看得见）
            let scope = self.scope_agent_id();
            ring.extend(
                roster
                    .tasks
                    .iter()
                    .filter(|e| e.agent_id.as_deref() == scope.as_deref())
                    .map(|e| ObserveTarget::Task(e.id.clone())),
            );
        }
        ring
    }

    /// 当前选中单元的归属 agent id：主视图 → 主行 id；子 agent 视图 → 它
    /// 自己；任务视图 → 该任务的 owner。第二行的任务列表与环都按它过滤
    pub fn scope_agent_id(&self) -> Option<String> {
        let roster = self.roster.as_ref()?;
        match &self.observe {
            ObserveTarget::Main => Some(roster.main_agent.id.clone()),
            ObserveTarget::Sub(id) => Some(id.clone()),
            ObserveTarget::Task(id) => roster
                .tasks
                .iter()
                .find(|t| &t.id == id)
                .and_then(|t| t.agent_id.clone()),
        }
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

    /// 切换观察目标：滚动位置随目标保存 / 恢复（切回时回到原处）。
    /// 数据拉取由 App 的命令入口触发，UnitsState 不持有请求标记。
    pub fn set_observe(&mut self, target: ObserveTarget) -> bool {
        if self.observe == target {
            return false;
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
            }
            ObserveTarget::Task(_) => {
                self.task_offset = 0;
                self.set_task_text(String::new());
                self.task_fetched_at = None;
            }
        }
        true
    }

    /// roster 更新（推送 / 拉取到达）：替换快照；观察目标已结束（不在新
    /// 名册）→ 立即回主视图（条上条目同步消失，与「结束立即消失」同拍）
    pub fn apply_roster(&mut self, roster: SessionRoster) {
        let alive = match &self.observe {
            ObserveTarget::Main => true,
            ObserveTarget::Sub(id) => roster.sub_agents.iter().any(|e| &e.id == id),
            ObserveTarget::Task(id) => roster.tasks.iter().any(|e| &e.id == id),
        };
        // 已释放单元的残留随推送清掉（防随会话时长累积）：子 agent 的观察视图与
        // 任务的滚动状态同口径——两者都按 id 建表，只清一半会让另一半无界增长
        self.views
            .retain(|id, _| roster.sub_agents.iter().any(|e| &e.id == id));
        // 用量的生命周期同观察视图：成员释放后再留着就是无界增长
        self.usage
            .retain(|id, _| roster.sub_agents.iter().any(|e| &e.id == id));
        self.task_scrolls
            .retain(|id, _| roster.tasks.iter().any(|e| &e.id == id));
        if !alive {
            self.set_observe(ObserveTarget::Main);
        }
        self.roster = Some(roster);
    }

    /// 子 agent 的展示标签：有名用名字，无名用短 id。单元条、header 观察
    /// 芯片、切模型回执共用一套口径（此前各处各写一遍「取前 8 个字符」）
    pub fn agent_label(&self, agent_id: &str) -> String {
        self.roster
            .as_ref()
            .and_then(|r| r.sub_agents.iter().find(|e| e.id == agent_id))
            .map(|e| e.name.clone())
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| agent_id.chars().take(8).collect())
    }

    /// 当前观察的子 agent 行（roster 快照里的它）：header 的 model 芯片与
    /// 模型选择浮层的「当前项」标记都读它。主视图 / 任务视图 / 尚未拿到
    /// 名册时是 None
    pub fn observed_sub_entry(&self) -> Option<&wem_protocol::session::RosterEntry> {
        let ObserveTarget::Sub(id) = &self.observe else {
            return None;
        };
        self.roster
            .as_ref()
            .and_then(|r| r.sub_agents.iter().find(|e| &e.id == id))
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
        if row < area.y
            || row >= area.y.saturating_add(area.height)
            || col < area.x
            || col >= area.x.saturating_add(area.width)
        {
            return None;
        }
        self.bar_segments
            .iter()
            .find(|(_, seg_row, start, width)| {
                *seg_row == row && col >= *start && col < start.saturating_add(*width)
            })
            .map(|(t, _, _, _)| t.clone())
    }
}

impl Default for UnitsState {
    fn default() -> Self {
        Self::new()
    }
}

/// 执行单元状态。内核给的是字符串（子 agent 是 AgentRunState 的 Debug 小写、
/// 任务是 TaskStatus::label()），界面这边解析一次，**词 / 字形 / 是否在跑**都
/// 从它派生——此前同一个状态域有四五份判断（两条各自 starts_with 的 if 链、
/// 两处 == "running"、一处 status_word），内核新增或改名一个状态时只改一处
/// 就会出「条上是 ✓ 而观察视图标题还是英文」
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntityStatus {
    Running,
    /// 取消/释放在途（内核发 cancelling / releasing）：仍是活动态，
    /// 不能落到 Unknown 变成灰点让进度看着卡死
    Cancelling,
    WaitingForUser,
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
        } else if status == "cancelling" || status == "releasing" {
            Self::Cancelling
        } else if status == "waiting_for_user" {
            Self::WaitingForUser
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
        matches!(self, Self::Running | Self::Cancelling)
    }
}

// ─── App 扩展：非阻塞观察请求 ───────────────────────────────

use crate::app::async_ops::{BackendCommand, StopResult};
use crate::app::{App, ChatEntry};

impl App {
    /// 当前视角的模型（一屏一身份的「数据面」）：观察子 agent 时是它自己
    /// roster 行上的模型（内核已按 resolve_window 收敛成真实模型名），主视图
    /// 与任务视图是会话模型——任务不跑模型，环境口径跟主视图一致。
    /// 子 agent 行的模型还没到（空）时回 None：不拿主 agent 的顶替
    pub(crate) fn viewpoint_model(&self) -> Option<String> {
        match &self.units.observe {
            ObserveTarget::Sub(_) => self
                .units
                .observed_sub_entry()
                .map(|entry| entry.model.clone())
                .filter(|model| !model.is_empty()),
            _ => Some(self.env.model.clone()),
        }
    }

    pub(crate) fn request_observe(&mut self, target: ObserveTarget) {
        if self.units.set_observe(target) {
            self.needs_redraw = true;
            self.request_observe_data();
        }
    }

    pub(crate) fn cycle_observe(&mut self, delta: isize) {
        self.units.cycle(delta);
        self.request_observe_data();
        self.needs_redraw = true;
    }

    fn request_observe_data(&mut self) {
        match self.units.observe.clone() {
            ObserveTarget::Main => {}
            ObserveTarget::Sub(agent_id) => self.request_agent_archive(agent_id),
            ObserveTarget::Task(_) => self.request_task_output(),
        }
    }

    pub(crate) fn request_agent_archive(&mut self, agent_id: String) {
        let session_id = self.agent.session_id.clone();
        let _ = self.request_backend(BackendCommand::AgentArchive {
            session_id,
            agent_id,
        });
    }

    pub(crate) fn request_task_output(&mut self) {
        let ObserveTarget::Task(task_id) = &self.units.observe else {
            return;
        };
        let task_id = task_id.clone();
        let session_id = self.agent.session_id.clone();
        let offset = (self.units.task_offset > 0).then_some(self.units.task_offset);
        let _ = self.request_backend(BackendCommand::TaskOutput {
            session_id,
            task_id,
            offset,
        });
    }

    /// 结果只在观察目标仍是该子 agent 时落地；live 事件随后续接。
    pub(crate) fn apply_agent_archive(
        &mut self,
        agent_id: String,
        result: Result<wem_protocol::session::AgentHistoryPage, String>,
    ) {
        let page = match result {
            Ok(page) => page,
            Err(e) => {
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
            let messages = page
                .entries
                .into_iter()
                .filter_map(|entry| match entry {
                    wem_protocol::session::AgentHistoryEntry::Message { message, .. } => {
                        Some(message)
                    }
                    _ => None,
                })
                .collect::<Vec<_>>();
            let entries = crate::app::session_ops::rebuild_entries(&messages);
            let view = self.units.views.entry(agent_id).or_default();
            if view.chat.entries.is_empty() {
                view.chat.set_entries(entries);
            }
            // 视图已有内容就不覆盖：子 agent 的每个事件从第一个起就在进视图
            //（不管有没有人在观察），切进来时存档只是给「从未见过」的视图补底。
            // 覆盖会把流式缓冲与进行中的工具卡抹掉，内容倒退到落库水位——
            // 用户看到的就是闪一下、回到旧内容
        }
    }

    pub(crate) fn apply_task_output(
        &mut self,
        task_id: String,
        result: Result<TaskOutputResult, String>,
    ) {
        if !matches!(&self.units.observe, ObserveTarget::Task(id) if *id == task_id) {
            return;
        }
        match result {
            Ok(result) if result.has_output => {
                let text = result.output;
                self.units.task_offset += text.chars().count();
                self.units.append_task_text(&text);
            }
            Ok(_) => {}
            Err(e) => {
                self.units.set_task_text(format!("（读取输出失败：{e}）"));
            }
        }
        self.units.task_fetched_at = Some(Instant::now());
    }

    /// 观察中的任务运行中且距上次回填 ≥1s 时再拉一次；single-flight 防止
    /// 慢请求期间每帧叠加。
    pub(crate) fn maybe_refresh_task_view(&mut self) {
        if !matches!(self.units.observe, ObserveTarget::Task(_)) || !self.units.observed_running() {
            return;
        }
        let due = self
            .units
            .task_fetched_at
            .map(|t| t.elapsed() >= Duration::from_secs(1))
            .unwrap_or(true);
        if due {
            self.request_task_output();
        }
    }

    pub(crate) fn request_stop(&mut self) {
        let target = self.units.observe.clone();
        if !matches!(target, ObserveTarget::Sub(_) | ObserveTarget::Task(_)) {
            return;
        }
        let session_id = self.agent.session_id.clone();
        let _ = self.request_backend(BackendCommand::StopObserved { session_id, target });
    }

    pub(crate) fn apply_stop_result(
        &mut self,
        target: ObserveTarget,
        result: Result<StopResult, String>,
    ) {
        match (target, result) {
            (_, Err(e)) => self.main.chat.push_entry(ChatEntry::Error {
                text: format!("终止执行单元失败: {e}"),
            }),
            (ObserveTarget::Sub(_), Ok(StopResult::SubAgentCancelled)) => {
                self.main.chat.push_entry(ChatEntry::SystemInfo {
                    text: "已取消子 agent".into(),
                });
            }
            (ObserveTarget::Task(task_id), Ok(StopResult::TaskStopped(true))) => {
                self.main.chat.push_entry(ChatEntry::SystemInfo {
                    text: format!("已终止任务 {task_id}"),
                });
            }
            (ObserveTarget::Task(task_id), Ok(StopResult::TaskStopped(false))) => {
                self.main.chat.push_entry(ChatEntry::SystemInfo {
                    text: format!("任务 {task_id} 已结束"),
                });
            }
            _ => {}
        }
    }
}

// ─── 测试 ─────────────────────────────────────────────────────

#[cfg(test)]
mod tests {
    use super::*;
    use wem_protocol::session::RosterEntry;

    #[tokio::test]
    async fn empty_task_output_does_not_advance_offset() {
        let mut app = crate::test_support::test_app().await;
        app.units.set_observe(ObserveTarget::Task("t1".into()));

        app.apply_task_output(
            "t1".into(),
            Ok(TaskOutputResult {
                output: String::new(),
                has_output: false,
            }),
        );
        assert_eq!(app.units.task_text, "");
        assert_eq!(app.units.task_offset, 0);

        app.apply_task_output(
            "t1".into(),
            Ok(TaskOutputResult {
                output: "ready".into(),
                has_output: true,
            }),
        );
        assert_eq!(app.units.task_text, "ready");
        assert_eq!(app.units.task_offset, 5);
    }

    fn entry(id: &str, status: &str) -> RosterEntry {
        RosterEntry {
            id: id.into(),
            agent_id: Some(id.into()),
            name: String::new(),
            summary: format!("任务 {id}"),
            status: status.into(),
            model: "test".into(),
            running_tasks: 0,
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
            // 夹具任务归属主 agent：主视图（默认观察）下第二行能看见它们
            tasks: tasks
                .iter()
                .map(|id| {
                    let mut task = entry(id, "running");
                    task.agent_id = Some("main".into());
                    task
                })
                .collect(),
        }
    }

    /// 环序按「选中单元的归属」过滤：主视图的环含主 agent 的任务；子 agent
    /// 视图的环只含它自己的任务（从它的任务再一路回到 Main）
    #[test]
    fn cycle_ring_order() {
        let mut u = UnitsState::new();
        // 名册：两个子 agent；tm 归主 agent、ts 归 s2
        let mut roster = roster_with(&["s1", "s2"], &["tm"]);
        let mut ts = entry("ts", "running");
        ts.agent_id = Some("s2".into());
        roster.tasks.push(ts);
        u.apply_roster(roster);
        assert_eq!(u.observe, ObserveTarget::Main);
        // 主视图：Main → s1 → s2 → s2 的任务 ts → Main
        u.cycle(1);
        assert_eq!(u.observe, ObserveTarget::Sub("s1".into()));
        u.cycle(1);
        assert_eq!(u.observe, ObserveTarget::Sub("s2".into()));
        u.cycle(1);
        assert_eq!(
            u.observe,
            ObserveTarget::Task("ts".into()),
            "s2 的环含它自己的任务"
        );
        u.cycle(1);
        assert_eq!(u.observe, ObserveTarget::Main, "环形回到主视图");
        // 主视图反向：环尾是主 agent 的任务 tm（别的 agent 的任务不在这个环里）
        u.cycle(-1);
        assert_eq!(
            u.observe,
            ObserveTarget::Task("tm".into()),
            "反向从主视图到本归属的最后一个任务"
        );
        // 子 agent 视图（s1 无任务）：环 = Main + 子 agent，切不到别人的任务
        u.set_observe(ObserveTarget::Sub("s1".into()));
        u.cycle(1);
        assert_eq!(
            u.observe,
            ObserveTarget::Sub("s2".into()),
            "s1 的环里没有任务，直接到下个子 agent"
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
        u.usage.insert(
            "s1".into(),
            SubUsage {
                context_used: 1,
                context_max: 2,
                ..Default::default()
            },
        );
        // s1 结束：新名册里没有它
        u.apply_roster(roster_with(&[], &[]));
        assert_eq!(u.observe, ObserveTarget::Main);
        assert!(u.views.is_empty(), "结束的子 agent 观察视图被清理");
        assert!(u.usage.is_empty(), "用量表同样按名册清理，不无界增长");
    }

    /// 观察切换只改视图事实；拉取命令由 App 的 request_observe 提交。
    #[test]
    fn set_observe_reports_target_change() {
        let mut u = UnitsState::new();
        assert!(u.set_observe(ObserveTarget::Sub("s9".into())));
        assert!(u.views.contains_key("s9"));
        assert!(!u.set_observe(ObserveTarget::Sub("s9".into())));
        assert!(u.set_observe(ObserveTarget::Task("t9".into())));
        u.set_observe(ObserveTarget::Main);
        assert!(u.task_scrolls.is_empty(), "没滚过的任务不留状态");
    }

    /// 观察子 agent 时 /model 作用于它（命令带 agent_id），主视图与任务视图
    /// 作用于主 agent（任务不跑模型）
    #[tokio::test]
    async fn model_command_targets_the_observed_agent() {
        let mut app = crate::test_support::test_app().await;
        app.units.apply_roster(roster_with(&["s1"], &["t1"]));

        app.units.set_observe(ObserveTarget::Sub("s1".into()));
        app.request_session_model("m2".into());
        assert!(
            matches!(
                app.drain_backend_commands().pop().map(|c| c.command),
                Some(BackendCommand::SetModel { agent_id: Some(id), model, .. })
                    if id == "s1" && model == "m2"
            ),
            "观察子 agent 时应切它自己的模型"
        );

        app.units.set_observe(ObserveTarget::Main);
        app.request_session_model("m3".into());
        assert!(
            matches!(
                app.drain_backend_commands().pop().map(|c| c.command),
                Some(BackendCommand::SetModel { agent_id: None, model, .. }) if model == "m3"
            ),
            "主视图切主 agent"
        );
    }

    /// 存档只补空视图：子 agent 的事件从第一个起就在进视图（不管有没有人
    /// 观察），切进正在跑的 agent 时存档若整表覆盖，会把流式现场抹掉、
    /// 内容倒退到落库水位——用户看到的就是闪一下回到旧内容
    #[tokio::test]
    async fn archive_fills_empty_view_only() {
        let mut app = crate::test_support::test_app().await;
        app.units.apply_roster(roster_with(&["s1", "s2"], &[]));

        // 视图已有 live 内容 → 存档不覆盖
        app.units.set_observe(ObserveTarget::Sub("s1".into()));
        app.units
            .views
            .entry("s1".into())
            .or_default()
            .chat
            .push_entry(ChatEntry::UserMessage {
                text: "live".into(),
            });
        app.apply_agent_archive("s1".into(), Ok(archive_page("archive")));
        let view = app.units.views.get("s1").unwrap();
        assert!(
            matches!(&view.chat.entries[0], ChatEntry::UserMessage { text } if text == "live"),
            "live 视图不被存档覆盖"
        );

        // 空视图（从未收到过事件的 agent）→ 存档补底
        app.units.set_observe(ObserveTarget::Sub("s2".into()));
        app.apply_agent_archive("s2".into(), Ok(archive_page("archive")));
        let view = app.units.views.get("s2").unwrap();
        assert_eq!(view.chat.entries.len(), 1, "空视图由存档填充");
    }

    fn archive_page(text: &str) -> wem_protocol::session::AgentHistoryPage {
        wem_protocol::session::AgentHistoryPage {
            entries: vec![wem_protocol::session::AgentHistoryEntry::Message {
                seq: 1,
                message: wem_protocol::message::Message::user(text),
            }],
            next_cursor: None,
        }
    }

    /// 任务视图只读：任务不是可对话实体，键不进输入区（否则消息会静默发给
    /// 主 agent，看着像发给了这个任务）
    #[tokio::test]
    async fn task_view_input_is_read_only() {
        use ratatui::crossterm::event::{KeyCode, KeyEvent};

        let mut app = crate::test_support::test_app().await;
        app.units.apply_roster(roster_with(&["s1"], &["t1"]));
        app.units.set_observe(ObserveTarget::Task("t1".into()));
        assert!(!app.input_editable(), "任务视图不可编辑");

        app.handle_key(KeyEvent::from(KeyCode::Char('x')));
        assert!(app.input.text.is_empty(), "字符不进输入区");
        app.handle_key(KeyEvent::from(KeyCode::Enter));
        assert!(
            app.drain_backend_commands().is_empty(),
            "回车不应提交任何消息"
        );

        // 回到子 agent 视图又能打字（输入发给他）
        app.units.set_observe(ObserveTarget::Sub("s1".into()));
        assert!(app.input_editable());
        app.handle_key(KeyEvent::from(KeyCode::Char('x')));
        assert_eq!(app.input.text, "x");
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

    /// 任务结束（不在新名册）→ 它的滚动状态随推送清掉，与子 agent 的观察视图
    /// 同口径。此前只清 views，task_scrolls 随任务数无界累积
    #[test]
    fn apply_roster_prunes_dead_task_scrolls() {
        let mut u = UnitsState::new();
        u.apply_roster(roster_with(&[], &["t1", "t2"]));
        u.set_observe(ObserveTarget::Task("t1".into()));
        u.task_scrolls.entry("t1".into()).or_default().offset = 5;
        u.task_scrolls.entry("t2".into()).or_default().offset = 9;

        // t1 结束，t2 还活着
        u.apply_roster(roster_with(&[], &["t2"]));
        assert!(
            !u.task_scrolls.contains_key("t1"),
            "结束任务的滚动状态应被清理"
        );
        assert_eq!(
            u.task_scrolls.get("t2").map(|s| s.offset),
            Some(9),
            "活着的任务保留原滚动位置"
        );
        assert_eq!(
            u.observe,
            ObserveTarget::Main,
            "观察中的任务结束 → 回主视图"
        );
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
            (ObserveTarget::Main, 10, 1, 10),
            (ObserveTarget::Sub("s1".into()), 10, 12, 8),
        ];
        assert_eq!(u.hit_test(3, 10), Some(ObserveTarget::Main));
        assert_eq!(u.hit_test(15, 10), Some(ObserveTarget::Sub("s1".into())));
        assert_eq!(u.hit_test(11, 10), None, "段间空隙不算命中");
        assert_eq!(u.hit_test(3, 9), None, "行不匹配");
    }
}
