//! Hub 子 agent 扩展 — 出生 / 落定 / 通知注入 / 终止 / 通信
//!
//! 设计见 docs/agent-loop/05-background-execution.md。
//! 子 agent 与主 agent 同型（AgentRuntime + ContextManager + AgentLoop），
//! 差异只在出生（config 继承 + 专用 prompt）、输出端（存档 + 自己的通道）、
//! 落定（通知注入主 agent 上下文）。

use std::sync::Arc;

use tokio::sync::Mutex;
use wem_protocol::context::ViewedMessage;
use wem_protocol::event::AgentState;
use wem_protocol::message::{Message, Role};
use wem_protocol::session::{AgentConfig, MessageSource};

use crate::agent::context::ContextManager;
use crate::agent::permission::PermissionEngine;
use crate::agent::runtime::loop_runner::{AgentLoop, PersistFn};
use crate::agent::runtime::{AgentKind, AgentRuntime, SubAgentEntry};
use crate::agent::session::MAIN_ACTOR;
use crate::agent::session::events::SessionEvent;

use super::hub::AgentHub;

/// 子 agent 并发上限默认值（hub 构造用；reload_config 可改）
pub const DEFAULT_MAX_SUB_AGENTS: usize = 4;

/// 派发类工具名——子 agent 的默认工具集里排除（树状不生图）
pub(crate) const DISPATCH_TOOLS: &[&str] = &["spawn_agent", "fork_current"];

impl AgentHub {
    /// 派发一个子 agent（spawn_agent 工具的内部实现）。
    /// 异步：立即返回 agent_id，子 agent 的 loop 在后台跑。
    /// 任务指令作为初始上下文注入（source=User——对子 agent 来说主 agent 就是任务发起者）
    pub async fn spawn_sub_agent(
        self: &Arc<Self>,
        session_id: &str,
        task: &str,
        tools_override: Option<Vec<String>>,
    ) -> Result<String, String> {
        let Some(session) = self.session_manager.get_session(session_id) else {
            return Err("会话不存在".into());
        };
        // 并发上限：满则报错，主 agent 据此收敛（等待 / 自己干 / 终止某个）。
        // 注册表挂主 runtime：锁内克隆句柄，锁外遍历（DashMap 自并发，不挤主锁）
        let agent_id = format!("sub-{}", uuid::Uuid::new_v4().simple());
        let main_runtime = session.runtime();
        let (sub_registry, mut config) = {
            let rt = main_runtime.lock().await;
            (rt.sub_agents.clone(), rt.config.clone())
        };
        // 池上限：待机 + 运行 + 休眠都占名额，到顶需先释放一个（鼓励主动释放）
        let total = sub_registry.len();
        let max = *self.max_sub_agents.read().expect("max_sub_agents lock poisoned");
        if total >= max {
            return Err(format!(
                "子 agent 池已满（{total}/{max}）：先释放一个不再需要的子 agent 再新建"
            ));
        }
        // 工具集：显式指定用指定的；缺省继承主 agent。两条路都要剔除派发类
        // ——树状不生图是不变量，不受显式指定影响
        config.allowed_tools = match tools_override {
            Some(mut t) if !t.is_empty() => {
                t.retain(|name| !DISPATCH_TOOLS.contains(&name.as_str()));
                t
            }
            _ => {
                let mut inherited = config.allowed_tools.clone();
                inherited.retain(|t| !DISPATCH_TOOLS.contains(&t.as_str()));
                inherited
            }
        };
        // 专用 system prompt：身份段写明子 agent 职责，工具/环境段组装时自动追加
        config.system_prompt_override = Some(
            crate::agent::context::sub_agent_identity_section(MAIN_ACTOR, task),
        );

        // 初始上下文 = 任务指令
        let initial_context = vec![ViewedMessage::new(Message::user(task.to_string()), Some(MessageSource::User))];
        let runtime = crate::agent::runtime::AgentRuntime::new_sub(
            agent_id.clone(),
            MAIN_ACTOR.to_string(),
            session_id.to_string(),
            config,
            self.session_manager.global_policy(),
            initial_context,
            session.session_cancel.clone(),
        );
        let context_manager = runtime.context_manager.clone();
        let runtime = Arc::new(Mutex::new(runtime));

        // 子 agent 流的 Meta 事件（config 入流：唤醒时从流恢复 config，
        // 与主 agent 的物化同构——无需 checkpoint 存 config）
        let meta_config = runtime.lock().await.config.clone();
        self.sub_agent_append(&agent_id, MAIN_ACTOR, &SessionEvent::Meta {
            workspace: session.workspace.clone(),
            main_agent: meta_config,
        });

        // 登记：内存注册表 + agents 表
        let started_at = crate::util::now_iso();
        let summary = crate::util::truncate_chars(task.trim(), 80);
        if let Some(db) = self.session_manager.db() {
            crate::repo::agent_repo::insert_running(
                &db, &agent_id, session_id, MAIN_ACTOR, &summary, &started_at,
            );
        }
        sub_registry.insert(agent_id.clone(), SubAgentEntry {
            runtime: Some(runtime.clone()),
            summary,
            status: AgentState::Running,
            last_active: std::time::Instant::now(),
        });

        // 起 loop：跑完回待机（无触发消息——任务已在初始上下文）。
        // spawn 继承主 agent 权限句柄（运行时规则随主 agent 走）
        let permission = self.main_permission(session_id).await;
        self.spawn_sub_loop(session_id, &agent_id, &runtime, &context_manager, permission).await;
        Ok(agent_id)
    }

