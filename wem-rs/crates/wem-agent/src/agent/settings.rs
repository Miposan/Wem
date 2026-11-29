//! AgentSettings — 全局 agent 配置里内核要用的那部分。
//!
//! 配置文件的形状（[agent] 段、顶层 database 与 audio）在 wem-protocol 的
//! settings，前端照它渲染表单；daemon 读文件，装配时把这一段转成这里的一份，
//! 之后内核只认自己这套词（端点在内核眼里就是 wem-provider 的 ProviderInfo）。

use std::collections::HashMap;

use crate::agent::context::{ContextLimits, ContextPolicy};
use crate::agent::hooks::HookConfig;
use wem_provider::ProviderInfo;

/// Agent 子系统配置（模型路由 + 工具 + hooks）——全局层。
/// 两级配置模型：全局（本 struct）给默认值，局域（providers[] 的 ProviderInfo）
/// 同名字段优先覆盖，合并点在 agent/endpoints 的 build_registry
#[derive(Debug, Clone)]
pub struct AgentSettings {
    /// 默认模型（必须存在于某 provider 的 models 中）
    pub default_model: String,
    /// 最大输出 token（全局默认；provider 可用 max_tokens 覆盖）
    pub max_tokens: u32,
    /// 主 agent 名下的子 agent 池上限（待机 + 休眠都算）
    pub max_sub_agents: usize,
    /// 子 agent 空闲多久自动休眠（秒；checkpoint 到磁盘释放内存）
    pub idle_timeout_secs: u64,
    pub reasoning_effort: Option<String>,
    pub thinking_enabled: Option<bool>,
    pub thinking_budget: Option<u32>,
    /// 全局 HTTP headers（provider 的 http_headers 同名字段优先）
    pub custom_headers: HashMap<String, String>,
    /// 生命周期 hooks
    pub hooks: Vec<HookConfig>,
    /// 多端点 provider 配置（空 = 装配报错）
    pub providers: Vec<ProviderInfo>,
    /// 主/子 Agent 的上下文额度；未设置时跟随模型窗口
    pub context_limits: ContextLimits,
    /// 上下文策略全局默认（AgentConfig.context_policy 可按 agent 覆盖）
    pub context_policy: ContextPolicy,
}

impl Default for AgentSettings {
    fn default() -> Self {
        Self {
            default_model: String::new(),
            max_tokens: 16_384,
            max_sub_agents: 10,
            idle_timeout_secs: 300,
            reasoning_effort: None,
            thinking_enabled: None,
            thinking_budget: None,
            custom_headers: HashMap::new(),
            hooks: Vec::new(),
            providers: Vec::new(),
            context_limits: ContextLimits::default(),
            context_policy: ContextPolicy::default(),
        }
    }
}
