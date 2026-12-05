//! BackgroundRegistry — 一个作用域私有的后台作业登记表 + 出生通道
//!
//! 作业生命周期的唯一家：执行器只声明生什么（spawn），登记、终态防护（CAS）、
//! 时限、淘汰全在这里。settle 只在 Running 时生效——任何迟到的写（如被终止
//! 作业的收尾）都覆盖不了先到的终态，竞态从数据层防住，不靠调用方小心。
//!
//! 两件事不在这里：通知投给谁、怎么唤醒（业务的通知出口，见 BackgroundNotify），
//! 以及名册变化的消费（业务给的回调）。登记对象是执行单元（后台命令、来源的
//! 长期对象）；子 Agent 本体是会话域的对话伙伴，不在这里登记。

use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;

use crate::agent::prompt_text::PromptText;
use crate::agent::runtime::resources::BackgroundWork;
use crate::agent::time::now_iso;

use super::task::{
    BackgroundGuard, BackgroundNotice, BackgroundNoticeKind, BackgroundSpawn, BackgroundStatus,
    BackgroundTask, replace_record,
};

/// 通知出口：框架只产出「哪个作业到了哪种状态」的事实，业务决定投给谁、
/// 是否唤醒、怎么排进收件箱
pub trait BackgroundNotify: Send + Sync {
    fn notify(&self, notice: BackgroundNotice);
}

/// 作用域私有的登记表；作业行记录所属 agent
pub struct BackgroundRegistry {
    tasks: Mutex<Vec<Arc<BackgroundTask>>>,
    /// 名册变化回调（登记 / 落定 / 淘汰 / 删除时调）。消费方重算 roster 推给
    /// 客户端——执行单元条的数据源。只管「集合与状态变了」，不携带内容
    on_change: Arc<dyn Fn() + Send + Sync>,
    notify: Arc<dyn BackgroundNotify>,
    /// 模型可见文案的出口：与 RuntimeDeps.prompt 同一份 Arc；时限到点的
    /// 通知从这里取措辞——不另找来源
    prompt: Arc<dyn PromptText>,
}

impl BackgroundRegistry {
    pub fn new(
        on_change: Arc<dyn Fn() + Send + Sync>,
        notify: Arc<dyn BackgroundNotify>,
        prompt: Arc<dyn PromptText>,
    ) -> Self {
        Self {
            tasks: Mutex::new(Vec::new()),
            on_change,
            notify,
            prompt,
        }
    }

    pub(crate) fn prompt(&self) -> &Arc<dyn PromptText> {
        &self.prompt
    }

    /// 名册变化（各变更方法内部调）
    fn announce(&self) {
        (self.on_change)();
    }

    /// 出生通道：登记（Running）+ 返回 guard。有时限的作业同时起一个看门狗：
    /// 到点仍 Running 就标 TimedOut，并调创建者声明的停止入口
    pub fn spawn(self: Arc<Self>, spec: BackgroundSpawn) -> BackgroundGuard {
        let id = uuid::Uuid::new_v4().simple().to_string();
        let agent_id = spec.agent_id.clone();
        let deadline = spec.deadline;
        self.register(BackgroundTask {
            id: id.clone(),
            agent_id: spec.agent_id,
            kind: spec.kind,
            summary: spec.summary,
            status: BackgroundStatus::Running,
            // 输出源的定位闭包里要 id，所以先建 id 再登记
            output: spec.output.map(|f| f(&id)),
            stop: spec.stop,
            started_at: now_iso(),
            updated_at: now_iso(),
        });
        let guard = BackgroundGuard {
            id,
            agent_id,
            registry: Arc::clone(&self),
        };
        // 看门狗拿走 self，放在最后一步
        if let Some(deadline) = deadline {
            self.watch_deadline(guard.id.clone(), deadline);
        }
        guard
    }

