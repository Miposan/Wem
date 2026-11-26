//! 会话对外视图：成员表查询与寻址、全景 / 快照 / 元数据投影
//!
//! 变化的理由：界面与 RPC 想看会话里有什么（成员、任务、上下文、审批挂起项）
//! 时，投影的形状会变——成员表本身不会。成员行的改写不变量在 state，这里
//! 只有读侧：快照、寻址、标签、状态归并、元数据信号。

use std::sync::Arc;

use tokio::sync::{Mutex, broadcast};

use wem_protocol::agent::config::{AgentKind, main_agent_key};
use wem_protocol::agent::context::{
    ContextEntry as SnapshotEntry, ContextEntryStats, ContextRuntime, ContextSnapshot,
    ContextTokenUsage, ContextToolDefinition, ContextToolSet,
};
use wem_protocol::agent::event::AgentRunState;
use wem_protocol::agent::pending::{PendingApprovalSnapshot, PendingQuestionSnapshot};
use wem_protocol::agent::session::{RosterEntry, SessionRoster, SessionSnapshot};
use wem_protocol::agent::snapshot::{
    AgentHistoryEntry, AgentHistoryPage, AgentSnapshot, AgentUsageSnapshot,
};

use crate::agent::context::effective_context_budget;
use crate::agent::runtime::AgentRuntime;
use crate::agent::runtime::PendingInteraction;
use crate::agent::sessions::MAIN_ACTOR;
use crate::agent::sessions::types::SnapshotError;

use crate::agent::tools::ToolRole;

use super::state::{AgentEntry, AgentTransition, Session};

/// 成员快照行：从成员表 clone 出来（id / 摘要 / runtime 句柄），
/// 读锁随收集结束释放——后续 await 不再占成员表的锁
struct MemberSnapshot {
    id: String,
    name: String,
    summary: String,
    runtime: Option<Arc<Mutex<AgentRuntime>>>,
    transition: Option<AgentTransition>,
}

impl Session {
    /// 子 agent 数量（池上限判断用）。表里除主 agent 外全是子 agent
    pub(crate) fn sub_count(&self) -> usize {
        self.sub_agents.len()
    }

    /// 全部成员的 id（主 agent 在前）。销毁时按这些键删各自的对话记录——
    /// 成员表是它们的唯一引用者
    pub(crate) fn member_ids(&self) -> Vec<String> {
        let mut ids = vec![main_agent_key(&self.id)];
        ids.extend(self.sub_agents.iter().map(|entry| entry.key().clone()));
        ids
    }

    /// 子成员快照（锁外读取的第一步）：主 agent 之外全部成员的
    /// id / 摘要 / runtime 句柄——收集完读锁即释放
    async fn sub_snapshots(&self) -> Vec<MemberSnapshot> {
        let entries: Vec<(String, Arc<Mutex<AgentEntry>>)> = self
            .sub_agents
            .iter()
            .map(|entry| (entry.key().clone(), entry.value().clone()))
            .collect();
        let mut snapshots = Vec::with_capacity(entries.len());
        for (id, entry) in entries {
            let entry = entry.lock().await;
            snapshots.push(MemberSnapshot {
                id,
                name: entry.name.clone(),
                summary: entry.summary.clone(),
                runtime: entry.runtime.clone(),
                transition: entry.transition,
            });
        }
        snapshots
    }

    /// 把「id 或名字」解析成成员表里的规范 id（寻址点统一入口：
    /// send_to_sub_agent 主→子、release_agent、task_terminate）。id 命中优先；
    /// 否则按名字唯一匹配；都没有返回 None。主 agent 无名，只能按 "main" 命中
    pub(super) async fn resolve_agent(&self, needle: &str) -> Option<String> {
        if needle == MAIN_ACTOR {
            return Some(MAIN_ACTOR.to_string());
        }
        if self.sub_agents.contains_key(needle) {
            return Some(needle.to_string());
        }
        if needle.is_empty() {
            return None;
        }
        let entries: Vec<(String, Arc<Mutex<AgentEntry>>)> = self
            .sub_agents
            .iter()
            .map(|entry| (entry.key().clone(), entry.value().clone()))
            .collect();
        for (id, entry) in entries {
            let entry = entry.lock().await;
            if !entry.name.is_empty() && entry.name == needle {
                return Some(id);
            }
        }
        None
    }

