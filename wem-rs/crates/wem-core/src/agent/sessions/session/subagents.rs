//! Session 子 Agent 池：出生、生命周期、通信、休眠与唤醒。

use std::sync::Arc;

use tokio::sync::Mutex;
use wem_protocol::event::{AgentMembershipState, AgentRunState};
use wem_protocol::message::{Message, MessageKind, MessageSender};
use wem_protocol::session::{AgentConfig, AgentKind};

use crate::agent::runtime::{
    AgentEventStream, AgentRuntime, Delivered, Delivery, DoneCallback, RunCompletion,
};

use super::{AgentEntry, AgentTransition, MAIN_ACTOR, Session};

impl Session {
    /// 派发一个子 agent（spawn_agent 工具的内部实现）。
    /// 异步：立即返回 agent_id，子 agent 的执行在后台跑。
    /// 任务指令作为初始上下文注入（kind=User，sender=agent:main）。
    /// name：主 agent 给的可读标签（展示 + 寻址）；空 = 无名。本会话内唯一
    pub async fn spawn_sub_agent(
        self: &Arc<Self>,
        task: &str,
        tools_override: Option<Vec<String>>,
        name: Option<String>,
    ) -> Result<String, String> {
        let work_lease = self
            .work_lease()
            .await
            .ok_or_else(|| "会话正在关闭，不能派发子 agent".to_string())?;
        let _pool = self.sub_pool_lock.clone().lock_owned().await;
        let agent_id = format!("sub-{}", uuid::Uuid::new_v4().simple());
        // 名字：规范化后必须在本会话内唯一（寻址按名字唯一匹配的前提）
        let name = normalize_agent_name(name.as_deref());
        if self.execution.tasks.name_taken(&name) {
            return Err(format!(
                "名字「{name}」已被本会话另一个子 agent 占用，换一个"
            ));
        }
        let main_runtime = self.runtime();
        let mut config = main_runtime.lock().await.config.clone();
        // 池上限：待机 + 运行 + 休眠都占名额，到顶需先释放一个（鼓励主动释放）
        let max = *self
            .deps
            .max_sub_agents
            .read()
            .unwrap_or_else(|e| e.into_inner());
        if self.sub_count() >= max {
            return Err(format!(
                "子 agent 池已满（{}/{}）：先释放一个不再需要的子 agent 再新建",
                self.sub_count(),
                max
            ));
        }
        // 工具配置只保存筛选策略。显式列表只能缩窄主 agent 的可用范围；
        // 缺省直接继承策略。子角色特有的排除项在每次 Step 组装时统一应用。
        let inherited = config.allowed_tools.clone();
        config.allowed_tools = match tools_override.filter(|tools| !tools.is_empty()) {
            None => inherited,
            Some(requested) if inherited.is_empty() => requested,
            Some(requested) => {
                let narrowed: Vec<String> = inherited
                    .iter()
                    .filter(|name| requested.iter().any(|item| item == *name))
                    .cloned()
                    .collect();
                if narrowed.is_empty() {
                    return Err("子 agent 的工具列表与主 agent 的可用范围没有交集".to_string());
                }
                narrowed
            }
        };
        // 专用 system prompt：身份段写明子 agent 职责，工具/环境段组装时自动追加
        config.system_prompt_override = Some(crate::agent::context::sub_agent_identity_section(
            MAIN_ACTOR, task,
        ));

        let initial_message = Message::user(task.to_string());
        let initial_context = vec![initial_message.clone()];
        let runtime = Arc::new(Mutex::new(
            self.build_sub_runtime(agent_id.clone(), config.clone(), initial_context)
                .await,
        ));
        let prepared_run = AgentRuntime::prepare_run(
            runtime.clone(),
            self.id.clone(),
            None,
            Some(self.sub_done_callback(&agent_id)),
            Some(work_lease),
        )
        .await;

        // 登记：成员表 + agents 表
        let summary = crate::util::truncate_chars(task.trim(), 80);
        if let Some(db) = self.deps.db.as_ref() {
            crate::repo::agent_repo::start_sub_agent(
                db,
                crate::repo::agent_repo::SubAgentStart {
                    id: &agent_id,
                    origin_session: &self.id,
                    name: &name,
                    summary: &summary,
                    config: &config,
                    initial_messages: std::slice::from_ref(&initial_message),
                    started_at: &crate::util::now_iso(),
                },
            )?;
        }

        let (start_tx, start_rx) = tokio::sync::oneshot::channel();
        let run = prepared_run.spawn_after(start_rx);
        self.sub_agents.insert(
            agent_id.clone(),
            Arc::new(Mutex::new(AgentEntry {
                runtime: Some(runtime.clone()),
                name: name.clone(),
                summary,
                status: AgentMembershipState::Active,
                last_active: std::time::Instant::now(),
                run: Some(run),
                transition: None,
            })),
        );
        // 统一任务表登记（规格与唤醒补登记共用一份）
        self.execution
            .tasks
            .clone()
            .spawn_with_id(&agent_id, self.sub_task_spawn(&agent_id, task, &name));
        let _ = start_tx.send(());
        Ok(agent_id)
    }

