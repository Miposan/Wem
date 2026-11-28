//! stall — 运行状态的「为何在等」
//!
//! 长跑时输入框标题只有「● working · 47s」：用户唯一想知道的是「卡没卡、
//! 卡在哪」，而这些答案本来就在手边——压缩状态、名册里的并行单元与后台
//! 任务、当前视图的工具卡。这里把它们归拢成一句短因：判据只有这一处，
//! 渲染只负责拼进标题。
//!
//! 只在静默够久时才说话。正常节奏下每隔几秒就有增量，逐帧解释等于噪音。

use std::time::{Duration, Instant};

use wem_protocol::wire::agent::context::CompactStatus;

use crate::app::App;
use crate::app::units::EntityStatus;

/// 静默多久才解释。30 秒是一次模型请求的常见往返长度——比它短，用户还
/// 不会有「卡住了」的感觉
pub(crate) const STALL_AFTER: Duration = Duration::from_secs(30);

impl App {
    /// 打点：有进展了。事件入口（主 agent / 子 agent / 名册推送）与「用户把
    /// 控制权交回 agent」的动作（提交、审批回执、答完提问）各调一次。
    /// tick 不打点——这个时刻是「静默了多久」的起点，逐帧刷新就永远到不了
    /// 阈值，解释永不出现
    pub(crate) fn touch_activity(&mut self) {
        self.last_activity = Instant::now();
    }