    /// 给子 agent 起一个 loop（spawn 出生 / 派活 / 唤醒后复用）。
    /// 跑完闭包统一走 complete_sub_agent 回待机。
    /// 第一个参数（AgentLoop 的 session_id 字段）传 agent_id——子 agent 的
    /// 全部落流都走存档 persist，键就是它（传父会话 id 会把存档写错键）
    async fn spawn_sub_loop(
        self: &Arc<Self>,
        session_id: &str,
        agent_id: &str,
        runtime: &Arc<Mutex<AgentRuntime>>,
        context_manager: &Arc<Mutex<ContextManager>>,
        permission: Arc<Mutex<PermissionEngine>>,
    ) {
        let (event_tx, _) = tokio::sync::broadcast::channel(256);
        self.session_manager
            .spawn_sub_agent_event_pump(session_id, agent_id, &event_tx);
        let persist_fn: PersistFn = self.sub_agent_persist_fn();
        let cancel = runtime.lock().await.cancel.clone();
        let loop_runner = AgentLoop::new(
            agent_id.to_string(),
            Some(agent_id.to_string()),
            self.registry.clone(),
            self.tools.clone(),
            event_tx,
            cancel,
            persist_fn,
            context_manager.clone(),
            permission,
            self.hooks.clone(),
            self.stats.clone(),
            runtime.clone(),
            Some(self.control()),
        );
        let hub = self.clone();
        let sid = session_id.to_string();
        let aid = agent_id.to_string();
        let cm = context_manager.clone();
        tokio::spawn(async move {
            let _ = loop_runner.run(String::new()).await;
            hub.complete_sub_agent(&sid, &aid, &cm).await;
        });
    }

    /// 子 agent 完成一轮任务：回待机（Idle），不落定。池语义下子 agent 是
    /// 持久执行体，干完等下次派活，空闲超时才休眠——这里只更新状态与摘要。
    /// 守卫：状态已非 Running（被取消 / 释放处理）就跳过，不覆盖
    pub async fn complete_sub_agent(
        self: &Arc<Self>,
        session_id: &str,
        agent_id: &str,
        cm: &Arc<Mutex<ContextManager>>,
    ) {
        let Some(session) = self.session_manager.get_session(session_id) else { return };
        let sub_registry = session.runtime().lock().await.sub_agents.clone();
        {
            let Some(entry) = sub_registry.get(agent_id) else { return };
            if entry.value().status != AgentState::Running {
                return; // 已被取消 / 释放处理，不覆盖
            }
        }
        // 摘要 = 最后一条 assistant 文本的尾部（没有则提示无输出）
        let summary = {
            let cm = cm.lock().await;
            cm.context().iter().rev()
                .find(|v| v.message.role == Role::Assistant)
                .and_then(|v| v.message.text_content().map(str::to_string))
                .map(|t| crate::util::truncate_chars(t.trim(), 400))
                .unwrap_or_else(|| "(无文本输出)".into())
        };
        if let Some(mut entry) = sub_registry.get_mut(agent_id) {
            let rt = entry.value_mut().runtime.clone();
            entry.value_mut().status = AgentState::Idle;
            entry.value_mut().last_active = std::time::Instant::now();
            drop(entry);
            // loop 收尾设了 Completed，这里覆盖回 Idle（子 agent 的常态是待机）
            if let Some(rt) = rt {
                rt.lock().await.set_state(AgentState::Idle);
            }
        }
        // 持久登记更新为待机（状态列随生命周期走，不再是终态）
        if let Some(db) = self.session_manager.db() {
            crate::repo::agent_repo::update_status(&db, agent_id, "idle", &summary);
        }
        // 通知主 agent：干完一轮转入待机（细节用 agent_log 读）
        let notice = format!("[sub agent {agent_id} 完成，转入待机] {summary}");
        self.inject_and_start(session_id, &notice, MessageSource::SubAgent).await;
    }