    /// 构造子 agent 的 runtime（spawn 出生 / 唤醒重建共用）：
    /// 自建事件通道（转发任务带 agent_id 汇入全局）+ 子流 persist
    async fn build_sub_runtime(
        &self,
        agent_id: String,
        config: AgentConfig,
        initial_context: Vec<Message>,
    ) -> AgentRuntime {
        let sub_tx = AgentEventStream::new(self.id.clone(), agent_id.clone());
        let deps = self.deps.runtime_deps(
            sub_tx,
            self.deps.sub_persist_fn(agent_id.clone()),
            self.deps.sub_input_persist_fn(agent_id.clone()),
            self.execution.clone(),
        );
        let mut sub = AgentRuntime::new_sub(
            agent_id,
            MAIN_ACTOR.to_string(),
            config,
            &self.deps.global_policy,
            initial_context,
            self.session_cancel.clone(),
            deps,
        );
        // 权限继承：运行时规则（审批沉淀）随主 agent 走，子 agent 与主共用同一引擎
        sub.permission = self.runtime().lock().await.permission.clone();
        sub
    }

    /// 给子 agent 起一个执行（spawn 出生 / 派活 / 唤醒后复用）。
    /// 跑完统一走 complete_sub_agent 回待机
    /// 子 agent 一轮跑完的回调：回待机（Idle），不落定
    fn sub_done_callback(self: &Arc<Self>, agent_id: &str) -> DoneCallback {
        let session = self.clone();
        let agent_id = agent_id.to_string();
        Arc::new(move |completion| {
            let session = session.clone();
            let agent_id = agent_id.clone();
            Box::pin(async move { session.complete_sub_agent(&agent_id, completion).await })
        })
    }

