//! 会话对外视图：成员表查询与寻址、全景 / 快照 / 元数据投影
//!
//! 变化的理由：界面与 RPC 想看会话里有什么（成员、任务、上下文、审批挂起项）
//! 时，投影的形状会变——成员表本身不会。成员行的改写不变量在 state，这里
//! 只有读侧：快照、寻址、标签、状态归并、元数据信号。

use std::sync::Arc;

use tokio::sync::{Mutex, broadcast};

use wem_protocol::settings::main_agent_key;
use wem_protocol::wire::agent::context::ContextTokenUsage;
use wem_protocol::wire::agent::event::{AgentRunState, QuestionOption, UserQuestion};
use wem_protocol::wire::agent::kind::{AgentKind, MAIN_AGENT_ID};
use wem_protocol::wire::agent::pending::{PendingApprovalSnapshot, PendingQuestionSnapshot};
use wem_protocol::wire::agent::run::QueuedInput;
use wem_protocol::wire::agent::session::{RosterEntry, SessionRoster};
use wem_protocol::wire::agent::snapshot::AgentUsageSnapshot;

use wem_protocol::wire::agent::config::AgentConfig;
use wem_protocol::wire::agent::run::RunEnded;

use crate::agent::context::{ContextStats, ContextView, effective_context_budget};
use crate::agent::runtime::AgentRuntime;
use crate::agent::runtime::PendingInteraction;
use crate::agent::sessions::history::{HistoryEntry, HistoryPage};
use crate::agent::sessions::types::SnapshotError;

use crate::agent::tools::ToolRole;

use super::state::{AgentEntry, AgentTransition, Session};

// ─── 内核侧读模型 ───────────────────────────────────────────
//
// 出线用的 AgentSnapshot / SessionSnapshot 住在 wem-protocol，由 daemon 从这里
// 投影过去：形状一致是刻意的（界面看到的样子不因内核怎么存而变），差别只有
// 消息——这里带的是账本消息。resumed_from 不在这里：那是订阅续传的事，属于
// 出线那一刻才知道的事实，由 daemon 填。

/// 一个成员的完整可恢复状态（内核形状）。
pub struct AgentView {
    pub session_id: String,
    pub agent_id: String,
    pub kind: AgentKind,
    pub parent: Option<String>,
    pub name: String,
    pub summary: String,
    /// 运行状态；None = 休眠（运行时已释放，无状态可读）
    pub run_state: Option<AgentRunState>,
    pub config: AgentConfig,
    pub history: HistoryPage,
    pub stream_epoch: String,
    pub last_seq: u64,
    pub pending_approval: Option<PendingApprovalSnapshot>,
    pub pending_question: Option<PendingQuestionSnapshot>,
    pub usage: AgentUsageSnapshot,
    pub last_run: Option<RunEnded>,
}

