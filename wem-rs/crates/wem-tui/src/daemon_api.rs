//! DaemonApi — CLI 连接后端的抽象接口
//!
//! App 依赖这个 trait 而非具体实现，从而：
//! - 运行时用 crate::ws_client::AgentClient（WS 连 daemon）
//! - 测试用 crate::memory_daemon::MemoryDaemon（内存 SqliteStore + AgentRuntime，不连网）
//!
//! 方法集 = App 需要的能力（agent + knowledge），与后端 ws.rs 的 method 一一对应。

use async_trait::async_trait;
use tokio::sync::broadcast;

use wem_protocol::permission::ApprovalDecision;
use wem_protocol::message::Message;
use wem_protocol::event::AgentEvent;
use wem_protocol::chat_room::{CreateChatRoomRequest, ChatRoomSummary};
use wem_protocol::stats::StatsSnapshot;
use wem_protocol::knowledge::{Block, Document};

/// CLI 连接后端的抽象接口（WS daemon / 内存测试双实现）
#[async_trait]
pub trait DaemonApi: Send + Sync {
    // ─── 连接态 ─────────────────────────────────────────────

    /// 连接是否健康（header 状态点；内存实现恒 true，WS 实现反映断线重连状态）
    fn connected(&self) -> bool { true }

    // ─── agent ─────────────────────────────────────────────

    async fn create_chat_room(&self, opts: Option<CreateChatRoomRequest>) -> Result<String, String>;

    /// 发消息并订阅流式事件。先订阅再发（避免漏事件）。
    async fn start_chat(
        &self,
        chat_room_id: &str,
        message: &str,
        request_id: &str,
    ) -> Result<broadcast::Receiver<AgentEvent>, String>;

    async fn resolve_permission(
        &self,
        chat_room_id: &str,
        decision: &ApprovalDecision,
    ) -> Result<(), String>;

    async fn abort_chat_room(&self, chat_room_id: &str) -> Result<(), String>;

    /// 删除房间（会话选择器的 d 键）
    async fn destroy_chat_room(&self, chat_room_id: &str) -> Result<(), String>;

    async fn list_models(&self) -> Result<Vec<String>, String>;

    /// 房间摘要列表（workspace 过滤：None = 全部；Some = 项目目录）
    async fn list_chat_room_summaries(
        &self,
        workspace: Option<&str>,
    ) -> Result<Vec<ChatRoomSummary>, String>;

    async fn get_chat_room(&self, chat_room_id: &str) -> Result<Vec<Message>, String>;

    async fn set_chat_room_model(&self, chat_room_id: &str, model: &str) -> Result<(), String>;

    /// 更新用户上下文（打开的文档 / IDE 状态；ContextManager 环境层消费）
    async fn update_context(
        &self,
        chat_room_id: &str,
        context: &wem_protocol::chat_room::UserContext,
    ) -> Result<(), String>;

    async fn stats(&self) -> Result<StatsSnapshot, String>;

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

    /// 房间权限规则快照（/permissions 展示）
    async fn list_permissions(
        &self,
        chat_room_id: &str,
    ) -> Result<Vec<wem_protocol::permission::PermissionRule>, String>;

    /// 手动触发压缩（/compact）
    async fn compact(&self, chat_room_id: &str) -> Result<(), String>;

    // ─── knowledge（docs 视图）────────────────────────────

    async fn list_documents(&self) -> Result<Vec<Document>, String>;

    async fn list_blocks(&self, doc_id: &str) -> Result<Vec<Block>, String>;

    async fn create_document(&self, doc: &Document) -> Result<(), String>;

    async fn delete_document(&self, doc_id: &str) -> Result<(), String>;

    async fn replace_doc_blocks(&self, doc_id: &str, blocks: &[Block]) -> Result<(), String>;
}
