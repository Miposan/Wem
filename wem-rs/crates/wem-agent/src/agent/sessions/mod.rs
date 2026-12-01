//! Session — 会话域（房间模型：一个文件一个概念）
//!
//! 房间模型：会话是一个房间，名下成员（一个主 agent + 若干子 agent）平铺在
//! Session 的成员登记表里；组织归房间，AgentRuntime 是纯执行实体。
//!
//! 模块组织（一个概念一个文件，打开文件名即知内容）：
//! - channels — SessionChannels：会话对外的通道（事件流 + 元数据），驻留归 Session、
//!   卸载后停泊在会话表、重建时认领
//! - agent_message_log — AgentMessageLog：一个 agent 的 LedgerMessage 历史（追加/重放/检索）
//! - agent_tools — 子 agent 的模型侧工具（spawn / 列表 / 派发 / 回收 / 来源披露）
//! - session — Session：会话（定义 + AgentEntry 成员行 + 全部方法，分栏组织）
//! - registry — SessionRegistry：会话表与生命周期 + 装配 + 全局操作
//! - commands — 会话命令面：按需装载策略 + RPC/直连的会话级入口
//! - control — SessionControl：AgentControl 的实现（工具回调按 id 路由到会话）
//! - catalog — SessionCatalog：活跃会话的内存目录（只读写集合与原子移除）
//! - history — HistoryAction：不属于 LedgerMessage 的历史控制记录（清空/压缩/回退/收尾）
//! - watchers — 扫描全部会话的后台维护循环（子 agent 空闲休眠 / 会话闲置卸载）
//! - session_deps — SessionDeps：装配时注入的会话依赖；与 Session 私有执行资源分开
//! - types — 对外接口的数据形状（错误类型 + 响应摘要）
//!
//! 边界：SessionRegistry 管所有会话与装配（集合），Session 管单个会话的一切
//!（状态）；命令层只负责「装载到这一个人身上，再把结果/错误翻译回去」。会话的
//! 通道比 Session 对象活得长：卸载不是断订阅，只是把 runtime 换出内存。
//! 执行实体 AgentRuntime 在 agent::runtime，内存上下文在 ContextManager；
//! 数据在 agent_messages / sessions 表。

pub mod agent_message_log;
pub mod agent_tools;
pub mod catalog;
pub(crate) mod channels;
pub mod commands;
pub mod control;
pub mod history;
pub mod registry;
pub mod session;
pub mod session_deps;
pub mod types;
pub mod watchers;

pub use registry::{SessionRegistry, SessionRegistryConfig};
pub use types::{
    FileEntry, FolderSummary, ReloadSummary, ResolveQuestionError, RewindPoint, RewindPointKind,
    SessionSummary, SnapshotError, StartChatError,
};
