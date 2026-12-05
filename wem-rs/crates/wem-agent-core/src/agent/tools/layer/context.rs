//! Context — 工具执行的上下文（每次调用由执行链构造传入）
//!
//! 字段按概念分组，不平铺：身份（谁在调）、环境（在哪跑、什么令牌管着、
//! 窗口多满）、资源（执行链注入的共享设施）、出口（说话的通道）。
//! 加新字段先进组，没有组再立组——不给它长回百宝箱的机会。

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;

use crate::agent::events::AgentUpdate;
use crate::agent::ledger::LedgerMessage;
use crate::agent::permission::Clearance;
use crate::agent::question::{Question, QuestionReply};

use tokio_util::sync::CancellationToken;

use super::{artifact::ArtifactStore, file_tracker::FileReadTracker, spec::SourceView};

pub struct ToolIdent {
    /// 本次工具调用的 id（emit 挂工具卡片用）
    pub call_id: String,
    /// 业务作用域的关联键：内核不解释，只透传（hook payload、事件、日志）；
    /// 业务填的是会话 id，工具拿它做归属
    pub scope_id: String,
    /// 执行者的 agent id（主 agent = "main"；report_to_parent 判断自己是谁用）
    pub agent_id: String,
}

pub struct ToolEnv {
    pub working_dir: PathBuf,
    /// 轮级令牌（用户中断 / 主 agent 让出时取消——只停当前这轮的工具调用）
    pub cancel: CancellationToken,
    /// 作用域级令牌（业务销毁整个作用域时取消——长任务随之终止，轮级中断不带走它们）
    pub scope_cancel: CancellationToken,
    /// 上下文窗口余量（给要说很多话的工具参考省着说）
    pub context_used: u32,
    pub context_max: u32,
}

/// 提问出口（ask_user 专用）：把问题推给客户端并等待回执。
/// 实现由 runtime 层注入（与审批共用挂起/等待/超时的同一套运行时机制）。
/// 返回的是回执（每问答案 + 结束原因），不是裸答案：用户作答、超时自动继续、
/// 用户放弃三者必须可分辨——只回答案时「按推荐项继续」会被模型当成用户选的。
/// auto_resolution_ms = 非阻塞问题的自动解决窗口（客户端到点按推荐项/最佳判断处理）
#[async_trait::async_trait]
pub trait AskSink: Send + Sync {
    async fn ask(&self, questions: Vec<Question>, auto_resolution_ms: Option<u64>)
    -> QuestionReply;
}

/// 事件出口：收下内核的一条更新。循环把它当唯一的事件通道，
/// ToolContext.progress 让工具回报执行进度，走的是同一个口——
/// 工具层定义，循环与会话侧交实现
#[async_trait::async_trait]
pub trait EventSink: Send + Sync {
    /// 引擎每产生一个事实就调一次。实现必须等自己的事办完再返回——
    /// 账本在这里落盘，返回时消息必须已经写进库，否则断电会少一条
    async fn emit(&self, update: AgentUpdate);
}

/// 快照出口（编辑工具落盘前调用）：把目标文件原文存入本轮编辑快照点
///（撤销的数据层）。同一轮内同一文件只存一次；
/// 实现归 runtime（会话数据目录的 SnapshotStore）——工具域零存储知识
pub type SnapshotSink = Arc<dyn Fn(&std::path::Path) + Send + Sync>;

/// 目录的只读来源。工具执行面只需要查询 SourceView，不需要完整 ToolRegistry。
pub trait SourceViewSource: Send + Sync {
    fn source_views(&self) -> Vec<SourceView>;
}

/// 历史检索中的一条追加记录。
#[derive(Debug, Clone)]
pub struct HistoryRecord {
    pub seq: i64,
    /// 落库时刻（UTC Unix 毫秒）：检索结果按时间标注
    pub created_at_ms: i64,
    pub message: LedgerMessage,
}

/// 一条命中及其相邻上下文。上下文按追加顺序取邻域，不参与查询匹配。
#[derive(Debug, Clone)]
pub struct HistorySearchHit {
    pub hit: HistoryRecord,
    pub before: Vec<HistoryRecord>,
    pub after: Vec<HistoryRecord>,
}

pub struct HistoryQuery {
    pub scope_id: String,
    pub agent_id: String,
    pub query: String,
    pub limit: usize,
    pub context: usize,
}

/// 历史查询边界。工具只提供 agent id 与查询参数，不接触上层对象或数据库。
pub trait HistoryQuerySource: Send + Sync {
    fn search(&self, query: HistoryQuery) -> Result<Vec<HistorySearchHit>, String>;
}

/// 执行链注入的共享设施
pub struct ToolResources {
    /// 目录与状态来源（source_list / source_get 使用）
    pub sources: Arc<dyn SourceViewSource>,
    /// 按 agent id 查询完整追加历史。
    pub history: Arc<dyn HistoryQuerySource>,
    /// 当前角色与工具白名单可发现的来源 id（目录查询不能泄露被策略隐藏的来源）。
    pub visible_sources: Arc<HashSet<String>>,
    /// 本 Step 实际进入工具声明面的来源 id。
    pub active_sources: Arc<HashSet<String>>,
    /// 已启用但因 Tool schema 预算延迟暴露的来源 id。
    pub deferred_sources: Arc<HashSet<String>>,

    /// 文件读取追踪（编辑类工具的「先读后改」内容指纹校验）
    pub file_tracker: Arc<FileReadTracker>,
    /// 提问出口（ask_user 用；见 AskSink）
    pub ask: Arc<dyn AskSink>,
    /// 快照出口（编辑工具落盘前调用；见 SnapshotSink）
    pub snapshot: SnapshotSink,
}

/// 工具执行的上下文，每次调用时由执行链构造传入。
pub struct ToolContext {
    pub ident: ToolIdent,
    pub env: ToolEnv,
    pub resources: ToolResources,
    /// 产品的能力包（任务登记、后台执行……）：平台不解释，工具自己取回。
    /// 与 RuntimeDeps.execution.capabilities 是同一份 Arc
    pub capabilities: Arc<dyn std::any::Any + Send + Sync>,
    /// 工具产物的存储出口（结果太大时的全文、二进制产出）：与
    /// RuntimeDeps.artifact_store 是同一份 Arc。存哪由业务决定，内核只产出事实
    pub artifacts: Arc<dyn ArtifactStore>,
    /// 出口：事件出口（工具回报执行进度用）
    pub progress: Arc<dyn EventSink>,
    /// 权限门签发的放行凭据。工具本体不读它——它在类型上让「执行」依赖
    /// 「放行」：构造上下文就要交凭据，而凭据只能由权限引擎签发
    pub clearance: Clearance,
}
