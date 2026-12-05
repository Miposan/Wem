//! wem-protocol — 客户端↔服务端通信的协议层（接口层）
//!
//! 纯数据类型，零执行逻辑。客户端（wem-tui）和服务端（wem-daemon）都依赖它，
//! 但双方互不依赖。这是「协议独立」的解耦关键：改内核不影响客户端编译。
//!
//! 两个面，各按一件事划分：这个形状跨不跨进程，谁能单方面改它。
//!
//! - wire — 报文形状：方法参数与返回、通知、事件、快照、权限决策、知识库的
//!   上传形状、jsonrpc 信封、方法表、命令表、文件夹信息。判据是「daemon 的哪个
//!   RPC 方法或通知带它出线」。
//! - settings — 配置文件形状：wem.json 能写下的东西。前端按它渲染表单，读写经
//!   agent.config.read / agent.config.write 交回的文件原文。
//!
//! 两条判据都写成了测试（tests/wire_reachability.rs），按目录分两组算传递闭包：
//! 塞错面的类型当场红。
//!
//! 不在本 crate 的：机器环境的约定（数据根、默认端口）在 wem-layout，内核自己的
//! 东西在 wem-agent。同一个概念两侧各有一份定义，中间只有投影：内容块与发送者
//! 这里一份、内核一份，由 daemon 出线处翻过去。用量是本层自己的 wire 形状
//! （UsageReport），provider 那份（wem_agent_core::vocabulary::Usage）同样由接入方投影过来。
//! 依赖为零：本 crate 不依赖任何别的 wem crate，反过来谁都可以依赖它。

#![warn(unreachable_pub)]

// git 版本标识（build.rs 编译期生成；health / 客户端版本对比用）
include!(concat!(env!("OUT_DIR"), "/git_version.rs"));

pub mod settings;
pub mod wire;

pub use wire::agent::audio::{TranscribeParams, TranscribeResponse};
pub use wire::agent::config::AgentConfig;
pub use wire::agent::content::{ContentBlock, ToolArtifactRef};
pub use wire::agent::context::{
    ContextEntry, ContextEntryStats, ContextRuntime, ContextSnapshot, ContextTokenUsage,
    ContextToolDefinition, ContextToolSet, ContextUsageSample, UserContext,
};
pub use wire::agent::event::{AgentEvent, AgentRunState, AgentStreamEvent, Phase, UsageReport};
pub use wire::agent::kind::{AgentKind, MAIN_AGENT_ID};
pub use wire::agent::message::{Message, MessageKind};
pub use wire::agent::pending::{PendingApprovalSnapshot, PendingQuestionSnapshot};
pub use wire::agent::permission::{
    ApprovalDecision, Behavior, DecisionReason, PermissionRule, RuleSource, RuleUpdate, RuleValue,
};
pub use wire::agent::run::{QueuedInput, RunEnded, RunOutcome};
pub use wire::agent::sender::MessageSender;
pub use wire::agent::session::{
    CreateSessionRequest, RosterEntry, SessionMetadataNotification, SessionRoster, SessionSnapshot,
    SessionSummary,
};
pub use wire::agent::snapshot::{
    AgentHistoryEntry, AgentHistoryPage, AgentSnapshot, AgentUsageSnapshot, TaskOutputResult,
};
pub use wire::agent::stats::StatsSnapshot;
pub use wire::knowledge::BlockProps;
