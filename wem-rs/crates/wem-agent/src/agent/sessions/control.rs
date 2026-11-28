//! SessionControl — AgentControl 的实现（工具回调面 → 路由到会话）
//!
//! 工具执行时只有 session_id 字符串；这里做 id → 会话的解析，具体的池
//! 操作在 Session（subagents.rs）。依赖倒置：tools 域只认 AgentControl 面，
//! 不依赖会话域具体类型。持有会话集合的共享句柄（与 SessionRegistry 同源），
//! 构造期即可建立，无循环依赖

use std::sync::Arc;

use async_trait::async_trait;
use dashmap::DashMap;

use super::session::Session;

/// 工具回调路由：按 session_id 把 AgentControl 调用转给 Session。
pub(crate) struct SessionControl(pub(crate) Arc<DashMap<String, Arc<Session>>>);

fn session_of(map: &DashMap<String, Arc<Session>>, id: &str) -> Option<Arc<Session>> {
    map.get(id).map(|e| e.value().clone())
}

#[async_trait]
impl super::agent_tools::AgentControl for SessionControl {
    async fn spawn_sub_agent(
        &self,
        session_id: &str,
        task: &str,
        tools: Option<Vec<String>>,
        name: Option<String>,
    ) -> Result<String, String> {
        let s = session_of(&self.0, session_id).ok_or_else(|| "会话不存在".to_string())?;
        s.spawn_sub_agent(task, tools, name).await
    }

    async fn release_sub_agent(&self, session_id: &str, agent_id: &str) -> Result<(), String> {
        let s = session_of(&self.0, session_id).ok_or_else(|| "会话不存在".to_string())?;
        s.release_sub_agent(agent_id).await
    }

    async fn spawn_copy_agent(
        &self,
        session_id: &str,
        task: &str,
        tools: Option<Vec<String>>,
        name: Option<String>,
    ) -> Result<String, String> {
        let s = session_of(&self.0, session_id).ok_or_else(|| "会话不存在".to_string())?;
        s.spawn_copy_agent(task, tools, name).await
    }

    async fn fork_current(&self, session_id: &str) -> Result<String, String> {
        let s = session_of(&self.0, session_id).ok_or_else(|| "会话不存在".to_string())?;
        s.fork_current().await
    }

    async fn send_to_sub_agent(
        &self,
        session_id: &str,
        target_id: &str,
        message: &str,
    ) -> Result<(), String> {
        let s = session_of(&self.0, session_id).ok_or_else(|| "会话不存在".to_string())?;
        s.send_to_sub_agent(target_id, message).await
    }

    async fn send_to_main(
        &self,
        session_id: &str,
        from_id: &str,

        message: &str,
    ) -> Result<(), String> {
        let s = session_of(&self.0, session_id).ok_or_else(|| "会话不存在".to_string())?;
        if from_id == wem_protocol::wire::agent::kind::MAIN_AGENT_ID {
            return Err("主 agent 不能使用 send_to_main".to_string());
        }
        s.sub_send_to_main(from_id, message).await
    }

    async fn set_source_enabled(
        &self,
        session_id: &str,
        agent_id: &str,
        source_id: &str,
        enabled: bool,
    ) -> Result<(), String> {
        let s = session_of(&self.0, session_id).ok_or_else(|| "会话不存在".to_string())?;
        s.set_source_enabled(agent_id, source_id, enabled).await
    }

    /// 列出子 agent：走会话自己的成员表（roster），不经 task 域——
    /// 子 agent 是对话伙伴，与后台命令/进程的生命周期不同
    async fn list_agents(
        &self,
        session_id: &str,
    ) -> Result<Vec<wem_protocol::wire::agent::session::RosterEntry>, String> {
        let s = session_of(&self.0, session_id).ok_or_else(|| "会话不存在".to_string())?;
        Ok(s.roster().await.sub_agents)
    }

    async fn agent_pool_usage(&self, session_id: &str) -> Result<(usize, usize), String> {
        let s = session_of(&self.0, session_id).ok_or_else(|| "会话不存在".to_string())?;
        Ok(s.sub_pool_usage())
    }
}