    /// 子 Agent 展示名在会话内是否已被占用。空名字表示无名，不参与冲突。
    pub(crate) async fn sub_agent_name_taken(&self, name: &str) -> bool {
        if name.is_empty() {
            return false;
        }
        let entries: Vec<Arc<Mutex<AgentEntry>>> = self
            .sub_agents
            .iter()
            .map(|entry| entry.value().clone())
            .collect();
        for entry in entries {
            if entry.lock().await.name == name {
                return true;
            }
        }
        false
    }

    /// 成员的展示标签：有名用「名字」，无名回退 id。通知文案用
    pub(super) async fn agent_label(&self, agent_id: &str) -> String {
        if agent_id == MAIN_ACTOR {
            return MAIN_ACTOR.to_string();
        }
        let Some(entry) = self.sub_agents.get(agent_id).map(|e| e.value().clone()) else {
            return agent_id.to_string();
        };
        let name = entry.lock().await.name.clone();
        if name.is_empty() {
            agent_id.to_string()
        } else {
            format!("「{name}」")
        }
    }

    pub(super) async fn sub_runtimes(&self) -> Vec<Arc<Mutex<AgentRuntime>>> {
        let entries: Vec<Arc<Mutex<AgentEntry>>> = self
            .sub_agents
            .iter()
            .map(|entry| entry.value().clone())
            .collect();
        let mut runtimes = Vec::with_capacity(entries.len());
        for entry in entries {
            if let Some(runtime) = entry.lock().await.runtime.clone() {
                runtimes.push(runtime);
            }
        }
        runtimes
    }

    // ─── 元数据信号与工具面变化 ───────────────────

    pub fn subscribe_metadata(&self) -> broadcast::Receiver<String> {
        self.metadata_tx.subscribe()
    }

    pub(crate) fn signal_metadata(&self) {
        let _ = self.metadata_tx.send(self.id.clone());
    }