    /// 时限看门狗：到点 CAS 标 TimedOut，成了才调停止入口（执行器的停法）并
    /// 发完成通知。执行器随后的 Cancelled 写被 CAS 拒绝——迟到的写盖不过超时
    fn watch_deadline(self: Arc<Self>, id: String, deadline: Duration) {
        tokio::spawn(async move {
            tokio::time::sleep(deadline).await;
            if !self.settle(&id, BackgroundStatus::TimedOut) {
                return;
            }
            let Some(task) = self.find(&id) else {
                return;
            };
            if let Some(stop) = task.stop.clone() {
                let _ = stop.stop().await;
            }
            self.notify(BackgroundNotice {
                owner: task.agent_id.clone(),
                task_id: id,
                kind: BackgroundNoticeKind::Finished,
                text: self.prompt.background_timed_out(&task.summary),
            });
        });
    }

    /// 出生登记（同 id 已存在则覆盖：登记行 id 唯一）。
    /// 框架入口（重启恢复装填登记行由业务调）；执行器侧走 spawn
    pub fn register(&self, record: BackgroundTask) {
        let id = record.id.clone();
        let mut tasks = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
        tasks.retain(|r| r.id != id);
        tasks.push(Arc::new(record));
        drop(tasks);
        self.announce();
    }

    /// 落定（CAS 语义）：登记行仍是 Running 才生效——任何迟到的写
    /// （被终止作业的收尾、取消竞态中的写）都覆盖不了先到的终态。
    /// 返回是否生效
    pub fn settle(&self, task_id: &str, status: BackgroundStatus) -> bool {
        let mut tasks = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
        let Some(idx) = tasks.iter().position(|r| r.id == task_id) else {
            return false;
        };
        if tasks[idx].status.is_terminal() {
            return false;
        }
        let row = replace_record(&tasks[idx], status, tasks[idx].summary.clone());
        tasks[idx] = Arc::new(row);
        drop(tasks);
        self.announce();
        true
    }

    /// 交出一条通知事实（业务的通知出口消费）
    pub fn notify(&self, notice: BackgroundNotice) {
        BackgroundNotify::notify(self.notify.as_ref(), notice);
    }

    /// 查单条：登记行 id 精确匹配，别的写法一律算不存在。
    ///
    /// 句柄只有 id 一种：出生时生成、随完成通知带回、也是 task_output 与
    /// task_terminate 的入参。summary 是给人读的描述，不是身份——拿它当
    /// 第二判据会让寻址随文案漂移；它一旦恰好等于另一条任务的 id，id 判据
    /// 先命中，调用方再核对归属就只得到「任务不存在」
    pub fn find(&self, task_id: &str) -> Option<Arc<BackgroundTask>> {
        self.tasks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .find(|r| r.id == task_id)
            .cloned()
    }

    /// 只查某个 agent 拥有的执行单元：命中之后还要核对归属。别人的任务与
    /// 不存在的任务对调用方就是同一件事（隔离按 agent 划，不按 id 猜）
    pub fn find_for_agent(&self, agent_id: &str, task_id: &str) -> Option<Arc<BackgroundTask>> {
        self.find(task_id).filter(|task| task.agent_id == agent_id)
    }

    /// 仍在运行的行。daemon 退休前用它列「即将被中断的作业」——
    /// 这里只读不改状态：终态由下次启动的孤儿修复落定
    pub fn running(&self) -> Vec<Arc<BackgroundTask>> {
        self.list()
            .into_iter()
            .filter(|r| !r.status.is_terminal())
            .collect()
    }

    /// 本作用域的作业清单（running 在前，其余按启动时间倒序；Arc 共享）
    pub fn list(&self) -> Vec<Arc<BackgroundTask>> {
        let mut all = self.tasks.lock().unwrap_or_else(|e| e.into_inner()).clone();
        all.sort_by(|a, b| {
            let running = |r: &BackgroundTask| !r.status.is_terminal();
            running(b)
                .cmp(&running(a))
                .then_with(|| b.started_at.cmp(&a.started_at))
        });
        all
    }

