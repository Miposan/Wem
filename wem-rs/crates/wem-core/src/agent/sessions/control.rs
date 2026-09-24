//! SessionControl — AgentControl 的实现（工具回调面 → 路由到会话）
//!
//! 工具执行时只有 session_id 字符串；这里做 id → 会话的解析，具体的池
//! 操作在 Session（subagent.rs）。依赖倒置：tools 域只认 AgentControl 面，
//! 不依赖会话域具体类型。持有会话集合的共享句柄（与 SessionManager 同源），
//! 构造期即可建立，无循环依赖

use std::sync::Arc;

use async_trait::async_trait;
use dashmap::DashMap;

use super::session::Session;

/// 工具回调路由（ExecContext.control 的实现体）
pub(crate) struct SessionControl(pub(crate) Arc<DashMap<String, Arc<Session>>>);

fn session_of(map: &DashMap<String, Arc<Session>>, id: &str) -> Option<Arc<Session>> {
    map.get(id).map(|e| e.value().clone())
}

#[async_trait]
impl crate::agent::tools::agent_ops::AgentControl for SessionControl {
    async fn spawn_sub_agent(
        &self,
        session_id: &str,
        task: &str,
        tools: Option<Vec<String>>,
    ) -> Result<String, String> {
        let s = session_of(&self.0, session_id).ok_or_else(|| "会话不存在".to_string())?;
        s.spawn_sub_agent(task, tools).await
    }

    async fn list_sub_agents(&self, session_id: &str) -> Option<String> {
        let s = session_of(&self.0, session_id)?;
        s.list_sub_agents().await
    }

    async fn cancel_sub_agent(&self, session_id: &str, agent_id: &str) -> Result<(), String> {
        let s = session_of(&self.0, session_id).ok_or_else(|| "会话不存在".to_string())?;
        s.cancel_sub_agent(agent_id).await
    }

    async fn release_sub_agent(&self, session_id: &str, agent_id: &str) -> Result<(), String> {
        let s = session_of(&self.0, session_id).ok_or_else(|| "会话不存在".to_string())?;
        s.release_sub_agent(agent_id).await
    }

    async fn fork_current(&self, session_id: &str) -> Result<String, String> {
        let s = session_of(&self.0, session_id).ok_or_else(|| "会话不存在".to_string())?;
        s.fork_current().await
    }

    async fn send_message(
        &self,
        session_id: &str,
        from_id: &str,
        target_id: &str,
        message: &str,
    ) -> Result<(), String> {
        let s = session_of(&self.0, session_id).ok_or_else(|| "会话不存在".to_string())?;
        if target_id == super::MAIN_ACTOR {
            // 子 → 主：询问或通告结束（注入主 agent 上下文）
            s.sub_send_to_main(from_id, message).await;
            Ok(())
        } else {
            // 主 → 子：追加指令（Running 追加 / Idle 派活 / Hibernated 唤醒）
            s.send_to_sub_agent(target_id, message).await
        }
    }

    async fn agent_log_tail(&self, session_id: &str, agent_id: &str, n: usize) -> Option<String> {
        let s = session_of(&self.0, session_id)?;
        s.agent_log_tail(agent_id, n).await
    }
}