    /// 运行中「为何在等」：忙且静默超过 STALL_AFTER 才给原因，否则 None。
    ///
    /// 判据按优先级取第一条命中的，越靠前越是「确实在干活，只是不在主对话
    /// 流上」：
    /// 压缩上下文中 > N 个单元并行 > 后台任务 N 个在跑 > 工具执行中 >
    /// 等待模型响应（兜底，永不为空——忙且一点动静都没有，只能是模型那边
    /// 还没吐字）
    ///
    /// 全部是几个字段的比对（名册行数、压缩态、当前视图的工具标记），
    /// 逐帧渲染标题时调一次没有额外开销
    pub(crate) fn stall_reason(&self) -> Option<String> {
        if !self.phase.is_busy() || self.last_activity.elapsed() < STALL_AFTER {
            return None;
        }
        if self.env.compact != CompactStatus::Idle {
            return Some("压缩上下文中".to_string());
        }
        // 名册是并行单元与后台任务两条的唯一来源
        let mut units = 0usize;
        let mut tasks = 0u32;
        if let Some(roster) = &self.units.roster {
            units = roster
                .sub_agents
                .iter()
                .filter(|e| EntityStatus::parse(&e.status).is_running())
                .count();
            // 后台任务数按「各行 running_tasks 求和」：任务行本身不记数，计数
            // 记在它所属的 agent 行上（主 agent 的也在 main_agent 里）
            tasks = std::iter::once(&roster.main_agent)
                .chain(roster.sub_agents.iter())
                .chain(roster.tasks.iter())
                .map(|e| e.running_tasks)
                .sum();
        }
        if units > 0 {
            return Some(format!("{units} 个单元并行"));
        }
        if tasks > 0 {
            return Some(format!("后台任务 {tasks} 个在跑"));
        }
        // 工具卡跟着视图走：观察子 agent 时，主对话的卡不能冒充它的进展
        if self.active_view().is_some_and(|v| v.chat.tools_running) {
            return Some("工具执行中".to_string());
        }
        Some("等待模型响应".to_string())
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use wem_protocol::wire::agent::context::CompactStatus;
    use wem_protocol::wire::agent::session::{RosterEntry, SessionRoster};

    use super::STALL_AFTER;
    use crate::app::{App, AppPhase, ChatEntry, ToolCallStatus};
    use crate::test_support::test_app;

    /// 把最近活动时刻推到阈值之前（模拟「静默了 31 秒以上」）
    fn silent_for_ages(app: &mut App) {
        app.last_activity = Instant::now() - STALL_AFTER - Duration::from_secs(1);
    }

    fn row(id: &str, status: &str, running_tasks: u32) -> RosterEntry {
        RosterEntry {
            id: id.to_string(),
            agent_id: Some(id.to_string()),
            name: id.to_string(),
            summary: String::new(),
            status: status.to_string(),
            model: String::new(),
            running_tasks,
        }
    }

    /// 名册夹具：main_tasks 是主 agent 行名下的后台任务数
    fn roster(main_tasks: u32, subs: Vec<RosterEntry>) -> SessionRoster {
        // 并行单元看 sub_agents 行，后台任务看各行 running_tasks 求和
        SessionRoster {
            main_agent: row("main", "running", main_tasks),
            sub_agents: subs,
            tasks: Vec::new(),
        }
    }

    /// 当前视图里有一张执行中的工具卡
    fn start_tool(app: &mut App) {
        app.main.chat.push_entry(ChatEntry::ToolCard {
            id: "c1".into(),
            name: "read_file".into(),
            args_summary: "a.md".into(),
            status: ToolCallStatus::Running,
            result: None,
            summary: None,
            progress: None,
            started: Instant::now(),
            duration: None,
        });
        app.main.chat.refresh_running_tools();
    }

    /// 阈值与忙碌前提：空闲不解释；30 秒内有进展不解释；静默够久才解释；
    /// 一旦重新打点，原因立刻消失
    #[tokio::test]
    async fn explains_only_after_silent_30s_while_busy() {
        let mut app = test_app().await;
        app.phase = AppPhase::Streaming;
        assert_eq!(app.stall_reason(), None, "刚有进展，正常节奏不解释");

        silent_for_ages(&mut app);
        assert_eq!(app.stall_reason().as_deref(), Some("等待模型响应"));

        app.phase = AppPhase::Idle;
        assert_eq!(app.stall_reason(), None, "空闲不需要解释为何在等");

        app.phase = AppPhase::Thinking;
        app.touch_activity();
        assert_eq!(app.stall_reason(), None, "事件到达后时钟归零");
    }

    /// 原因优先级阶梯：压缩 > 并行单元 > 后台任务 > 工具 > 等待模型响应。
    /// 每条只取第一个命中的，单个短词
    #[tokio::test]
    async fn reason_ladder_picks_highest_hit() {
        let mut app = test_app().await;
        app.phase = AppPhase::Thinking;
        silent_for_ages(&mut app);

        // 都不命中：模型还没吐字
        assert_eq!(app.stall_reason().as_deref(), Some("等待模型响应"));

        // 当前视图有工具卡在跑
        start_tool(&mut app);
        assert_eq!(app.stall_reason().as_deref(), Some("工具执行中"));

        // 后台任务优先于工具（工具卡还在跑，说的却是后台任务）
        app.units.apply_roster(roster(3, Vec::new()));
        assert_eq!(app.stall_reason().as_deref(), Some("后台任务 3 个在跑"));

        // 并行单元优先于后台任务；待机 / 休眠的单元不计数
        app.units.apply_roster(roster(
            3,
            vec![
                row("a1", "running", 0),
                row("a2", "cancelling", 0),
                row("a3", "idle", 2),
                row("a4", "hibernated", 0),
            ],
        ));
        assert_eq!(
            app.stall_reason().as_deref(),
            Some("2 个单元并行"),
            "取消中算在跑，待机 / 休眠不算"
        );

        // 压缩中优先于一切（Running 与待应用的 Pending 都算压缩中）
        for compact in [CompactStatus::Running, CompactStatus::Pending] {
            app.env.compact = compact;
            assert_eq!(app.stall_reason().as_deref(), Some("压缩上下文中"));
        }
        app.env.compact = CompactStatus::Idle;
        assert_eq!(app.stall_reason().as_deref(), Some("2 个单元并行"));
    }

    /// 那条判据用的都是现成事实：后台任务是名册各行 running_tasks 之和
    /// （主 agent 行 + 子 agent 行 + 任务行一起数）
    #[tokio::test]
    async fn background_tasks_counted_from_roster_rows() {
        let mut app = test_app().await;
        app.phase = AppPhase::ExecutingTools;
        silent_for_ages(&mut app);
        app.units
            .apply_roster(roster(1, vec![row("a1", "idle", 2)]));
        assert_eq!(app.stall_reason().as_deref(), Some("后台任务 3 个在跑"));

        // 没有名册（尚未收到首次推送）时不 panic，落到兜底
        app.units.roster = None;
        assert_eq!(app.stall_reason().as_deref(), Some("等待模型响应"));
    }
}
