//! wem-protocol — 客户端↔服务端通信的协议层（契约）
//!
//! 纯数据类型，零执行逻辑。客户端（wem-tui）和服务端（wem-daemon）都依赖它，
//! 但双方互不依赖。这是「协议独立」的解耦关键：改内核不影响客户端编译。
//!
//! agent 和 knowledge 各是一个域，域里的类型按概念分文件，放在各自的目录下。
//! 传输、配置文件、命令表、插件这些不属于某一个域的放在顶层。

#![warn(unreachable_pub)]

// git 版本标识（build.rs 编译期生成；health / 客户端版本对比用）
include!(concat!(env!("OUT_DIR"), "/git_version.rs"));

pub mod agent;
pub mod commands;
pub mod config;
pub mod folder;
pub mod jsonrpc;
pub mod knowledge;
pub mod paths;
pub mod plugin;
pub mod rpc;

pub use agent::audio::{
    AudioConfig, AudioProvider, AudioWire, TranscribeParams, TranscribeResponse,
};
pub use agent::config::{AgentConfig, AgentKind};
pub use agent::context::{
    ContextEntry, ContextEntryStats, ContextLimits, ContextPolicy, ContextRuntime, ContextSnapshot,
    ContextTokenUsage, ContextToolDefinition, ContextToolSet, ContextType, ContextUsageSample,
    UserContext,
};
pub use agent::event::{AgentEvent, AgentRunState, AgentStreamEvent, Phase, RequestUsage};
pub use agent::hooks::{HookConfig, HookEvent};
pub use agent::injection::{ContextFragment, SimpleFragment};
pub use agent::message::{
    ContentBlock, Message, MessageKind, MessageSender, Role, ToolArtifactRef,
};
pub use agent::pending::{PendingApprovalSnapshot, PendingQuestionSnapshot};
pub use agent::permission::{
    ApprovalDecision, Behavior, Decision, DecisionReason, PermissionRule, RuleSource, RuleUpdate,
    RuleValue,
};
pub use agent::provider::{ModelInfo, ProviderInfo, WireApi, normalize_model};
pub use agent::run::{QueuedInput, RunEnded, RunOutcome};
pub use agent::session::{
    CreateSessionRequest, RosterEntry, SessionMetadataNotification, SessionRoster, SessionSnapshot,
    SessionSummary,
};
pub use agent::snapshot::{
    AgentHistoryEntry, AgentHistoryPage, AgentSnapshot, AgentUsageSnapshot, TaskOutputResult,
};
pub use agent::stats::{StatsSnapshot, ToolStat};
pub use config::{AgentSettings, Config, DatabaseConfig, McpServerConfig, ServerConfig};
pub use knowledge::{BlockProps, BlockType};
pub use plugin::{
    PluginConcurrency, PluginEvent, PluginId, PluginInvocationHandle, PluginInvokeOutcome,
    PluginManifest, PluginOperationSpec, PluginOperationVisibility, PluginResult,
    PluginResultOutcome, PluginState,
};