/// 会话的完整读模型（内核形状）：主 agent 的快照里历史带着账本消息。
pub struct SessionView {
    pub session_id: String,
    pub folder: Option<String>,
    pub roster: SessionRoster,
    pub queued_inputs: Vec<QueuedInput>,
    pub tools_generation: u64,
    pub main_agent: AgentView,
}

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
        if needle == MAIN_AGENT_ID {
            return Some(MAIN_AGENT_ID.to_string());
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
        if agent_id == MAIN_AGENT_ID {
            return MAIN_AGENT_ID.to_string();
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
    ) -> Result<HistoryPage, SnapshotError> {
        let log = if agent_id == MAIN_AGENT_ID {
            self.agent_message_log()
        } else {
            self.deps.agent_message_log(agent_id)
        };
        log.history_page(cursor, limit)
            .map_err(SnapshotError::Storage)
    }

    /// 组装下一次 Step 的只读上下文预览。
    pub async fn context_view(&self, agent_id: &str) -> Result<ContextView, String> {
        let (runtime, tool_role) = if agent_id == MAIN_AGENT_ID {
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
            let (model, model_window) = registry.resolve_window(&agent_config.model);
            (model.to_string(), model_window)
        };
        let context_budget = {
            let limits = self
                .deps
                .context_limits
                .read()
                .unwrap_or_else(|error| error.into_inner());
            effective_context_budget(
                if agent_id == MAIN_AGENT_ID {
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
        let crate::agent::context::ContextPreview { context, usage } = cm
            .preview(crate::agent::context::PreviewRequest {
                user_context,
                agent_config,
                tools: self.deps.tools.clone(),
                tool_role,
                context_budget,
            })
            .await?;
        // 统计口径与条目同源：环境项按条目分类数，消息按索引数（kind / sender 两轴）
        let mut messages = Vec::new();
        for entry in &context.entries {
            if let crate::agent::context::ContextEntry::Message(message) = entry {
                messages.push(message.clone());
            }
        }
        let environment_count = context
            .entries
            .iter()
            .filter(|entry| entry.context_type() == crate::agent::context::ContextType::Environment)
            .count();
        let index = crate::agent::message_index::MessageIndex::from_messages(&messages);
        Ok(ContextView {
            model,
            entries: context.entries,
            stats: ContextStats {
                environment_count,
                message_count: index.message_count,
                by_kind: index.by_kind.into_iter().collect(),
                by_sender: index.by_sender.into_iter().collect(),
            },
            tokens: ContextTokenUsage {
                system: usage.system_tokens,
                tools: usage.tools_tokens,
                runtime: usage.runtime_tokens,
                hooks: usage.hooks_tokens,
                messages: usage.messages_tokens,
                total: usage.used,
                budget: usage.max,
                tools_over_budget: usage.tools_over_budget,
            },
            compact: usage.compact,
            last_usage: usage.last_usage,
            recent_usage: usage.recent_usage,
        })
    }

    /// 构造可订阅的 Agent 快照。历史来自 AgentMessageLog，而不是模型上下文窗口。
    pub async fn agent_snapshot(
        &self,
        agent_id: &str,
        cursor: Option<&str>,
        limit: usize,
    ) -> Result<AgentView, SnapshotError> {
        let history = self.agent_history(agent_id, cursor, limit).await?;
        let (kind, parent, name, summary, runtime) = if agent_id == MAIN_AGENT_ID {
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
                Some(MAIN_AGENT_ID.to_string()),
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
                                questions: q.questions.iter().map(question_view).collect(),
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
            HistoryEntry::RunEnded { run, .. } => Some(run.clone()),
            _ => None,
        });
        Ok(AgentView {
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
            if !task.status.is_terminal() {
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
                id: MAIN_AGENT_ID.to_string(),
                agent_id: Some(MAIN_AGENT_ID.to_string()),
                name: String::new(),
                summary: main_status.clone(),
                status: main_status,
                model: main_model,
                running_tasks: running_tasks.get(MAIN_AGENT_ID).copied().unwrap_or(0),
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
    pub async fn snapshot(&self) -> Result<SessionView, SnapshotError> {
        let main_agent = self.agent_snapshot(MAIN_AGENT_ID, None, 100).await?;
        Ok(SessionView {
            session_id: self.id.clone(),
            folder: self.folder.clone(),
            roster: self.roster().await,
            queued_inputs: self.queued_inputs().await,
            tools_generation: self.deps.tools.generation(),
            main_agent,
        })
    }

    /// Session 元数据订阅的当前投影。
    pub async fn metadata(
        &self,
    ) -> wem_protocol::wire::agent::session::SessionMetadataNotification {
        wem_protocol::wire::agent::session::SessionMetadataNotification {
            session_id: self.id.clone(),
            roster: self.roster().await,
            queued_inputs: self.queued_inputs().await,
            tools_generation: self.deps.tools.generation(),
        }
    }
}

// ─── 提问的快照投影 ─────────────────────────────────────────
//
// 快照这一面还没搬进 daemon 的投影：挂起提问随成员快照出线，先在这里就地转
// 一次。搬快照那一波，这份函数跟着进 daemon。

fn question_view(question: &crate::agent::question::Question) -> UserQuestion {
    UserQuestion {
        id: question.id.clone(),
        header: question.header.clone(),
        question: question.question.clone(),
        detail: question.detail.clone(),
        options: question
            .options
            .iter()
            .map(|option| QuestionOption {
                label: option.label.clone(),
                description: option.description.clone(),
            })
            .collect(),
        multi_select: question.multi_select,
    }
}

#[cfg(test)]
mod tests {
    use wem_protocol::wire::agent::config::AgentConfig;

    use crate::agent::sessions::registry::{SessionRegistry, SessionRegistryConfig};

    /// 会话快照带运行时配置：快照读的是「会话当前在用的模型」（set_model 改的
    /// 就是这个字段），客户端据此恢复——而不必依赖全局默认
    #[tokio::test]
    async fn session_snapshot_carries_current_model() {
        let mgr = SessionRegistry::new();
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
        let mgr = SessionRegistry::new();
        let id = mgr
            .create_session(AgentConfig::default())
            .expect("create session");
        mgr.get_session(&id)
            .unwrap()
            .runtime()
            .lock()
            .await
            .set_state(wem_protocol::wire::agent::event::AgentRunState::Running);

        let snapshot = mgr
            .agent_snapshot(&id, "main", None, 10)
            .await
            .expect("main snapshot");
        assert_eq!(
            snapshot.run_state,
            Some(wem_protocol::wire::agent::event::AgentRunState::Running)
        );
    }

    #[tokio::test]
    async fn session_snapshot_carries_roster_and_queue() {
        let mgr = SessionRegistry::new();
        let id = mgr
            .create_session(AgentConfig::default())
            .expect("create session");
        let runtime = mgr.get_session(&id).unwrap().runtime();
        runtime.lock().await.enqueue(
            crate::agent::runtime::DeliveryTiming::NextTurn,
            "q1".into(),
            crate::agent::ledger::LedgerMessage::user("queued"),
            wem_protocol::wire::agent::run::InboundSource::User,
        );

        let view = mgr.session_snapshot(&id).await.expect("会话应有读模型");
        assert_eq!(view.session_id, id);
        assert_eq!(view.roster.main_agent.id, "main");
        assert_eq!(view.queued_inputs.len(), 1);
        assert_eq!(view.queued_inputs[0].text, "queued");
    }

    #[tokio::test]
    async fn agent_snapshot_recovers_history_and_terminal_fact() {
        let mgr = SessionRegistry::with_db(
            crate::repo::init_memory_db(),
            SessionRegistryConfig::default(),
            wem_provider::ModelRegistry::empty(),
            crate::agent::tools::ToolRegistry::new(),
            crate::agent::hooks::HookEngine::new(Vec::new()),
        );
        let id = mgr
            .create_session(AgentConfig::default())
            .expect("create session");
        let session = mgr.get_session(&id).unwrap();
        let log = session.agent_message_log();
        log.append(&crate::agent::ledger::LedgerMessage::user("hello"))
            .unwrap();
        log.write(&crate::agent::ledger::HistoryWrite::RunEnded {
            run: wem_protocol::wire::agent::run::RunEnded {
                outcome: wem_protocol::wire::agent::run::RunOutcome::Failed,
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
            wem_protocol::wire::agent::run::RunOutcome::Failed
        );
    }
}