    /// 子 agent 结束一轮任务：无论成功失败都回待机（Idle），池语义下子 agent
    /// 仍是可复用执行体；但任务登记和发给主 agent 的通知必须保留退出结果。
    /// 失败绝不能伪装成“完成”。
    /// 守卫：状态已非 Active（被取消 / 释放处理）就跳过，不覆盖
    pub async fn complete_sub_agent(self: &Arc<Self>, agent_id: &str, completion: RunCompletion) {
        let Some(entry) = self
            .sub_agents
            .get(agent_id)
            .map(|entry| entry.value().clone())
        else {
            return;
        };
        let mut entry = entry.lock().await;
        if entry.status != AgentMembershipState::Active
            || matches!(
                entry.transition,
                Some(AgentTransition::Cancel | AgentTransition::Release)
            )
        {
            return;
        }
        let Some(runtime) = entry.runtime.clone() else {
            return;
        };
        let result = completion.result;
        // 摘要 = 最后一条 assistant 文本的尾部（没有则提示无输出）
        let summary = {
            let cm = runtime.lock().await.context_manager.clone();
            let cm = cm.lock().await;
            cm.messages()
                .iter()
                .rev()
                .find(|m| m.kind == MessageKind::Assistant)
                .and_then(|m| m.text_content().map(str::to_string))
                .map(|t| crate::util::truncate_chars(t.trim(), 400))
                .unwrap_or_else(|| "(无文本输出)".into())
        };
        // 摘要读取有 await，之后重新取运行锁并校验代数。从这里到任务表、
        // 成员表、DB 落定期间运行锁不释放，新的投递无法插进半提交状态。
        let mut rt = runtime.lock().await;
        if rt.run_generation != completion.generation {
            return;
        }
        entry.status = AgentMembershipState::Idle;
        entry.last_active = std::time::Instant::now();
        entry.transition = None;
        // 执行收尾设了 Completed，这里覆盖回 Idle（子 agent 的常态是待机）
        rt.set_state(AgentRunState::Idle);
        let outcome_summary = match &result {
            Ok(()) => summary.clone(),
            Err(reason) => {
                crate::util::truncate_chars(&format!("失败：{reason}\n{summary}"), 1_000)
            }
        };
        // 持久登记更新为待机（状态列随生命周期走，不再是终态）；失败原因
        // 同时留在 outcome_summary，重启后仍能区分“没输出”与“执行失败”。
        if let Some(db) = self.deps.db.as_ref() {
            crate::repo::agent_repo::update_status(db, agent_id, "idle", &outcome_summary);
        }
        let (task_status, notice) = match result {
            Ok(()) => (
                crate::agent::tasks::TaskStatus::Idle,
                format!(
                    "[sub agent {} 完成，转入待机] {summary}",
                    if entry.name.is_empty() {
                        agent_id.to_string()
                    } else {
                        format!("「{}」", entry.name)
                    }
                ),
            ),
            Err(reason) => (
                crate::agent::tasks::TaskStatus::Failed(
                    crate::agent::tasks::TaskFailureReason::sub_agent(format!(
                        "sub agent loop failed: {reason}"
                    )),
                ),
                format!(
                    "[sub agent {} 失败，转入待机] {reason}\n最近输出：{summary}",
                    if entry.name.is_empty() {
                        agent_id.to_string()
                    } else {
                        format!("「{}」", entry.name)
                    }
                ),
            ),
        };
        // 统一任务表：成功回 Idle；失败保留结构化 Failed，不能报成完成。
        self.execution.tasks.settle(agent_id, task_status);
        drop(rt);
        // 通知主 agent（走统一通知通道，来源保持 SubAgent 分账可见；
        // 细节用 task_output 读存档）
        self.execution.tasks.notify(crate::agent::tasks::Notice {
            target_agent_id: Some(MAIN_ACTOR.to_string()),
            text: notice,
            scheduled: false,
            kind: MessageKind::SubAgent,
            sender: MessageSender::agent(agent_id),
        });
    }

    /// 子 agent 接新活：登记行回到 Active、说明换成新任务
    /// （Idle → Active 的状态迁移，输出源不变）
    /// 再派活：登记行回 Active 并换说明。registry 是内存表（daemon 重启
    /// 即失）——行缺失（重启后唤醒重建的活体）则**补登记**：活着的执行体
    /// 绝不在册外（否则 task_list/task_output 全看不见它）
    fn rearm_sub_task(self: &Arc<Self>, agent_id: &str, task: &str, name: &str) {
        let registry = self.execution.tasks.clone();
        if registry.rearm(agent_id, crate::util::truncate_chars(task.trim(), 80)) {
            return;
        }
        // 行缺失（重启后唤醒重建的活体）：补登记——名字从成员表取，不丢标签
        registry
            .clone()
            .spawn_with_id(agent_id, self.sub_task_spawn(agent_id, task, name));
    }

    /// 子 agent 的登记规格（出生与唤醒补登记共用——一个实体一处定义）：
    /// id = agent_id；name = 展示标签；输出源 = 存档尾部；停止入口 = 打断当前轮保留实体
    pub(crate) fn sub_task_spawn(
        self: &Arc<Self>,
        agent_id: &str,
        task: &str,
        name: &str,
    ) -> crate::agent::tasks::TaskSpawn {
        let history = self.deps.agent_message_log(agent_id);
        crate::agent::tasks::TaskSpawn {
            agent_id: MAIN_ACTOR.to_string(),
            kind: crate::agent::tasks::TaskKind::sub_agent(),
            name: name.to_string(),
            summary: crate::util::truncate_chars(task.trim(), 80),
            progress: None,
            state_ref: None,
            stop: Some(std::sync::Arc::new(
                crate::agent::tasks::output_sources::SubAgentStop::new(self, agent_id.to_string()),
            )),
            output: Some(std::sync::Arc::new(move |_task_id: &str| {
                std::sync::Arc::new(crate::agent::tasks::output_sources::AgentLogSource::new(
                    history.clone(),
                ))
            })),
        }
    }