    /// 当前仍有生命周期的作业。终态行留在登记表里供 task_output 和审计，
    /// 但 roster / task_list 不再把它们当作正在运行的对象。
    pub fn list_active(&self) -> Vec<Arc<BackgroundTask>> {
        self.list()
            .into_iter()
            .filter(|task| !task.status.is_terminal())
            .collect()
    }

    pub fn list_for_agent(&self, agent_id: &str) -> Vec<Arc<BackgroundTask>> {
        self.list()
            .into_iter()
            .filter(|task| task.agent_id == agent_id)
            .collect()
    }

    pub fn list_active_for_agent(&self, agent_id: &str) -> Vec<Arc<BackgroundTask>> {
        self.list_active()
            .into_iter()
            .filter(|task| task.agent_id == agent_id)
            .collect()
    }

    /// 淘汰终态登记行：Running 全保留；终态行按 started_at 保留最近 keep 条。
    /// 返回被淘汰的行（调用方清理关联资源，如后台命令的输出文件）
    pub fn prune(&self, keep: usize) -> Vec<Arc<BackgroundTask>> {
        let mut tasks = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
        let mut terminal: Vec<Arc<BackgroundTask>> = tasks
            .iter()
            .filter(|r| r.status.is_terminal())
            .cloned()
            .collect();
        if terminal.len() <= keep {
            return Vec::new();
        }
        terminal.sort_by(|a, b| a.started_at.cmp(&b.started_at));
        let excess = terminal.len() - keep;
        let remove_ids: std::collections::HashSet<String> =
            terminal.iter().take(excess).map(|r| r.id.clone()).collect();
        let removed: Vec<Arc<BackgroundTask>> = terminal.into_iter().take(excess).collect();
        tasks.retain(|r| !remove_ids.contains(&r.id));
        drop(tasks);
        self.announce();
        removed
    }

    /// 删除单个登记行。只用于“前台等待期内完成、从未成为后台作业”的
    /// 短命令；长任务仍保留终态行供 task_output 和审计使用。
    pub fn remove_task(&self, task_id: &str) -> Option<Arc<BackgroundTask>> {
        let mut tasks = self.tasks.lock().unwrap_or_else(|e| e.into_inner());
        let idx = tasks.iter().position(|r| r.id == task_id)?;
        let removed = Arc::clone(&tasks[idx]);
        tasks.remove(idx);
        drop(tasks);
        self.announce();
        Some(removed)
    }
}

/// 循环的钩子实现：本 agent 名下还有 Running 的作业，就是「还有没完的活」——
/// 子 agent 等它们收尾，不催回报
#[async_trait::async_trait]
impl BackgroundWork for BackgroundRegistry {
    async fn has_running(&self, agent_id: &str) -> bool {
        self.list_for_agent(agent_id)
            .into_iter()
            .any(|task| matches!(task.status, BackgroundStatus::Running))
    }