    /// 工具目录变化进入本 Session 的元数据通道；Session 移出内存后任务退出。
    pub(crate) fn watch_tool_changes(self: &Arc<Self>) {
        let mut changes = self.deps.tools.subscribe_changes();
        let session = Arc::downgrade(self);
        tokio::spawn(async move {
            loop {
                match changes.recv().await {
                    Ok(_) => {
                        let Some(session) = session.upgrade() else {
                            break;
                        };
                        session.signal_metadata();
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                }
            }
        });
    }

    // ─── 全景与快照投影 ─────────────────────────

    pub async fn agent_history(
        &self,
        agent_id: &str,
        cursor: Option<&str>,
        limit: usize,
    ) -> Result<AgentHistoryPage, SnapshotError> {
        let log = if agent_id == MAIN_ACTOR {
            self.agent_message_log()
        } else {
            self.deps.agent_message_log(agent_id)
        };
        log.history_page(cursor, limit)
            .map_err(SnapshotError::Storage)
    }

    /// 组装下一次 Step 的只读上下文预览。
    pub async fn context_snapshot(&self, agent_id: &str) -> Result<ContextSnapshot, String> {
        let (runtime, tool_role) = if agent_id == MAIN_ACTOR {
            (self.runtime(), ToolRole::Main)
        } else {
            let entry = self
                .sub_agents
                .get(agent_id)
                .map(|entry| entry.value().clone())
                .ok_or_else(|| format!("agent {agent_id} 不存在"))?;
            let runtime = entry
                .lock()
                .await
                .runtime
                .clone()
                .ok_or_else(|| format!("agent {agent_id} 当前没有运行时"))?;
            (runtime, ToolRole::SubAgent)
        };
        let (agent_config, context_manager) = {
            let runtime = runtime.lock().await;
            (runtime.config.clone(), runtime.context_manager.clone())
        };
        let (model, model_window) = {
            let registry = self
                .deps
                .models
                .read()
                .unwrap_or_else(|error| error.into_inner());
            let model = if agent_config.model.is_empty() {
                registry.default_model().to_string()
            } else {
                agent_config.model.clone()
            };
            let model_window = registry.context_budget(&model);
            (model, model_window)
        };
        let context_budget = {
            let limits = self
                .deps
                .context_limits
                .read()
                .unwrap_or_else(|error| error.into_inner());
            effective_context_budget(
                if agent_id == MAIN_ACTOR {
                    AgentKind::Main
                } else {
                    AgentKind::Sub
                },
                model_window,
                &limits,
            )
        };
        let cm = context_manager.lock().await;
        let user_context = cm.user_context().clone();
        let preview = cm
            .preview(crate::agent::context::PreviewRequest {
                user_context,
                agent_config,
                tools: self.deps.tools.clone(),
                tool_role,
                context_budget,
            })
            .await?;
        let mut messages = Vec::new();
        let entries = preview
            .context
            .entries
            .iter()
            .cloned()
            .map(|entry| match entry {
                crate::agent::context::ContextEntry::System(content) => {
                    SnapshotEntry::System(content)
                }
                crate::agent::context::ContextEntry::ToolSet(tool_set) => {
                    SnapshotEntry::ToolSet(ContextToolSet {
                        generation: tool_set.generation(),
                        deferred_sources: tool_set.deferred_source_ids().to_vec(),
                        tools: tool_set
                            .defs()
                            .iter()
                            .map(|tool| ContextToolDefinition {
                                name: tool.name.clone(),
                                description: tool.description.clone(),
                                input_schema: tool.input_schema.clone(),
                            })
                            .collect(),
                    })
                }
                crate::agent::context::ContextEntry::Runtime { initial, content } => {
                    SnapshotEntry::Runtime(ContextRuntime { initial, content })
                }
                crate::agent::context::ContextEntry::Hook(message) => SnapshotEntry::Hook(message),
                crate::agent::context::ContextEntry::Message(message) => {
                    messages.push(message.clone());
                    SnapshotEntry::Message(message)
                }
            })
            .collect();
        let environment_count = preview
            .context
            .entries
            .iter()
            .filter(|entry| {
                entry.context_type() == wem_protocol::agent::context::ContextType::Environment
            })
            .count();
        let index = crate::agent::message_index::MessageIndex::from_messages(&messages);
        Ok(ContextSnapshot {
            session_id: self.id.clone(),
            agent_id: agent_id.to_string(),
            model,
            entries,
            stats: ContextEntryStats {
                environment_count,
                message_count: index.message_count,
                message_by_kind: index.by_kind.into_iter().collect(),
                message_by_sender: index.by_sender.into_iter().collect(),
            },
            tokens: ContextTokenUsage {
                system: preview.usage.system_tokens,
                tools: preview.usage.tools_tokens,
                runtime: preview.usage.runtime_tokens,
                hooks: preview.usage.hooks_tokens,
                messages: preview.usage.messages_tokens,
                total: preview.usage.used,
                budget: preview.usage.max,
                tools_over_budget: preview.usage.tools_over_budget,
            },
            compact: preview.usage.compact,
            last_usage: preview.usage.last_usage,
            recent_usage: preview.usage.recent_usage,
        })
    }

    /// 构造可订阅的 Agent 快照。历史来自 AgentMessageLog，而不是模型上下文窗口。
    pub async fn agent_snapshot(
        &self,
        agent_id: &str,
        cursor: Option<&str>,
        limit: usize,
    ) -> Result<AgentSnapshot, SnapshotError> {
        let history = self.agent_history(agent_id, cursor, limit).await?;
        let (kind, parent, name, summary, runtime) = if agent_id == MAIN_ACTOR {
            (
                AgentKind::Main,
                None,
                self.main_agent.name.clone(),
                self.main_agent.summary.clone(),
                Some(self.runtime()),
            )
        } else {
            let entry = self
                .sub_agents
                .get(agent_id)
                .map(|entry| entry.value().clone())
                .ok_or_else(|| SnapshotError::NotFound(format!("agent {agent_id}")))?;
            let entry = entry.lock().await;
            (
                AgentKind::Sub,
                Some(MAIN_ACTOR.to_string()),
                entry.name.clone(),
                entry.summary.clone(),
                entry.runtime.clone(),
            )
        };

        let stream = self
            .agent_stream(agent_id)
            .await
            .ok_or_else(|| SnapshotError::NotFound(format!("agent {agent_id} 的事件流")))?;
        let (config, run_state, context_usage, pending_approval, pending_question) =
            if let Some(runtime) = runtime.as_ref() {
                // 先读运行时、放锁，再单独锁上下文管理器：压缩会在 cm 锁内跨网络
                // await（最长 120s），若这里持着 runtime 锁等 cm，start_chat /
                // abort / 通知注入会一起卡住
                let (config, run_state, cm, pending_approval, pending_question) = {
                    let rt = runtime.lock().await;
                    let (pending_approval, pending_question) = match &rt.pending_interaction {
                        Some(PendingInteraction::Approval(p)) => (
                            Some(PendingApprovalSnapshot {
                                approval_id: p.approval_id.clone(),
                                tool_name: p.tool_name.clone(),
                                args: p.args.clone(),
                                message: p.message.clone(),
                                reason: p.reason.clone(),
                                suggestions: p.suggestions.clone(),
                            }),
                            None,
                        ),
                        Some(PendingInteraction::Question(q)) => (
                            None,
                            Some(PendingQuestionSnapshot {
                                questions: q.questions.clone(),
                                auto_resolution_ms: q.auto_resolution_ms,
                            }),
                        ),
                        None => (None, None),
                    };
                    (
                        rt.config.clone(),
                        rt.state,
                        rt.context_manager.clone(),
                        pending_approval,
                        pending_question,
                    )
                };
                let snap = cm.lock().await.snapshot();
                (
                    config,
                    run_state,
                    AgentUsageSnapshot {
                        input_tokens: snap.last_usage.input_tokens,
                        output_tokens: snap.last_usage.output_tokens,
                        cached_input_tokens: snap.last_usage.cached_input_tokens,
                        cache_creation_input_tokens: snap.last_usage.cache_creation_input_tokens,
                        context_used: snap.used,
                        context_max: snap.max,
                    },
                    pending_approval,
                    pending_question,
                )
            } else {
                let config = self
                    .deps
                    .db
                    .as_ref()
                    .and_then(|db| crate::repo::agent_repo::get_config(db, agent_id))
                    .unwrap_or_default();
                (
                    config,
                    AgentRunState::Idle,
                    AgentUsageSnapshot::default(),
                    None,
                    None,
                )
            };
        let last_run = history.entries.iter().rev().find_map(|entry| match entry {
            AgentHistoryEntry::RunEnded { run, .. } => Some(run.clone()),
            _ => None,
        });
        Ok(AgentSnapshot {
            session_id: self.id.clone(),
            agent_id: agent_id.to_string(),
            kind,
            parent,
            name,
            summary,
            // 休眠就是这个字段为 None：运行时一释放，就没有状态可读
            run_state: runtime.is_some().then_some(run_state),
            config,
            history,
            stream_epoch: stream.epoch().to_string(),
            last_seq: stream.last_seq(),
            resumed_from: None,
            pending_approval,
            pending_question,
            usage: context_usage,
            last_run,
        })
    }

    /// 会话全景：成员表（子 agent）+ 统一任务表（后台命令）
    pub async fn roster(&self) -> SessionRoster {
        // 快照后锁外读状态：成员表的读锁不跨 await（跨了会堵住同分片的
        // 写操作——spawn / complete / cancel 全排队）
        let main_runtime = self.runtime();
        let snapshot = self.sub_snapshots().await;
        // 每个 agent 名下仍在跑的后台任务数：runtime 状态为 Idle 但还有任务在跑，
        // 与真正空闲是两回事——休眠判定与界面展示都靠它区分
        let mut running_tasks: std::collections::HashMap<String, u32> =
            std::collections::HashMap::new();
        for task in self.execution.tasks.list() {
            if matches!(task.status, crate::agent::tasks::TaskStatus::Running) {
                *running_tasks.entry(task.agent_id.clone()).or_default() += 1;
            }
        }
        let (main_status, main_config_model) = {
            let rt = main_runtime.lock().await;
            (rt.state.as_str().to_string(), rt.config.model.clone())
        };
        let main_model = self.effective_model(&main_config_model);
        let mut sub_agents = Vec::new();
        for m in snapshot {
            // 状态与模型同源：有运行时在 rt 锁内一次取齐；休眠成员（runtime
            // 已销毁）状态由 None 直接表达，模型从持久层读——唤醒路径读的
            // 也是这份配置，界面显示与真正生效必须是同一份
            let (runtime_status, config_model) = match &m.runtime {
                Some(rt) => {
                    let rt = rt.lock().await;
                    (rt.state.as_str().to_string(), rt.config.model.clone())
                }
                None => ("hibernated".to_string(), self.stored_agent_model(&m.id)),
            };
            // 在途的取消/释放压过运行时状态：它描述的正是「即将结束」
            let status = match m.transition {
                Some(AgentTransition::Cancel) => "cancelling".to_string(),
                Some(AgentTransition::Release) => "releasing".to_string(),
                None => runtime_status,
            };
            let owned = running_tasks.get(&m.id).copied().unwrap_or(0);
            sub_agents.push(RosterEntry {
                id: m.id.clone(),
                agent_id: Some(m.id),
                name: m.name,
                summary: m.summary,
                status,
                model: self.effective_model(&config_model),
                running_tasks: owned,
            });
        }
        let roster = SessionRoster {
            main_agent: RosterEntry {
                id: MAIN_ACTOR.to_string(),
                agent_id: Some(MAIN_ACTOR.to_string()),
                name: String::new(),
                summary: main_status.clone(),
                status: main_status,
                model: main_model,
                running_tasks: running_tasks.get(MAIN_ACTOR).copied().unwrap_or(0),
            },
            sub_agents,
            tasks: self
                .execution
                .tasks
                .list_active()
                .into_iter()
                .map(|r| RosterEntry {
                    status: r.status.label(),
                    id: r.id.clone(),
                    agent_id: Some(r.agent_id.clone()),
                    // 名字是域（shell / 来源 id），摘要是这条命令本身；
                    // 内部 kind（background-command）不进界面文案
                    name: r.kind.display_name(),
                    summary: r.summary.clone(),
                    // 后台命令不跑模型：这里是「这一行没有模型」的如实留空
                    model: String::new(),
                    running_tasks: 0,
                })
                .collect(),
        };
        // 占用摘要写回上下文管理器：环境采集在组装链路里看不到会话成员，
        // 这份摘要由它带进环境层（一变就走尾部增量，不打断对话）
        let (used, max) = self.sub_pool_usage();
        let summary = if used == 0 {
            String::new()
        } else {
            let hibernated = self
                .sub_agents
                .iter()
                .filter(|e| {
                    e.value()
                        .try_lock()
                        .map(|entry| entry.runtime.is_none())
                        .unwrap_or(false)
                })
                .count();
            let mut text = format!("{used}/{max}");
            if hibernated > 0 {
                text.push_str(&format!("（{hibernated} hibernated）"));
            }
            text
        };
        // 只在拿得到锁时写：roster 是高频调用（每次元数据推送都会走），
        // 为了一行环境摘要去排运行时的锁不值得——错过这轮，下一轮补上
        if let Ok(runtime) = self.runtime().try_lock() {
            let cm = runtime.context_manager.clone();
            drop(runtime);
            if let Ok(mut cm) = cm.try_lock() {
                cm.set_agent_roster(summary);
            }
        }
        roster
    }

    /// 配置里的 model 字段 → 实际生效的模型名。空串落默认的判据只在
    /// registry::resolve_window 一处；roster 交给界面的是真实模型名，
    /// 不是可能为空的原始配置值
    fn effective_model(&self, config_model: &str) -> String {
        let registry = self.deps.models.read().unwrap_or_else(|e| e.into_inner());
        registry.resolve_window(config_model).0.to_string()
    }

    /// 休眠成员的模型从持久层读：runtime 已销毁，agents 表里的配置就是它的
    /// 全部状态（唤醒路径读的也是这同一份）
    fn stored_agent_model(&self, agent_id: &str) -> String {
        self.deps
            .db
            .as_ref()
            .and_then(|db| crate::repo::agent_repo::get_config(db, agent_id))
            .map(|config| config.model)
            .unwrap_or_default()
    }

    /// 完整会话快照：Session 元数据 + 主 Agent 的原子快照。
    pub async fn snapshot(&self) -> Result<SessionSnapshot, SnapshotError> {
        let main_agent = self.agent_snapshot(MAIN_ACTOR, None, 100).await?;
        Ok(SessionSnapshot {
            session_id: self.id.clone(),
            folder: self.folder.clone(),
            roster: self.roster().await,
            queued_inputs: self.queued_inputs().await,
            tools_generation: self.deps.tools.generation(),
            main_agent,
        })
    }

    /// Session 元数据订阅的当前投影。
    pub async fn metadata(&self) -> wem_protocol::agent::session::SessionMetadataNotification {
        wem_protocol::agent::session::SessionMetadataNotification {
            session_id: self.id.clone(),
            roster: self.roster().await,
            queued_inputs: self.queued_inputs().await,
            tools_generation: self.deps.tools.generation(),
        }
    }
}

#[cfg(test)]
mod tests {
    use wem_protocol::agent::config::AgentConfig;