    /// 中止子 agent 当前任务（task_terminate 的内部实现）：先阻断新投递，
    /// 取消并等待当前 Run 退出，再回待机。agent_id 可传 id 或名字
    pub async fn cancel_sub_agent(self: &Arc<Self>, agent_id: &str) -> Result<(), String> {
        let session = self.clone();
        let needle = agent_id.to_string();
        tokio::spawn(async move { session.cancel_sub_agent_inner(&needle).await })
            .await
            .map_err(|error| format!("子 agent 取消任务异常退出: {error}"))?
    }

    async fn cancel_sub_agent_inner(self: &Arc<Self>, agent_id: &str) -> Result<(), String> {
        let _lease = self
            .work_lease()
            .await
            .ok_or_else(|| "会话正在关闭".to_string())?;
        let agent_id = self
            .resolve_agent(agent_id)
            .await
            .ok_or_else(|| format!("子 agent {agent_id} 不存在（传 id 或名字）"))?;
        let Some(entry) = self
            .sub_agents
            .get(&agent_id)
            .map(|entry| entry.value().clone())
        else {
            return Err(format!("子 agent {agent_id} 不存在"));
        };
        let (runtime, run) = {
            let mut entry = entry.lock().await;
            if entry.transition == Some(AgentTransition::Release)
                || entry.status != AgentMembershipState::Active
            {
                return Ok(());
            }
            entry.transition = Some(AgentTransition::Cancel);
            (entry.runtime.clone(), entry.run.clone())
        };
        if let Some(rt) = runtime.as_ref() {
            rt.lock().await.cancel.cancel();
        }
        if let Some(run) = run {
            run.wait().await;
        }
        {
            let mut entry = entry.lock().await;
            if entry.transition != Some(AgentTransition::Cancel) {
                return Ok(());
            }
            entry.status = AgentMembershipState::Idle;
            entry.transition = None;
            entry.last_active = std::time::Instant::now();
            if let Some(db) = self.deps.db.as_ref() {
                crate::repo::agent_repo::update_status(db, &agent_id, "idle", "被主 agent 中止");
            }
            self.execution
                .tasks
                .settle(&agent_id, crate::agent::tasks::TaskStatus::Idle);
        }
        Ok(())
    }

    /// 释放子 agent：阻断新投递，取消并等待当前 Run，再销毁运行时、
    /// 移出成员表。日志保留为归档。agent_id 可传 id 或名字
    pub async fn release_sub_agent(self: &Arc<Self>, agent_id: &str) -> Result<(), String> {
        let session = self.clone();
        let needle = agent_id.to_string();
        tokio::spawn(async move { session.release_sub_agent_inner(&needle).await })
            .await
            .map_err(|error| format!("子 agent 释放任务异常退出: {error}"))?
    }

    async fn release_sub_agent_inner(self: &Arc<Self>, agent_id: &str) -> Result<(), String> {
        let _lease = self
            .work_lease()
            .await
            .ok_or_else(|| "会话正在关闭".to_string())?;
        let agent_id = self
            .resolve_agent(agent_id)
            .await
            .ok_or_else(|| format!("子 agent {agent_id} 不存在（传 id 或名字）"))?;
        let Some(entry) = self
            .sub_agents
            .get(&agent_id)
            .map(|entry| entry.value().clone())
        else {
            return Err(format!("子 agent {agent_id} 不存在"));
        };
        let (summary, runtime, run) = {
            let mut entry = entry.lock().await;
            entry.transition = Some(AgentTransition::Release);
            (
                entry.summary.clone(),
                entry.runtime.clone(),
                entry.run.clone(),
            )
        };
        if let Some(rt) = runtime.as_ref() {
            rt.lock().await.cancel.cancel();
        }
        if let Some(run) = run {
            run.wait().await;
        }
        entry.lock().await.status = AgentMembershipState::Released;
        if let Some(db) = self.deps.db.as_ref() {
            crate::repo::agent_repo::release_agent(db, &agent_id, &summary)?;
        }
        let _pool = self.sub_pool_lock.lock().await;
        self.sub_agents.remove(&agent_id);
        self.execution
            .tasks
            .settle(&agent_id, crate::agent::tasks::TaskStatus::Cancelled);
        Ok(())
    }