    async fn drain(&self, cancel: &tokio_util::sync::CancellationToken) {
        loop {
            let any_running = self
                .list()
                .iter()
                .any(|task| matches!(task.status, BackgroundStatus::Running));
            if !any_running {
                return;
            }
            tokio::select! {
                _ = cancel.cancelled() => return,
                // 轮询而不是事件：终态经 CAS 落在登记行上，没有「落定」广播可等
                _ = tokio::time::sleep(Duration::from_millis(20)) => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::background::task::{BackgroundFailureReason, BackgroundKind};
    use crate::tests::{RecordingNotify, TestPrompt};

    /// 测试登记表 + 它的通知出口（用例断言框架交出了什么事实）
    fn test_registry() -> (Arc<BackgroundRegistry>, RecordingNotify) {
        let sink = RecordingNotify::default();
        let reg = Arc::new(BackgroundRegistry::new(
            Arc::new(|| {}),
            Arc::new(sink.clone()),
            Arc::new(TestPrompt::default()),
        ));
        (reg, sink)
    }

    fn rec(id: &str, started: &str, running: bool) -> BackgroundTask {
        BackgroundTask {
            id: id.to_string(),
            agent_id: "main".into(),
            kind: BackgroundKind::background_command(),
            summary: format!("cmd {id}"),
            status: if running {
                BackgroundStatus::Running
            } else {
                BackgroundStatus::Done { exit: Some(0) }
            },
            output: None,
            stop: None,
            started_at: started.to_string(),
            updated_at: started.to_string(),
        }
    }

    fn spawn_spec(summary: &str) -> BackgroundSpawn {
        BackgroundSpawn {
            agent_id: "main".into(),
            kind: BackgroundKind::background_command(),
            summary: summary.into(),
            output: None,
            stop: None,
            deadline: None,
        }
    }

    #[test]
    fn register_settle_list_order() {
        let (reg, _sink) = test_registry();
        reg.register(rec("a", "10:00", false));
        reg.register(rec("b", "10:01", true));

        let list = reg.list();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].id, "b"); // running 在前

        assert!(reg.settle(
            "b",
            BackgroundStatus::Failed(BackgroundFailureReason::command("boom"))
        ));
        assert!(matches!(
            reg.find("b").unwrap().status,
            BackgroundStatus::Failed(_)
        ));
        assert!(reg.find("nope").is_none());
    }

    #[test]
    fn active_projection_hides_terminal_rows_but_keeps_them_addressable() {
        let (reg, _sink) = test_registry();
        reg.register(rec("running", "10:00", true));
        reg.register(rec("finished", "10:01", false));

        assert_eq!(reg.list().len(), 2);
        let active = reg.list_active();
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].id, "running");
        assert!(reg.find("finished").is_some(), "终态行仍可 task_output");
    }

    #[tokio::test]
    async fn task_owner_filters_list_and_find() {
        let (reg, _sink) = test_registry();
        reg.register(rec("main-task", "10:00", true));
        let mut sub_task = rec("sub-task", "10:01", true);
        sub_task.agent_id = "sub-1".into();
        reg.register(sub_task);

        let sub_tasks = reg.list_for_agent("sub-1");
        assert_eq!(sub_tasks.len(), 1);
        assert_eq!(sub_tasks[0].id, "sub-task");
        assert!(reg.find_for_agent("sub-1", "sub-task").is_some());
        assert!(reg.find_for_agent("main", "sub-task").is_none());
    }

    /// CAS：先到的终态不被迟到的写覆盖（被终止作业的收尾竞态）
    #[test]
    fn settle_is_cas_late_writer_rejected() {
        let (reg, _sink) = test_registry();
        reg.register(rec("a", "10:00", true));
        reg.settle("a", BackgroundStatus::Cancelled);
        // 退出 watcher 迟到：想写 Done——必须被拒
        reg.settle("a", BackgroundStatus::Done { exit: Some(0) });
        assert!(matches!(
            reg.find("a").unwrap().status,
            BackgroundStatus::Cancelled
        ));
    }

    /// 出生通道：spawn 发 guard（登记 + 令牌），finish 落定并交出通知事实
    #[tokio::test]
    async fn spawn_guard_finish_cycle() {
        let (reg, sink) = test_registry();
        let guard = reg.clone().spawn(spawn_spec("cargo build"));
        // 出生即登记
        assert_eq!(reg.list()[0].summary, "cargo build");
        let guard_id = guard.id.clone();
        guard.finish(BackgroundStatus::Done { exit: Some(0) }, "build ok".into());
        let notices = sink.notices();
        assert_eq!(
            notices,
            vec![BackgroundNotice {
                owner: "main".into(),
                task_id: guard_id.clone(),
                kind: BackgroundNoticeKind::Finished,
                text: "build ok".into(),
            }]
        );
        assert!(matches!(
            reg.find(&guard_id).unwrap().status,
            BackgroundStatus::Done { .. }
        ));
    }

    /// 开放 kind：来源新增长期对象不需要修改 BackgroundKind 枚举
    #[test]
    fn open_kind_is_tracked_on_record() {
        let (reg, _sink) = test_registry();
        let kind = BackgroundKind::new(
            crate::agent::tool_source::ToolSource::builtin("indexer"),
            "build",
        );
        let mut spec = spawn_spec("build code index");
        spec.kind = kind.clone();
        let guard = reg.clone().spawn(spec);
        let row = reg.find(&guard.id).unwrap();
        assert_eq!(
            row.kind
                .source()
                .map(crate::agent::tool_source::ToolSource::as_str),
            Some("builtin:indexer")
        );
        assert_eq!(row.kind, kind);
    }

    /// 停止入口：创建时声明，task_terminate 统一调用（这里验证约定：stop 一次
    /// 返回 true，实体自报已停则 false——由创建者的实现保证幂等）
    #[tokio::test]
    async fn stop_entry_is_invoked() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        struct Counting(Arc<AtomicUsize>);
        #[async_trait::async_trait]
        impl super::super::task::BackgroundStop for Counting {
            async fn stop(&self) -> bool {
                self.0.fetch_add(1, Ordering::SeqCst) == 0
            }
        }
        let hits = Arc::new(AtomicUsize::new(0));
        let (reg, _sink) = test_registry();
        let mut spec = spawn_spec("x");
        spec.stop = Some(Arc::new(Counting(hits.clone())));
        reg.clone().spawn(spec);
        let row = reg.find(&reg.list()[0].id).unwrap();
        let stop = row.stop.clone().expect("停止入口应登记");
        assert!(stop.stop().await, "首次停止生效");
        assert!(!stop.stop().await, "重复停止是幂等空操作");
        assert_eq!(hits.load(Ordering::SeqCst), 2);
    }

    /// 时限：到点仍 Running 就标 TimedOut、调执行器给的停法、交出完成通知事实；
    /// 执行器随后的 Cancelled 写被 CAS 拒绝（迟到的写盖不过超时）
    #[tokio::test]
    async fn deadline_marks_timed_out_and_stops_the_executor() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        struct Counting(Arc<AtomicUsize>);
        #[async_trait::async_trait]
        impl super::super::task::BackgroundStop for Counting {
            async fn stop(&self) -> bool {
                self.0.fetch_add(1, Ordering::SeqCst) == 0
            }
        }
        let hits = Arc::new(AtomicUsize::new(0));
        let (reg, sink) = test_registry();
        let mut spec = spawn_spec("slow build");
        spec.stop = Some(Arc::new(Counting(hits.clone())));
        spec.deadline = Some(Duration::from_millis(20));
        let guard = reg.clone().spawn(spec);
        tokio::time::timeout(Duration::from_secs(2), async {
            while matches!(
                reg.find(&guard.id).unwrap().status,
                BackgroundStatus::Running
            ) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("到点应落定");
        assert_eq!(
            reg.find(&guard.id).unwrap().status,
            BackgroundStatus::TimedOut
        );
        assert_eq!(
            hits.load(Ordering::SeqCst),
            1,
            "停法由执行器给，框架只调一次"
        );
        assert!(
            !guard.settle(BackgroundStatus::Cancelled),
            "迟到的写盖不过超时"
        );
        let notices = sink.notices();
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0].kind, BackgroundNoticeKind::Finished);
        assert_eq!(notices[0].text, "<background-timed-out:slow build>");
    }

    #[test]
    fn prune_keeps_running_and_recent_terminal() {
        let (reg, _sink) = test_registry();
        reg.register(rec("r", "10:00", true)); // running：永不淘汰
        for i in 0..22 {
            reg.register(rec(&format!("t{i:02}"), &format!("10:{i:02}"), false));
        }
        let removed = reg.prune(20);
        assert_eq!(removed.len(), 2);
        // 最旧的淘汰，running 和最近终态保留
        assert!(reg.find("t00").is_none());
        assert!(reg.find("t01").is_none());
        assert!(reg.find("t21").is_some());
        assert!(reg.find("r").is_some());
        // 不超上限：原样返回空
        assert!(reg.prune(20).is_empty());
    }

    /// 寻址只有 id 一条判据：摘要文字不是句柄
    #[test]
    fn find_matches_id_only() {
        let (reg, _sink) = test_registry();
        reg.register(rec("sub-1", "10:00", true));
        reg.register(rec("sub-2", "10:01", true));

        assert_eq!(reg.find("sub-1").unwrap().id, "sub-1");
        assert!(reg.find("cmd sub-1").is_none(), "摘要不是句柄");
        assert!(reg.find("").is_none());
    }

    /// 名册变化回调：登记与落定各调一次；CAS 拒绝的迟到写没有变化，不调
    #[tokio::test]
    async fn changes_are_announced_on_mutation() {
        let changes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = changes.clone();
        let reg = BackgroundRegistry::new(
            Arc::new(move || {
                counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }),
            Arc::new(RecordingNotify::default()),
            Arc::new(TestPrompt::default()),
        );
        reg.register(rec("a", "10:00", true));
        assert_eq!(changes.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert!(reg.settle("a", BackgroundStatus::Done { exit: Some(0) }));
        assert_eq!(changes.load(std::sync::atomic::Ordering::SeqCst), 2);
        assert!(!reg.settle("a", BackgroundStatus::Cancelled));
        assert_eq!(
            changes.load(std::sync::atomic::Ordering::SeqCst),
            2,
            "被 CAS 拒绝的写不应发变化"
        );
    }

    /// 任务视图按 agent 隔离：task_list / task_output / task_terminate 只看得到
    /// 自己名下的。主 agent 不该看到子 agent 的后台命令，反之亦然。
    /// 方案 A（严格隔离）的守卫测试
    #[test]
    fn task_visibility_is_isolated_by_agent() {
        let (reg, _sink) = test_registry();
        let mut main_spec = spawn_spec("cargo build");
        main_spec.agent_id = "main".into();
        let main_guard = reg.clone().spawn(main_spec);
        let mut sub_spec = spawn_spec("cargo test");
        sub_spec.agent_id = "sub-worker".into();
        let sub_guard = reg.clone().spawn(sub_spec);

        // 各自看得到自己的
        let main_view = reg.list_active_for_agent("main");
        assert_eq!(main_view.len(), 1);
        assert_eq!(main_view[0].summary, "cargo build");
        let sub_view = reg.list_active_for_agent("sub-worker");
        assert_eq!(sub_view.len(), 1);
        assert_eq!(sub_view[0].summary, "cargo test");

        // 第三方看不到任何
        assert!(reg.list_active_for_agent("other").is_empty());

        // task_output 按 id 找也只找得到自己的
        assert!(
            reg.find_for_agent("main", &sub_guard.id).is_none(),
            "主 agent 不该找到子 agent 的任务"
        );
        assert!(
            reg.find_for_agent("sub-worker", &main_guard.id).is_none(),
            "子 agent 不该找到主 agent 的任务"
        );
        assert!(reg.find_for_agent("main", &main_guard.id).is_some());
    }

    /// drain：名下还有 Running 就等，落定即返回；cancel 先到也返回（销毁不等）
    #[tokio::test]
    async fn drain_waits_for_running_jobs_or_cancel() {
        let (reg, _sink) = test_registry();
        let guard = reg.clone().spawn(spawn_spec("slow"));
        let waiter = {
            let reg = reg.clone();
            tokio::spawn(
                async move { reg.drain(&tokio_util::sync::CancellationToken::new()).await },
            )
        };
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(!waiter.is_finished(), "还有 Running 就不返回");
        assert!(guard.settle(BackgroundStatus::Done { exit: Some(0) }));
        tokio::time::timeout(Duration::from_secs(2), waiter)
            .await
            .expect("落定后 drain 应返回")
            .unwrap();

        let guard = reg.clone().spawn(spawn_spec("stuck"));
        let cancel = tokio_util::sync::CancellationToken::new();
        cancel.cancel();
        tokio::time::timeout(Duration::from_secs(2), reg.drain(&cancel))
            .await
            .expect("cancel 先到就不等");
        assert!(guard.settle(BackgroundStatus::Cancelled));
    }
}