    use crate::agent::sessions::manager::{SessionManager, SessionManagerConfig};

    /// 会话快照带运行时配置：快照读的是「会话当前在用的模型」（set_model 改的
    /// 就是这个字段），客户端据此恢复——而不必依赖全局默认
    #[tokio::test]
    async fn session_snapshot_carries_current_model() {
        let mgr = SessionManager::new();
        let id = mgr
            .create_session(AgentConfig {
                model: "m-a".into(),
                ..Default::default()
            })
            .expect("create session");
        let snap = mgr.session_snapshot(&id).await.expect("会话应可快照");
        assert_eq!(snap.main_agent.config.model, "m-a");
        // 运行期改配置（等价 set_model 的效果）→ 快照跟着变
        mgr.get_session(&id)
            .unwrap()
            .runtime()
            .lock()
            .await
            .config
            .model = "m-b".into();
        let snap = mgr.session_snapshot(&id).await.unwrap();
        assert_eq!(snap.main_agent.config.model, "m-b");
    }

    #[tokio::test]
    async fn agent_snapshot_lifecycle_is_derived_from_runtime() {
        let mgr = SessionManager::new();
        let id = mgr
            .create_session(AgentConfig::default())
            .expect("create session");
        mgr.get_session(&id)
            .unwrap()
            .runtime()
            .lock()
            .await
            .set_state(wem_protocol::agent::event::AgentRunState::Running);

        let snapshot = mgr
            .agent_snapshot(&id, "main", None, 10)
            .await
            .expect("main snapshot");
        assert_eq!(
            snapshot.run_state,
            Some(wem_protocol::agent::event::AgentRunState::Running)
        );
    }

