//! DaemonApi — CLI 连接后端的抽象接口
//!
//! App 依赖这个 trait 而非具体实现，从而：
//! - 运行时用 crate::ws_client::AgentClient（WS 连 daemon）
//! - 测试用 crate::tests::MemoryDaemon（内存 SqliteStore + AgentRuntime，不连网）
//!
//! 方法集 = App 需要的能力（agent），与后端 ws.rs 的 method 一一对应。

use std::collections::HashMap;

use async_trait::async_trait;
use tokio::sync::broadcast;

use wem_protocol::wire::agent::event::AgentEvent;
use wem_protocol::wire::agent::permission::ApprovalDecision;
use wem_protocol::wire::agent::rewind::RewindPoint;
use wem_protocol::wire::agent::run::DeliveryMode;
use wem_protocol::wire::agent::session::{
    CreateSessionRequest, SessionRoster, SessionSnapshot, SessionSummary,
};
use wem_protocol::wire::agent::snapshot::{AgentHistoryPage, TaskOutputResult};

use wem_protocol::wire::agent::stats::StatsSnapshot;

/// 发一条用户消息。delivery 决定忙时的投递时机（空闲时直接开工，
/// 两档无差别）：steer = 下一个 step 边界并入当前轮；follow_up = 等本轮结束
pub struct StartChatRequest {
    pub message: String,
    pub request_id: String,
    pub delivery: DeliveryMode,
    pub attachments: Vec<String>,
}

/// 打开会话失败的两类原因不能混为一谈：连接断开可重试，会话不存在必须
/// 回启动页。客户端据此决定保留现场还是清掉失效的 session_id。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionLoadError {
    NotFound,
    Offline(String),
    Failed(String),
}

