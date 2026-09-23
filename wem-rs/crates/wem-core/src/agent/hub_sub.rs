//! Hub 子 agent 扩展 — 出生 / 落定 / 通知注入 / 终止 / 通信
//!
//! 设计见 docs/agent-loop/05-background-execution.md。
//! 子 agent 与主 agent 同型（AgentRuntime + ContextManager + AgentLoop），
//! 差异只在出生（config 继承 + 专用 prompt）、输出端（存档 + 自己的通道）、
//! 落定（通知注入主 agent 上下文）。

use std::sync::Arc;

use tokio::sync::Mutex;
use wem_protocol::context::ViewedMessage;
use wem_protocol::message::{Message, Role};
use wem_protocol::session::MessageSource;

use crate::agent::context::ContextManager;
use crate::agent::runtime::loop_runner::{AgentLoop, PersistFn};
use crate::agent::runtime::SubAgentEntry;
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
        let running = sub_registry.iter()
            .filter(|e| e.value().status == "running")
            .count();
        let max = *self.max_sub_agents.read().expect("max_sub_agents lock poisoned");
        if running >= max {
            return Err(format!(
                "已达子 agent 并发上限（{}/{}）：先等待现有任务完成或用 cancel_agent 终止一个",
                running, max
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
        let cancel = runtime.lock().await.cancel.clone();

        // 输出端：自己的事件通道（泵带 agent_id 转发全局）+ 存档 persist
        let (event_tx, _) = tokio::sync::broadcast::channel(256);
        self.session_manager
            .spawn_sub_agent_event_pump(session_id, &agent_id, &event_tx);
        let persist_fn: PersistFn = self.sub_agent_persist_fn();

        // 登记：内存注册表 + agents 表
        let started_at = crate::util::now_iso();
        let summary = crate::util::truncate_chars(task.trim(), 80);
        if let Some(db) = self.session_manager.db() {
            crate::repo::agent_repo::insert_running(
                &db, &agent_id, session_id, MAIN_ACTOR, &summary, &started_at,
            );
        }
        sub_registry.insert(agent_id.clone(), SubAgentEntry {
            runtime: runtime.clone(),
            context_manager: context_manager.clone(),
            summary,
            status: "running".into(),
        });

        // 起 loop：跑完即落定（无触发消息——任务已在初始上下文）。
        // 第一个参数（AgentLoop 的 session_id 字段）传 agent_id——子 agent 的
        // 全部落流（LoopStart/End、消息）都走存档 persist，键就是它；
        // 传父会话 id 会把存档写错键（agent_log 永远查不到）
        let loop_runner = AgentLoop::new(
            agent_id.clone(),
            Some(agent_id.clone()),
            self.registry.clone(),
            self.tools.clone(),
            event_tx,
            cancel,
            persist_fn,
            context_manager.clone(),
            self.main_permission(session_id).await,
            self.hooks.clone(),
            self.stats.clone(),
            runtime,
            Some(self.control()),
        );
        let hub = self.clone();
        let sid = session_id.to_string();
        let aid = agent_id.clone();
        tokio::spawn(async move {
            let outcome = loop_runner.run(String::new()).await;
            let status = match &outcome {
                Ok(()) => "done",
                Err(_) => "failed",
            };
            hub.settle_sub_agent(&sid, &aid, status, &context_manager).await;
        });
        Ok(agent_id)
    }

    /// 子 agent 落定：登记收尾（表 + 内存状态）+ 通知注入主 agent 上下文。
    /// status：done / failed（cancelled 走 cancel 路径，这里只处理自然落定）。
    /// 守卫：注册表状态已非 running（如被 cancel 提前标了 cancelled）就跳过——
    /// 取消分支的 run() 返回 Ok(())，闭包会以 "done" 调到这里，不拦会
    /// 覆盖 cancelled 并给主 agent 发一条假的"已完成"通知
    pub async fn settle_sub_agent(
        self: &Arc<Self>,
        session_id: &str,
        agent_id: &str,
        status: &str,
        cm: &Arc<Mutex<ContextManager>>,
    ) {
        let Some(session) = self.session_manager.get_session(session_id) else { return };
        let sub_registry = session.runtime().lock().await.sub_agents.clone();
        {
            let Some(entry) = sub_registry.get(agent_id) else { return };
            if entry.value().status != "running" {
                return; // 已被 cancel / 二次落定处理，不覆盖
            }
        }
        // 摘要 = 最后一条 assistant 文本的尾部（没有则提示无输出）
        let summary = {
            let cm = cm.lock().await;
            cm.context().iter().rev()
                .find(|v| v.message.role == wem_protocol::message::Role::Assistant)
                .and_then(|v| v.message.text_content().map(str::to_string))
                .map(|t| crate::util::truncate_chars(t.trim(), 400))
                .unwrap_or_else(|| "(无文本输出)".into())
        };
        if let Some(db) = self.session_manager.db() {
            crate::repo::agent_repo::settle(
                &db, agent_id, status, &summary, &crate::util::now_iso(),
            );
        }
        if let Some(mut entry) = sub_registry.get_mut(agent_id) {
            entry.value_mut().status = status.to_string();
        }
        // 通知注入主 agent：摘要 + agent_id（细节用 agent_log 读）
        let notice = format!("[sub agent {agent_id} 完成（{status}）] {summary}");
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

    /// 终止子 agent（cancel_agent 的内部实现）：取消当前 loop + 标记 cancelled。
    /// loop 的取消分支会走 settle 流程吗？——不会（那是自然落定路径），
    /// 所以这里直接完成全部落定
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
        if entry.value().status != "running" {
            return Err(format!("子 agent {agent_id} 已结束（{}）", entry.value().status));
        }
        // 取消当前 loop（loop 退出后其 spawn 闭包走 settle 的 failed 路径；
        // cancelled 标记在这里先落，settle 的 done/failed 会被表约束跳过？
        // 不——直接取消后闭包会以 Err/Ok 退出。为了状态正确，这里把内存
        // 与表都标 cancelled，settle 闭包发现已非 running 就跳过覆盖）
        entry.value().runtime.lock().await.cancel.cancel();
        if let Some(db) = self.session_manager.db() {
            crate::repo::agent_repo::settle(
                &db, agent_id, "cancelled", "被主 agent 终止", &crate::util::now_iso(),
            );
        }
        if let Some(mut e) = sub_registry.get_mut(agent_id) {
            e.value_mut().status = "cancelled".into();
        }
        Ok(())
    }

    /// 主 agent 给运行中的子 agent 追加指令（send_to_agent 主→子方向）。
    /// 检查 AgentState 而非注册表 status——status 在 settle 时才更新，
    /// loop 已退出的窗口期 status 仍是 running，会静默丢消息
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
        let Some(entry) = sub_registry.get(agent_id) else {
            return Err(format!("子 agent {agent_id} 不存在"));
        };
        // 状态门：AgentState 非 Running/WaitingApproval 说明 loop 已退，
        // 指令会进一个再也没人读的上下文——明确拒绝而非假成功
        {
            let rt = entry.value().runtime.lock().await;
            if !matches!(rt.state, wem_protocol::event::AgentState::Running
                | wem_protocol::event::AgentState::WaitingApproval) {
                return Err(format!("子 agent {agent_id} 已结束（{}），无法追加指令", entry.value().status));
            }
        }
        // 存档 + 子上下文（来源 User：主 agent 是子的任务发起者）
        let msg = Message::user(text.to_string());
        if let Some(db) = self.session_manager.db() {
            crate::repo::agent_repo::append_event(
                &db, agent_id, MAIN_ACTOR,
                &SessionEvent::Message { message: msg.clone(), source: Some(MessageSource::User) },
            );
        }
        entry.value().context_manager.lock().await
            .append_message(msg, Some(MessageSource::User));
        drop(entry);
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

    /// 子 agent 的存档 persist（写 agent_events 表；无 DB 时丢弃）
    fn sub_agent_persist_fn(&self) -> PersistFn {
        let db = self.session_manager.db();
        Arc::new(move |_sid: &str, actor: &str, event: SessionEvent| {
            // 子 agent 的 persist 约定：第一个参数传 agent_id（AgentLoop 的
            // session_id 字段对子 agent 而言就是它自己的流）
            if let Some(db) = &db {
                crate::repo::agent_repo::append_event(db, _sid, actor, &event);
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
                        lines.push(format!("[{}] {} — {}", e.key(), e.value().status, e.value().summary));
                    }
                }
            }
        }
        if lines.is_empty() { None } else { Some(lines.join("\n")) }
    }

    async fn cancel_sub_agent(&self, session_id: &str, agent_id: &str) -> Result<(), String> {
        AgentHub::cancel_sub_agent(&self.0, session_id, agent_id).await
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
        let _ = session_id; // agent_id 全局唯一，无需会话限定
        let db = self.0.session_manager.db()?;
        let events = crate::repo::agent_repo::tail_events(&db, agent_id, n);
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
