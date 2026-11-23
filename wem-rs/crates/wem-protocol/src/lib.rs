//! wem-protocol — 客户端↔服务端通信的协议层（契约）
//!
//! 纯数据类型，零执行逻辑。客户端（wem-tui）和服务端（wem-daemon）都依赖它，
//! 但双方互不依赖。这是「协议独立」的解耦关键：改内核不影响客户端编译。

#![warn(unreachable_pub)]

pub mod audio;
pub mod commands;
pub mod config;
pub mod context;
pub mod event;
pub mod paths;

// git 版本标识（build.rs 编译期生成；health / 客户端版本对比用）
include!(concat!(env!("OUT_DIR"), "/git_version.rs"));
pub mod hooks;
pub mod injection;
pub mod jsonrpc;
pub mod knowledge;
pub mod message;
pub mod permission;
pub mod project;
pub mod provider;
pub mod rpc;
pub mod session;
pub mod stats;

pub use audio::{AudioConfig, AudioProvider, AudioWire, TranscribeParams, TranscribeResponse};
pub use config::{AgentSettings, Config, DatabaseConfig, McpServerConfig, ServerConfig};
pub use context::{
    ContextEntry, ContextEntryStats, ContextLimits, ContextPolicy, ContextRuntime, ContextSnapshot,
    ContextTokenUsage, ContextToolDefinition, ContextToolSet, ContextType, ContextUsageSample,
};
pub use event::{AgentEvent, AgentRunState, Phase};
pub use hooks::{HookConfig, HookEvent};
pub use injection::{ContextFragment, SimpleFragment};
pub use knowledge::{Block, BlockProperties, BlockTreeIndex, BlockType, Document, MoveTarget};
pub use message::{ContentBlock, Message, MessageKind, MessageSender, Role, ToolArtifactRef};
pub use permission::{
    ApprovalDecision, Behavior, Decision, DecisionReason, PermissionRule, RuleSource, RuleUpdate,
    RuleValue,
};
pub use provider::{ModelInfo, ProviderInfo, WireApi, normalize_model};
pub use session::{
    AgentConfig, AgentHistoryEntry, AgentHistoryPage, AgentKind, AgentSnapshot, AgentStreamEvent,
    AgentUsageSnapshot, CreateSessionRequest, PendingApprovalSnapshot, PendingQuestionSnapshot,
    PluginConcurrency, PluginEvent, PluginId, PluginInvocationHandle, PluginInvokeOutcome,
    PluginManifest, PluginOperationSpec, PluginOperationVisibility, PluginResult,
    PluginResultOutcome, PluginState, QueuedInput, RosterEntry, RunEnded, RunOutcome,
    SessionMetadataNotification, SessionRoster, SessionSnapshot, SessionSummary, UserContext,
};
pub use stats::{StatsSnapshot, ToolStat};