    /// 注入消息到主 agent 上下文并按需启动 loop。
    /// 忙（Running/WaitingApproval）：只注入——下一个 step 边界看到（steer 语义）。
    /// 空闲：注入 + 起新 loop（无触发消息模式）。这是所有非用户输入的
    /// 统一入口（子 agent 落定 / 汇报 / bash 完成）
    pub async fn inject_and_start(
        self: &Arc<Self>,
        session_id: &str,
        text: &str,
        source: MessageSource,
    ) {
        let Some(session) = self.session_manager.get_session(session_id) else { return };
        let runtime = session.runtime();
        // 一个动作两步：persist 落 session 流 + append 进主 agent 上下文
        let msg = Message::user(text.to_string());
        self.session_manager.append_session_event(
            session_id,
            "system",
            SessionEvent::Message { message: msg.clone(), source: Some(source) },
        );
        let (cm, was_idle) = {
            let mut rt = runtime.lock().await;
            let idle = !matches!(rt.state, wem_protocol::event::AgentState::Running
                | wem_protocol::event::AgentState::WaitingApproval);
            rt.context_manager.lock().await.append_message(msg, Some(source));
            if idle {
                rt.set_state(wem_protocol::event::AgentState::Running);
                rt.cancel = tokio_util::sync::CancellationToken::new();
            }
            (rt.context_manager.clone(), idle)
        };
        if !was_idle {
            return; // 忙：只注入，不打断
        }
        // 空闲：起新 loop 消化注入（无触发消息）
        let event_tx = session.event_sender();
        let cancel = runtime.lock().await.cancel.clone();
        let permission = self.main_permission(session_id).await;
        let persist_fn = self.main_persist_fn();
        let loop_runner = AgentLoop::new(
            session_id.to_string(),
            None,
            self.registry.clone(),
            self.tools.clone(),
            event_tx,
            cancel,
            persist_fn,
            cm,
            permission,
            self.hooks.clone(),
            self.stats.clone(),
            runtime,
            Some(self.control()),
        );
        tokio::spawn(async move {
            if let Err(e) = loop_runner.run(String::new()).await {
                tracing::error!("注入触发的 loop 出错: {e}");
            }
        });
    }

    /// 中止子 agent 当前任务（cancel_agent 的内部实现）：取消 loop，回待机。
    /// 不释放——子 agent 保留，可再次派活。提前标 Idle，loop 退出闭包调
    /// complete 时守卫跳过，不覆盖这里的待机标记
    pub async fn cancel_sub_agent(
        self: &Arc<Self>,
        session_id: &str,
        agent_id: &str,
    ) -> Result<(), String> {
        let Some(session) = self.session_manager.get_session(session_id) else {
            return Err("会话不存在".into());
        };
        let sub_registry = session.runtime().lock().await.sub_agents.clone();
        let Some(entry) = sub_registry.get(agent_id) else {
            return Err(format!("子 agent {agent_id} 不存在"));
        };
        if entry.value().status != AgentState::Running {
            return Err(format!("子 agent {agent_id} 未在运行（{:?}）", entry.value().status));
        }
        if let Some(rt) = entry.value().runtime.as_ref() {
            rt.lock().await.cancel.cancel();
        }
        if let Some(mut e) = sub_registry.get_mut(agent_id) {
            e.value_mut().status = AgentState::Idle;
            e.value_mut().last_active = std::time::Instant::now();
        }
        if let Some(db) = self.session_manager.db() {
            crate::repo::agent_repo::update_status(&db, agent_id, "idle", "被主 agent 中止");
        }
        Ok(())
    }

