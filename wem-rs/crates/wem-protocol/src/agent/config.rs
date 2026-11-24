//! 一个 agent 的配置和角色。

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// 主 Agent 的持久键前缀。会话内逻辑 id 仍是 `main`。
pub const MAIN_AGENT_KEY_PREFIX: &str = "main-";
pub const MAIN_AGENT_ID: &str = "main";

/// 会话 id 对应的主 Agent 持久键。
pub fn main_agent_key(session_id: &str) -> String {
    format!("{MAIN_AGENT_KEY_PREFIX}{session_id}")
}

/// agent 角色：一个会话恒有一个 Main（唯一收用户输入、能派发），
/// Sub 由 Main 派发且不能再派（树状不生图，Sub 数值上不会再出现第三态）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum AgentKind {
    Main,
    Sub,
}

/// Agent 配置（描述「干活的人」的能力：模型/工具/工作目录）
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, TS)]
pub struct AgentConfig {
    pub model: String,
    pub temperature: f32,
    /// 工具白名单：**运行时配置，不落盘**。
    ///
    /// 一旦持久化，会话就会携带创建当时的工具集快照，工具改名后旧名在集合
    /// 求交时被静默剔除，子 agent 继承到残缺名单（实测：八个子 agent 里五个
    /// 拿不到 read_file，被迫绕过读前守卫）。子 agent 的收窄改由 spawn 参数
    /// 在运行时给出；会话行里的旧值反序列化时直接忽略，工具面永远按当前
    /// 注册表算
    #[serde(skip)]
    pub allowed_tools: Vec<String>,
    #[serde(default)]
    pub system_prompt_override: Option<String>,
    #[ts(type = "string")]
    pub working_dir: PathBuf,
    /// 上下文策略（None = 用全局默认）
    #[serde(default)]
    pub context_policy: Option<crate::agent::context::ContextPolicy>,
    /// 全局助手会话（桌面端 ✦ 入口）：workspace 归 NULL、working_dir 落
    /// ~/.wem/workspace。随 agent_joined 事件持久化，resume 自动恢复。
    #[serde(default)]
    pub is_global: bool,
    /// 会话级思考档位（三级配置最细一级：会话 > provider > 全局）。
    /// "off"/"low"/"medium"/"high"；None = 沿用 ProviderConfig 的端点默认值。
    /// 随 agent_joined 事件持久化（会话恢复不掉档）。
    #[serde(default)]
    pub thinking: Option<String>,
    /// 容灾备选模型（主模型重试耗尽后切它重试一次；取消会话级创建设置）
    #[serde(default)]
    pub fallback_model: Option<String>,
    /// 单次 Run 的 input+output 累计硬上限；上下文窗口额度由全局角色配置控制。
    #[serde(default)]
    #[ts(type = "number | null")]
    pub budget_tokens: Option<u64>,
    /// 已启用的可选来源 id。核心来源不需要列出；空列表表示仅使用核心能力。
    #[serde(default)]
    pub enabled_sources: Vec<String>,
}

impl Default for AgentConfig {
    fn default() -> Self {
        Self {
            model: String::new(),
            temperature: 0.3,
            allowed_tools: vec![],
            system_prompt_override: None,
            working_dir: std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
            context_policy: None,
            is_global: false,
            thinking: None,
            fallback_model: None,
            budget_tokens: None,
            enabled_sources: Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn main_agent_key_is_derived_from_session_id() {
        assert_eq!(super::main_agent_key("session-1"), "main-session-1");
    }
}