    /// fork 当前主 agent 到后台（fork_current 工具）：克隆主 runtime 成子 agent
    /// （保留上下文与权限的运行时状态），主 agent 让出前台（cancel 当前执行回空闲）
    pub async fn fork_current(self: &Arc<Self>) -> Result<String, String> {
        let work_lease = self
            .work_lease()
            .await
            .ok_or_else(|| "会话正在关闭，不能 fork".to_string())?;
        let _pool = self.sub_pool_lock.clone().lock_owned().await;
        let main_runtime = self.runtime();
        let agent_id = format!("sub-{}", uuid::Uuid::new_v4().simple());
        let max = *self
            .deps
            .max_sub_agents
            .read()
            .unwrap_or_else(|e| e.into_inner());
        if self.sub_count() >= max {
            return Err(format!(
                "子 agent 池已满（{}/{}）：先释放一个再 fork",
                self.sub_count(),
                max
            ));
        }
        // 克隆主 runtime 状态，改身份成子 agent（id/parent/kind）。
        // 工具筛选策略原样继承，子角色排除项由 Step 组装统一应用。
        let mut cp = main_runtime.lock().await.checkpoint().await;
        cp.id = agent_id.clone();
        cp.parent = Some(MAIN_ACTOR.to_string());
        cp.kind = AgentKind::Sub;
        // 子 agent 的执行端与主分流：自己的事件通道 + 子流 persist
        let sub_tx = AgentEventStream::new(self.id.clone(), agent_id.clone());
        let deps = self.deps.runtime_deps(
            sub_tx,
            self.deps.sub_persist_fn(agent_id.clone()),
            self.deps.sub_input_persist_fn(agent_id.clone()),
            self.execution.clone(),
        );
        let restored = AgentRuntime::from_checkpoint(cp.clone(), self.session_cancel.clone(), deps);
        let runtime = Arc::new(Mutex::new(restored));
        let prepared_run = AgentRuntime::prepare_run(
            runtime.clone(),
            self.id.clone(),
            None,
            Some(self.sub_done_callback(&agent_id)),
            Some(work_lease),
        )
        .await;

        let session = self.clone();
        tokio::spawn(async move {
            let _pool = _pool;
            if let Some(db) = session.deps.db.as_ref() {
                crate::repo::agent_repo::start_sub_agent(
                    db,
                    crate::repo::agent_repo::SubAgentStart {
                        id: &agent_id,
                        origin_session: &session.id,
                        name: "",
                        summary: "fork 自主 agent",
                        config: &cp.config,
                        initial_messages: &cp.context,
                        started_at: &crate::util::now_iso(),
                    },
                )?;
            }

            let (start_tx, start_rx) = tokio::sync::oneshot::channel();
            let run = prepared_run.spawn_after(start_rx);
            session.sub_agents.insert(
                agent_id.clone(),
                Arc::new(Mutex::new(AgentEntry {
                    runtime: Some(runtime.clone()),
                    name: String::new(),
                    summary: "fork 自主 agent".into(),
                    status: AgentMembershipState::Active,
                    last_active: std::time::Instant::now(),
                    run: Some(run),
                    transition: None,
                })),
            );
            {
                let history = session.deps.agent_message_log(&agent_id);
                session.execution.tasks.clone().spawn_with_id(
                    &agent_id,
                    crate::agent::tasks::TaskSpawn {
                        agent_id: MAIN_ACTOR.to_string(),
                        kind: crate::agent::tasks::TaskKind::sub_agent(),
                        name: String::new(),
                        summary: "fork 自主 agent".into(),
                        progress: None,
                        state_ref: None,
                        stop: Some(std::sync::Arc::new(
                            crate::agent::tasks::output_sources::SubAgentStop::new(
                                &session,
                                agent_id.clone(),
                            ),
                        )),
                        output: Some({
                            let history = history.clone();
                            std::sync::Arc::new(move |_task_id: &str| {
                                std::sync::Arc::new(
                                    crate::agent::tasks::output_sources::AgentLogSource::new(
                                        history.clone(),
                                    ),
                                )
                            })
                        }),
                    },
                );
            }
            let _ = start_tx.send(());
            main_runtime.lock().await.cancel.cancel();
            Ok(agent_id)
        })
        .await
        .map_err(|error| format!("fork 提交任务异常退出: {error}"))?
    }