    /// 释放子 agent（release_agent 工具）：完全删除——移出注册表、删存档与
    /// checkpoint、删登记。腾出池名额
    pub async fn release_sub_agent(
        self: &Arc<Self>,
        session_id: &str,
        agent_id: &str,
    ) -> Result<(), String> {
        let Some(session) = self.session_manager.get_session(session_id) else {
            return Err("会话不存在".into());
        };
        let sub_registry = session.runtime().lock().await.sub_agents.clone();
        let Some(entry) = sub_registry.get(agent_id) else {
            return Err(format!("子 agent {agent_id} 不存在"));
        };
        // 运行中的先取消 loop，再移除（loop 退出闭包 complete 会发现条目已删，安全返回）
        if entry.value().status == AgentState::Running
            && let Some(rt) = entry.value().runtime.as_ref() {
                rt.lock().await.cancel.cancel();
            }
        sub_registry.remove(agent_id);
        if let Some(db) = self.session_manager.db() {
            crate::repo::agent_repo::delete_agent(&db, agent_id);
        }
        Ok(())
    }

    /// fork 当前主 agent 到后台（fork_current 工具）：克隆主 runtime 成子 agent
    /// （保留上下文与权限的运行时状态），主 agent 让出前台（cancel 当前 loop 回空闲）
    pub async fn fork_current(self: &Arc<Self>, session_id: &str) -> Result<String, String> {
        let Some(session) = self.session_manager.get_session(session_id) else {
            return Err("会话不存在".into());
        };
        let main_runtime = session.runtime();
        let agent_id = format!("sub-{}", uuid::Uuid::new_v4().simple());
        let sub_registry = main_runtime.lock().await.sub_agents.clone();
        let max = *self.max_sub_agents.read().expect("max_sub_agents lock poisoned");
        if sub_registry.len() >= max {
            return Err(format!("子 agent 池已满（{}/{}）：先释放一个再 fork", sub_registry.len(), max));
        }
        // 克隆主 runtime 状态，改身份成子 agent（id/parent/kind），
        // 并剔除派发工具——树状不生图是不变量，fork 的子 agent 也不能再派
        let mut cp = main_runtime.lock().await.checkpoint().await;
        cp.id = agent_id.clone();
        cp.parent = Some(MAIN_ACTOR.to_string());
        cp.kind = AgentKind::Sub;
        cp.config.allowed_tools.retain(|t| !DISPATCH_TOOLS.contains(&t.as_str()));
        let restored = AgentRuntime::from_checkpoint(cp, session.session_cancel.clone());
        let context_manager = restored.context_manager.clone();
        let runtime = Arc::new(Mutex::new(restored));
        // 登记 + 注册
        let started_at = crate::util::now_iso();
        if let Some(db) = self.session_manager.db() {
            crate::repo::agent_repo::insert_running(
                &db, &agent_id, session_id, MAIN_ACTOR, "fork 自主 agent", &started_at,
            );
        }
        sub_registry.insert(agent_id.clone(), SubAgentEntry {
            runtime: Some(runtime.clone()),
            summary: "fork 自主 agent".into(),
            status: AgentState::Running,
            last_active: std::time::Instant::now(),
        });
        // 起子 loop
        let permission = runtime.lock().await.permission.clone();
        self.spawn_sub_loop(session_id, &agent_id, &runtime, &context_manager, permission).await;
        // 主 agent 让出：cancel 当前 loop，收尾回空闲接新输入
        main_runtime.lock().await.cancel.cancel();
        Ok(agent_id)
    }