impl std::fmt::Display for SessionLoadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound => f.write_str("会话不存在"),
            Self::Offline(message) => write!(f, "连接不可用：{message}"),
            Self::Failed(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for SessionLoadError {}

/// CLI 连接后端的抽象接口（WS daemon / 内存测试双实现）
#[async_trait]
pub trait DaemonApi: Send + Sync {
    // ─── 连接态 ─────────────────────────────────────────────

    /// 连接是否健康（header 状态点；内存实现恒 true，WS 实现反映断线重连状态）
    fn connected(&self) -> bool {
        true
    }

    /// 设置当前会话焦点：读循环按它过滤事件，断线重连按它恢复订阅。焦点从
    /// 别的会话换过来时，上一个会话在这条连接上的订阅随之退掉（子 agent 的
    /// 订阅由客户端按名册增量直发，也一并退）；同一会话重设焦点不动订阅
    fn set_focus(&self, session_id: &str);

    /// 返回会话选择页时清掉事件焦点、退掉焦点会话在这条连接上的订阅；
    /// 会话本身仍留在 daemon 中供其它客户端使用
    fn clear_focus(&self);

    // ─── agent ─────────────────────────────────────────────

    async fn create_session(&self, opts: Option<CreateSessionRequest>) -> Result<String, String>;

    /// 订阅主 agent 事件流（经 session 焦点过滤的 agent.event 通知）。
    /// 常驻订阅：App 启动即建立且不再更换——空闲期的系统通知、用量变化、
    /// 待审批都靠它送达，不能等「用户先发一条消息」才建立；发消息前必须
    /// 已订上（晚订会漏首发事件）
    fn subscribe_events(&self) -> broadcast::Receiver<AgentEvent>;

    /// 发一条用户消息。事件不经返回值——走 subscribe_events 的常驻流，
    /// 调用方先订阅再发
    async fn start_chat(&self, session_id: &str, request: StartChatRequest) -> Result<(), String>;

    /// 发给指定子 agent（TUI 观察子 agent 时的输入；agent_id 可传 id 或名字）。
    /// 与模型侧 send_to_sub_agent 同一落地路径（session.send_to_sub_agent RPC）
    async fn send_to_sub_agent(
        &self,
        session_id: &str,
        agent_id: &str,
        message: &str,
    ) -> Result<(), String>;

    async fn resolve_permission(
        &self,
        session_id: &str,
        approval_id: &str,
        decision: &ApprovalDecision,
    ) -> Result<(), String>;

    /// 回答提问（ask_user）：回执 = 每问答案（按 id 映射）+ 结束原因
    async fn resolve_question(
        &self,
        session_id: &str,
        reply: wem_protocol::wire::agent::event::QuestionReply,
    ) -> Result<(), String>;

    /// 统一回退点：有效消息边界 + 可选编辑快照
    async fn list_rewind_points(&self, session_id: &str) -> Result<Vec<RewindPoint>, String>;

    /// 按 opaque id 回退对话；内核决定是否同时恢复绑定文件
    async fn rewind_conversation(
        &self,
        session_id: &str,
        point_id: &str,
        reason: &str,
    ) -> Result<(), String>;

    /// 会话内历史检索（/search）；返回命中消息文本
    async fn search_history(&self, session_id: &str, query: &str) -> Result<Vec<String>, String>;

    /// 终止长任务（/agents 面板；返回是否生效——已结束的任务是幂等空操作）
    async fn terminate_task(&self, session_id: &str, task_id: &str) -> Result<bool, String>;

    /// 读长任务输出（/agents 面板）
    /// 读任务输出。offset = 增量起点（字符偏移；None = 首拉从头，
    /// 调用方维护「已读字符数」逐次追加，避免每秒全量重拉）
    async fn task_output(
        &self,
        session_id: &str,
        task_id: &str,
        offset: Option<usize>,
    ) -> Result<TaskOutputResult, String>;

    async fn abort_session(&self, session_id: &str) -> Result<(), String>;

    /// 删除会话（会话选择器的 d 键）
    async fn destroy_session(&self, session_id: &str) -> Result<(), String>;

    async fn list_models(&self) -> Result<Vec<String>, String>;

    /// 会话摘要列表（folder 过滤：None = 全部；Some = 文件夹目录）
    async fn list_session_summaries(
        &self,
        folder: Option<&str>,
    ) -> Result<Vec<SessionSummary>, String>;

    /// 原子建立 Session 元数据订阅并取得主 Agent 快照。
    async fn subscribe_session(
        &self,
        session_id: &str,
    ) -> Result<SessionSnapshot, SessionLoadError>;

    async fn agent_history(
        &self,
        session_id: &str,
        agent_id: &str,
        cursor: Option<&str>,
        limit: usize,
    ) -> Result<AgentHistoryPage, String>;

    async fn context_snapshot(
        &self,
        session_id: &str,
        agent_id: &str,
    ) -> Result<wem_protocol::wire::agent::context::ContextSnapshot, String>;

    /// 切换模型。agent_id = None 是主 agent；Some(子 agent id) 只换那个子
    /// agent 的模型（下一轮生效，不打断它正在跑的一轮）
    async fn set_session_model(
        &self,
        session_id: &str,
        agent_id: Option<&str>,
        model: &str,
    ) -> Result<(), String>;

    /// 更新用户上下文（打开的文档 / IDE 状态；ContextManager 环境层消费）
    async fn update_context(
        &self,
        session_id: &str,
        context: &wem_protocol::wire::agent::context::UserContext,
    ) -> Result<(), String>;

    async fn stats(&self) -> Result<StatsSnapshot, String>;

    /// 文件夹信息（文件夹名 + git 分支/脏数）。采集只在内核做一份——客户端不再
    /// 自己跑 git（界面里没有业务）
    async fn folder_info(
        &self,
        dir: &str,
    ) -> Result<wem_protocol::wire::folder_info::FolderInfo, String>;

    /// daemon 版本标识（连接后对比自己编译的版本，不一致 = 旧 daemon 未重启）。
    /// 默认实现不支持（内存实现等测试替身无需关心）。
    async fn server_version(&self) -> Result<String, String> {
        Err("server_version 不支持".to_string())
    }

    /// 模型配置读（agent.config.read；api_key 已打码 ***尾4）
    async fn read_agent_settings(&self) -> Result<serde_json::Value, String> {
        Err("read_agent_settings 不支持".to_string())
    }

    /// 模型配置写（agent.config.write；合并语义，保存即热重载）
    async fn write_agent_settings(&self, _agent: &serde_json::Value) -> Result<(), String> {
        Err("write_agent_settings 不支持".to_string())
    }

    /// 从服务商拉取模型列表（agent.provider.models；参数 = 表单当前值，
    /// key 传打码值由 daemon 还原真值。拉取成功兼作连接测试）
    async fn list_provider_models(
        &self,
        _provider: &serde_json::Value,
    ) -> Result<Vec<String>, String> {
        Err("list_provider_models 不支持".to_string())
    }

    /// MCP 来源最近一次没连上的原因（agent.mcp.status；键是 server 名）。
    /// 连上的 server 不出现——「没有」不等于「原因是一句空话」
    async fn mcp_failures(&self) -> Result<HashMap<String, String>, String> {
        Err("mcp_failures 不支持".to_string())
    }

    /// 会话权限快照（/permissions 展示）：规则 + bypass 开关，一次取全
    async fn list_permissions(
        &self,
        session_id: &str,
    ) -> Result<wem_protocol::wire::agent::permission::PermissionSnapshot, String>;

    /// 清空会话对话（/clear）：服务端落清空边界 + 清上下文，客户端清本地条目。
    /// 只清本地会让「界面空了、恢复后又全回来」，服务端不清则这一轮请求仍带着
    /// 旧历史（曾经就这么撞同一个 400）
    async fn clear_session(&self, session_id: &str) -> Result<(), String>;

    /// 撤回一条排队输入（Alt+↑ 取回编辑）；返回消息文本
    async fn dequeue_input(&self, session_id: &str, id: &str) -> Result<String, String>;

    /// 手动触发压缩（/compact）
    async fn compact(&self, session_id: &str) -> Result<(), String>;

    // ─── 执行单元观察（条 + 观察视图）────────────────────────

    /// 取消运行中的子 agent
    async fn cancel_agent(&self, session_id: &str, agent_id: &str) -> Result<(), String>;

    /// 订阅子 agent 实时事件流（agent_id → 事件）。主 agent 事件由 Session 订阅建立。
    fn subscribe_sub_events(&self) -> broadcast::Receiver<(String, AgentEvent)>;

    /// 订阅 roster 推送（执行单元集合 / 状态变化的即时同步；条的数据源）。
    /// 订阅本身不 await
    fn subscribe_roster(&self) -> broadcast::Receiver<(String, SessionRoster)>;
}