    /// 空闲休眠扫描（单个会话）：Idle 且超过 timeout → 真休眠（销毁 runtime，
    /// 释放内存）。配置在 agents，对话在 agent_messages，唤醒时
    /// 从流重放。由 watchers 的定时循环调用
    pub async fn hibernate_idle_sub_agents(&self, timeout: std::time::Duration) {
        let Some(_lease) = self.work_lease().await else {
            return;
        };
        let candidates: Vec<(String, Arc<Mutex<AgentEntry>>)> = self
            .sub_agents
            .iter()
            .map(|entry| (entry.key().clone(), entry.value().clone()))
            .collect();
        for (key, entry) in candidates {
            let run = {
                let entry = entry.lock().await;
                if entry.status != AgentMembershipState::Idle
                    || entry.transition.is_some()
                    || entry.last_active.elapsed() < timeout
                {
                    continue;
                }
                entry.run.clone()
            };
            if let Some(run) = run {
                run.wait().await;
            }
            let mut entry = entry.lock().await;
            if entry.status != AgentMembershipState::Idle || entry.transition.is_some() {
                continue;
            }
            entry.status = AgentMembershipState::Hibernated;
            entry.runtime = None;
            entry.run = None;
            if let Some(db) = self.deps.db.as_ref() {
                crate::repo::agent_repo::update_status(db, &key, "hibernated", "");
            }
        }
    }

    /// 主 agent 给子 agent 派活 / 追加指令（send_to_sub_agent 主→子方向）。
    /// 透明处理三态：Active 追加指令、Idle 起执行派活、
    /// Hibernated 唤醒（从流重放重建 runtime）再派活。唤醒对上层透明
    pub async fn send_to_sub_agent(
        self: &Arc<Self>,
        agent_id: &str,
        text: &str,
    ) -> Result<(), String> {
        self.deliver_to_sub_agent(
            agent_id,
            text,
            MessageKind::User,
            MessageSender::agent(MAIN_ACTOR),
        )
        .await
    }

