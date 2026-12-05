//! AgentConfig — 一个 agent 的能力面：模型、采样、工具白名单、工作目录、上下文策略。
//!
//! 会话行里存的就是它（agents 表的 config 列），也是 AgentView.config 的内核那一份。
//! 出线的那一份在 wem-protocol 的 wire/agent/config，由 daemon 投影；两条形状各自
//! 独立，一边改字段另一边编译不过。

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::agent::context::ContextPolicy;

/// Agent 配置（描述「干活的人」的能力：模型/工具/工作目录）
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentConfig {
    pub model: String,
    pub temperature: f32,
    /// 工具白名单：运行时配置，不落盘。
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
    pub working_dir: PathBuf,
    /// 上下文策略（None = 用全局默认）
    #[serde(default)]
    pub context_policy: Option<ContextPolicy>,
    /// 全局助手会话（桌面端 ✦ 入口）：folder 归 NULL、working_dir 落
    /// ~/.wem/workspace。随 agent_joined 事件持久化，resume 自动恢复。
    #[serde(default)]
    pub is_global: bool,
    /// 会话级思考档位（三级配置最细一级：会话 > provider > 全局）。
    /// "off"/"low"/"medium"/"high"；None = 沿用 provider 端点的默认值
    #[serde(default)]
    pub thinking: Option<String>,
    /// 容灾备选模型（主模型重试耗尽后切它重试一次）
    #[serde(default)]
    pub fallback_model: Option<String>,
    /// 单次 Run 的 input+output 累计硬上限；上下文窗口额度由全局角色配置控制
    #[serde(default)]
    pub budget_tokens: Option<u64>,
    /// 已启用的可选来源 id。核心来源不需要列出；空列表表示仅使用核心能力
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