    /// 子 agent 空闲扫描：Idle 且超过 idle_timeout → 真休眠（销毁 runtime，
    /// 释放内存）。状态在 session_events 流（session_id = agent_id），唤醒时
    /// 从流重放。daemon 启动时 spawn 此循环。扫描周期取超时 1/3（下限 30s、
    /// 上限 300s）——换出是低频维护，不需要高精度
    pub async fn watch_sub_agent_idle(self: Arc<Self>) {
        loop {
            let timeout = *self.idle_timeout_secs.read().expect("idle_timeout_secs lock poisoned");
            let scan = (timeout / 3).clamp(30, 300);
            tokio::time::sleep(std::time::Duration::from_secs(scan)).await;
            let timeout_dur = std::time::Duration::from_secs(timeout);
            for session in self.session_manager.all_sessions() {
                let subs = session.runtime().lock().await.sub_agents.clone();
                for sub in subs.iter() {
                    let (status, last_active) = {
                        let e = sub.value();
                        (e.status.clone(), e.last_active)
                    };
                    if status != AgentState::Idle || last_active.elapsed() < timeout_dur {
                        continue;
                    }
                    // 真休眠：销毁 runtime 对象（None 释放内存）。loop 已结束，
                    // runtime 的 Arc 只有注册表持有，置 None 即真正 drop
                    if let Some(mut e) = subs.get_mut(sub.key()) {
                        e.value_mut().status = AgentState::Hibernated;
                        e.value_mut().runtime = None;
                    }
                    if let Some(db) = self.session_manager.db() {
                        crate::repo::agent_repo::update_status(&db, sub.key(), "hibernated", "");
                    }
                }
            }
        }
    }

    /// 主 agent 给子 agent 派活 / 追加指令（send_to_agent 主→子方向）。
    /// 透明处理三态：Running 追加指令、Idle 起 loop 派活、
    /// Hibernated 唤醒（restore checkpoint）再派活。唤醒对上层透明
    pub async fn send_to_sub_agent(
        self: &Arc<Self>,
        session_id: &str,
        agent_id: &str,
        text: &str,
    ) -> Result<(), String> {
        let Some(session) = self.session_manager.get_session(session_id) else {
            return Err("会话不存在".into());
        };
        let sub_registry = session.runtime().lock().await.sub_agents.clone();
        let status = {
            let entry = sub_registry.get(agent_id)
                .ok_or_else(|| format!("子 agent {agent_id} 不存在"))?;
            entry.value().status.clone()
        };
        // 事件入流（来源 User：主 agent 是子的任务发起者）
        let msg = Message::user(text.to_string());
        self.sub_agent_append(agent_id, MAIN_ACTOR, &SessionEvent::Message { message: msg.clone(), source: Some(MessageSource::User) });

        match status {
            // 运行中：追加指令，loop 下一轮看到（steer 语义）
            AgentState::Running | AgentState::WaitingApproval => {
                if let Some(entry) = sub_registry.get(agent_id)
                    && let Some(rt) = entry.value().runtime.as_ref() {
                        rt.lock().await.context_manager.lock().await.append_message(msg, Some(MessageSource::User));
                    }
            }
            // 待机：派活——注入 + 起 loop
            AgentState::Idle => {
                let Some(runtime) = sub_registry.get(agent_id).and_then(|e| e.value().runtime.clone()) else {
                    return Err(format!("子 agent {agent_id} 状态异常"));
                };
                let cm = runtime.lock().await.context_manager.clone();
                cm.lock().await.append_message(msg, Some(MessageSource::User));
                if let Some(mut e) = sub_registry.get_mut(agent_id) {
                    e.value_mut().status = AgentState::Running;
                    e.value_mut().last_active = std::time::Instant::now();
                }
                let permission = runtime.lock().await.permission.clone();
                self.spawn_sub_loop(session_id, agent_id, &runtime, &cm, permission).await;
            }
            // 休眠：唤醒——从 session_events 流重放（Meta 恢复 config + derive 恢复 context）重建 runtime
            AgentState::Hibernated => {
                let (config, viewed) = {
                    let db = self.session_manager.db().ok_or_else(|| "无 DB".to_string())?;
                    let conn = crate::repo::init::lock_db(&db);
                    let events = crate::repo::session_repo::load_events(&conn, agent_id).map_err(|e| e.to_string())?;
                    let mut config = AgentConfig::default();
                    for r in &events {
                        if let SessionEvent::Meta { main_agent, .. } = &r.event {
                            config = main_agent.clone();
                        }
                    }
                    let viewed = crate::repo::session_repo::derive_messages(&conn, agent_id).unwrap_or_default();
                    (config, viewed)
                };
                let restored = AgentRuntime::new_sub(
                    agent_id.to_string(),
                    MAIN_ACTOR.to_string(),
                    session_id.to_string(),
                    config,
                    self.session_manager.global_policy(),
                    viewed,
                    session.session_cancel.clone(),
                );
                let runtime = Arc::new(Mutex::new(restored));
                let cm = runtime.lock().await.context_manager.clone();
                cm.lock().await.append_message(msg, Some(MessageSource::User));
                if let Some(mut e) = sub_registry.get_mut(agent_id) {
                    e.value_mut().runtime = Some(runtime.clone());
                    e.value_mut().status = AgentState::Running;
                    e.value_mut().last_active = std::time::Instant::now();
                }
                let permission = runtime.lock().await.permission.clone();
                self.spawn_sub_loop(session_id, agent_id, &runtime, &cm, permission).await;
            }
            _ => {
                return Err(format!("子 agent {agent_id} 状态异常（{:?}）", status));
            }
        }
        Ok(())
    }