    #[tokio::test]
    async fn session_snapshot_carries_roster_and_queue() {
        let mgr = SessionManager::new();
        let id = mgr
            .create_session(AgentConfig::default())
            .expect("create session");
        let runtime = mgr.get_session(&id).unwrap().runtime();
        runtime.lock().await.enqueue(
            crate::agent::runtime::DeliveryTiming::NextTurn,
            "q1".into(),
            wem_protocol::agent::message::Message::user("queued"),
            wem_protocol::agent::run::InboundSource::User,
        );

        let view = mgr.session_snapshot(&id).await.expect("会话应有读模型");
        assert_eq!(view.session_id, id);
        assert_eq!(view.roster.main_agent.id, "main");
        assert_eq!(view.queued_inputs.len(), 1);
        assert_eq!(view.queued_inputs[0].text, "queued");
    }

    #[tokio::test]
    async fn agent_snapshot_recovers_history_and_terminal_fact() {
        let mgr = SessionManager::with_db(
            crate::repo::init_memory_db(),
            SessionManagerConfig::default(),
            crate::agent::provider::ModelRegistry::empty(),
            crate::agent::tools::ToolRegistry::new(),
            crate::agent::hooks::HookEngine::new(Vec::new()),
        );
        let id = mgr
            .create_session(AgentConfig::default())
            .expect("create session");
        let session = mgr.get_session(&id).unwrap();
        let log = session.agent_message_log();
        log.append(&wem_protocol::agent::message::Message::user("hello"))
            .unwrap();
        log.write(&crate::agent::ledger::HistoryWrite::RunEnded {
            run: wem_protocol::agent::run::RunEnded {
                outcome: wem_protocol::agent::run::RunOutcome::Failed,
                error: Some("boom".into()),
                at: "2026-11-12T00:00:00Z".into(),
            },
        })
        .unwrap();

        let snapshot = mgr
            .agent_snapshot(&id, "main", None, 20)
            .await
            .expect("main snapshot");
        assert_eq!(snapshot.history.entries.len(), 2);
        assert_eq!(
            snapshot.last_run.unwrap().outcome,
            wem_protocol::agent::run::RunOutcome::Failed
        );
    }
}