    pub(crate) async fn deliver_to_sub_agent(
        self: &Arc<Self>,
        agent_id: &str,
        text: &str,
        kind: MessageKind,
        sender: MessageSender,
    ) -> Result<(), String> {
        let run_lease = self
            .work_lease()
            .await
            .ok_or_else(|| "会话正在关闭，不能投递子 agent".to_string())?;
        let agent_id = self
            .resolve_agent(agent_id)
            .await
            .ok_or_else(|| format!("子 agent {agent_id} 不存在（传 id 或名字）"))?;
        let entry = self
            .sub_agents
            .get(&agent_id)
            .map(|entry| entry.value().clone())
            .ok_or_else(|| format!("子 agent {agent_id} 不存在"))?;
        let mut entry = entry.lock().await;
        if entry.transition.is_some() {
            return Err(format!("子 agent {agent_id} 正在关闭或启动"));
        }
        let status = entry.status;
        let summary = entry.summary.clone();
        let name = entry.name.clone();
        use wem_protocol::session::DeliveryMode;
        // 统一入口投递：忙则入队等边界、空闲则起一轮。不再直插上下文——
        // 直插会落进「tool_use 已落、tool_result 未落」的执行窗口，撞散配对
        let on_done = Some(self.sub_done_callback(&agent_id));
        let msg = Message::from_parts(
            sender,
            kind,
            vec![wem_protocol::message::ContentBlock::Text {
                text: text.to_string(),
            }],
        );

        let outcome = match status {
            // 运行中 / 等审批：入队，下一个 step 边界生效（steer 语义）
            AgentMembershipState::Active => {
                let Some(runtime) = entry.runtime.clone() else {
                    return Err(format!("子 agent {agent_id} 状态异常"));
                };
                AgentRuntime::deliver(
                    &runtime,
                    &self.id,
                    Delivery {
                        message: msg,
                        mode: DeliveryMode::Steer,
                        request_id: None,
                        on_done,
                        run_lease: Some(run_lease),
                        wake: true,
                    },
                )
                .await?
            }
            AgentMembershipState::Idle => {
                let Some(runtime) = entry.runtime.clone() else {
                    return Err(format!("子 agent {agent_id} 状态异常"));
                };
                AgentRuntime::deliver(
                    &runtime,
                    &self.id,
                    Delivery {
                        message: msg,
                        mode: DeliveryMode::FollowUp,
                        request_id: None,
                        on_done,
                        run_lease: Some(run_lease),
                        wake: true,
                    },
                )
                .await?
            }
            // 休眠：唤醒——从 agents 恢复配置、重放消息历史恢复窗口，
            // 再走统一入口；指令经投递写日志，不由这里预写
            AgentMembershipState::Hibernated => {
                let history = self.deps.agent_message_log(&agent_id);
                let config = self
                    .deps
                    .db
                    .as_ref()
                    .and_then(|db| crate::repo::agent_repo::get_config(db, &agent_id))
                    .ok_or_else(|| format!("子 Agent {agent_id} 缺少当前配置"))?;
                let viewed = history.effective_messages()?;
                let runtime = Arc::new(Mutex::new(
                    self.build_sub_runtime(agent_id.clone(), config, viewed)
                        .await,
                ));
                let outcome = AgentRuntime::deliver(
                    &runtime,
                    &self.id,
                    Delivery {
                        message: msg,
                        mode: DeliveryMode::FollowUp,
                        request_id: None,
                        on_done,
                        run_lease: Some(run_lease),
                        wake: true,
                    },
                )
                .await?;
                entry.runtime = Some(runtime);
                outcome
            }
            AgentMembershipState::Released => {
                return Err(format!("子 agent {agent_id} 已释放"));
            }
        };

        let started = matches!(&outcome, Delivered::Started(_));
        if let Delivered::Started(run) = outcome {
            entry.run = Some(run);
        }
        if status != AgentMembershipState::Active {
            entry.status = AgentMembershipState::Active;
            entry.last_active = std::time::Instant::now();
            self.rearm_sub_task(&agent_id, text, &name);
            if let Some(db) = self.deps.db.as_ref() {
                crate::repo::agent_repo::update_status(db, &agent_id, "running", &summary);
            }
        } else if started {
            self.rearm_sub_task(&agent_id, text, &name);
            if let Some(db) = self.deps.db.as_ref() {
                crate::repo::agent_repo::update_status(db, &agent_id, "running", &summary);
            }
        }
        Ok(())
    }

    /// 子 agent 发消息给主 agent（send_to_main 子→主方向）：
    /// 询问或通告结束。注入主 agent 上下文
    pub async fn sub_send_to_main(self: &Arc<Self>, from_id: &str, text: &str) {
        let Some(_lease) = self.work_lease().await else {
            return;
        };
        let notice = format!("[sub agent {}] {text}", self.agent_label(from_id).await);
        self.execution.tasks.notify(crate::agent::tasks::Notice {
            target_agent_id: Some(MAIN_ACTOR.to_string()),
            text: notice,
            scheduled: false,
            kind: MessageKind::SubAgent,
            sender: MessageSender::agent(from_id),
        });
    }
}

/// 子 agent 名字规范化：去首尾空白；空 = 无名（空串）。上限 32 字符——
/// 名字是单行条上的短标签，不是句子（越界的截断，不报错）
fn normalize_agent_name(raw: Option<&str>) -> String {
    crate::util::truncate_chars(raw.unwrap_or("").trim(), 32)
}