    /// 子 agent 发消息给主 agent（send_to_agent 子→主方向）：
    /// 询问或通告结束。注入主 agent 上下文（无上限——计数已取消）
    pub async fn sub_send_to_main(
        self: &Arc<Self>,
        session_id: &str,
        from_id: &str,
        text: &str,
    ) {
        let notice = format!("[sub agent {from_id}] {text}");
        self.inject_and_start(session_id, &notice, MessageSource::SubAgent).await;
    }

    /// 子 agent 的事件写入：session_events 表（session_id = agent_id），
    /// 与主 agent 共用一条真相流，读取按 agent_id 过滤
    fn sub_agent_append(&self, agent_id: &str, actor: &str, event: &SessionEvent) {
        let Some(db) = self.session_manager.db() else { return };
        let conn = crate::repo::init::lock_db(&db);
        let now = crate::util::now_iso();
        if let Err(e) = crate::repo::session_repo::append(&conn, agent_id, Some(actor), event, &now) {
            tracing::warn!("子 agent 事件落流失败: {e}");
        }
    }

    /// 子 agent 的 persist（写 session_events；无 DB 时丢弃）
    fn sub_agent_persist_fn(&self) -> PersistFn {
        let db = self.session_manager.db();
        Arc::new(move |_sid: &str, actor: &str, event: SessionEvent| {
            // 子 agent 的 persist 约定：第一个参数传 agent_id（AgentLoop 的
            // session_id 字段对子 agent 而言就是它自己的流），入 session_events
            let Some(db) = db.as_ref() else { return };
            let conn = crate::repo::init::lock_db(db);
            let now = crate::util::now_iso();
            if let Err(e) = crate::repo::session_repo::append(&conn, _sid, Some(actor), &event, &now) {
                tracing::warn!("子 agent 事件落流失败: {e}");
            }
        })
    }

    /// 主 agent 的 persist（写 session_events）
    fn main_persist_fn(&self) -> PersistFn {
        let sm = self.session_manager.clone();
        Arc::new(move |id: &str, actor: &str, event: SessionEvent| {
            sm.append_session_event(id, actor, event);
        })
    }

    /// 主 agent 的权限引擎句柄
    async fn main_permission(&self, session_id: &str) -> Arc<Mutex<crate::agent::permission::PermissionEngine>> {
        let Some(session) = self.session_manager.get_session(session_id) else {
            return Arc::new(Mutex::new(crate::agent::permission::PermissionEngine::new(std::path::Path::new(""))));
        };
        session.runtime().lock().await.permission.clone()
    }
}

// ─── AgentControl 实现（agent_ops 工具的回调面）────────────────

/// hub 的 AgentControl adapter。独立 struct 而非直接 impl AgentHub：
/// AgentLoop 持 Arc<dyn AgentControl>，若直接用 Arc<AgentHub> 会在
/// hub ↔ loop 间形成引用环语义（虽然 Arc 循环靠 drop 顺序不炸，
/// adapter 更清晰——控制面是 hub 的一个投影）
struct HubControl(Arc<AgentHub>);

#[async_trait::async_trait]
impl crate::agent::tools::agent_ops::AgentControl for HubControl {
    async fn spawn_sub_agent(
        &self,
        session_id: &str,
        task: &str,
        tools: Option<Vec<String>>,
    ) -> Result<String, String> {
        AgentHub::spawn_sub_agent(&self.0, session_id, task, tools).await
    }

    fn list_sub_agents(&self, session_id: &str) -> Option<String> {
        // 表是完整名单（含重启前的历史）；内存注册表只补表没有的
        // （登记落库失败的极端窗口）。重启后内存空、表还在——只查内存
        // 会让历史子 agent 全部消失
        let db = self.0.session_manager.db()?;
        let rows = crate::repo::agent_repo::list_by_session(&db, session_id);
        let session = self.0.session_manager.get_session(session_id);
        let max = *self.0.max_sub_agents.read().expect("max_sub_agents lock poisoned");
        let mut lines: Vec<String> = rows.iter()
            .map(|row| format!("[{}] {} — {}", row.id, row.status, row.summary))
            .collect();
        if let Some(s) = &session {
            // 子 agent 注册表挂主 runtime（克隆句柄后锁外遍历）
            if let Ok(rt) = s.runtime().try_lock() {
                let subs = rt.sub_agents.clone();
                drop(rt);
                for e in subs.iter() {
                    if !rows.iter().any(|r| r.id == *e.key()) {
                        lines.push(format!("[{}] {:?} — {}", e.key(), e.value().status, e.value().summary));
                    }
                }
                // 占用提示：池是稀缺资源，鼓励主动释放不再需要的子 agent
                lines.insert(0, format!("池占用 {}/{}（满了要先 release_agent 才能 spawn/fork）", subs.len(), max));
            }
        }
        if lines.is_empty() { None } else { Some(lines.join("\n")) }
    }

    async fn cancel_sub_agent(&self, session_id: &str, agent_id: &str) -> Result<(), String> {
        AgentHub::cancel_sub_agent(&self.0, session_id, agent_id).await
    }

    async fn release_sub_agent(&self, session_id: &str, agent_id: &str) -> Result<(), String> {
        AgentHub::release_sub_agent(&self.0, session_id, agent_id).await
    }

    async fn fork_current(&self, session_id: &str) -> Result<String, String> {
        AgentHub::fork_current(&self.0, session_id).await
    }

    /// 双向路由：目标是 main → 子发回主；否则主发给子
    async fn send_message(
        &self,
        session_id: &str,
        from_id: &str,
        target_id: &str,
        message: &str,
    ) -> Result<(), String> {
        if target_id == "main" {
            AgentHub::sub_send_to_main(&self.0, session_id, from_id, message).await;
            Ok(())
        } else {
            AgentHub::send_to_sub_agent(&self.0, session_id, target_id, message).await
        }
    }

    fn agent_log_tail(&self, session_id: &str, agent_id: &str, n: usize) -> Option<String> {
        let _ = session_id; // agent_id 即流的 session_id，全局唯一
        let db = self.0.session_manager.db()?;
        let conn = crate::repo::init::lock_db(&db);
        let events = crate::repo::session_repo::tail_events(&conn, agent_id, n);
        if events.is_empty() { return None; }
        let lines: Vec<String> = events.iter().map(|ev| {
            match ev {
                SessionEvent::Message { message, .. } => {
                    let role = match message.role { Role::User => "user", Role::Assistant => "assistant", Role::System => "system" };
                    match message.text_content() {
                        Some(t) if !t.trim().is_empty() => format!("{role}: {}", crate::util::truncate_chars(t.trim(), 400)),
                        _ => format!("{role}: (tool call / non-text)"),
                    }
                }
                SessionEvent::LoopStart { .. } => "— loop start —".to_string(),
                SessionEvent::LoopEnd { reason, .. } => format!("— loop end ({reason:?}) —"),
                SessionEvent::CompactBoundary { .. } => "— compact —".to_string(),
                _ => format!("— {} —", ev.type_name()),
            }
        }).collect();
        Some(lines.join("\n"))
    }
}

impl AgentHub {
    /// 控制面投影（构造 AgentLoop 时注入）
    pub(crate) fn control(self: &Arc<Self>) -> Arc<dyn crate::agent::tools::agent_ops::AgentControl> {
        Arc::new(HubControl(self.clone()))
    }
}
