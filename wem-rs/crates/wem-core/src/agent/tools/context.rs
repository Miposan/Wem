//! Context — 工具执行的上下文（每次调用由执行链构造传入）
//!
//! 字段按概念分组，不平铺：身份（谁在调）、环境（在哪跑、什么令牌管着、
//! 窗口多满）、资源（执行链注入的共享设施）、出口（说话的通道）。
//! 加新字段先进组，没有组再立组——不给它长回百宝箱的机会。

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;

use crate::agent::exec::{BackgroundTaskManager, ExecManager};
use crate::agent::tasks::TaskRegistry;
use tokio_util::sync::CancellationToken;
use wem_protocol::event::AgentEvent;
use wem_protocol::message::Message;

use super::{ToolAppView, file_tracker::FileReadTracker};

/// 这次调用的身份
pub struct ToolIdent {
    /// 本次工具调用的 id（emit 挂工具卡片用）
    pub call_id: String,
    /// 会话 ID（工具结果回写、任务登记的归属）
    pub session_id: String,
    /// 执行者的 agent id（主 agent = "main"；report_to_parent 判断自己是谁用）
    pub agent_id: String,
}

/// 这次调用的运行环境
pub struct ToolEnv {
    pub working_dir: PathBuf,
    /// 轮级令牌（用户中断 / 主 agent 让出时取消——只停当前这轮的工具调用）
    pub cancel: CancellationToken,
    /// 会话级令牌（会话销毁时取消——长任务随会话终止，轮级中断不带走它们）
    pub session_cancel: CancellationToken,
    /// 上下文窗口余量（给要说很多话的工具参考省着说）
    pub context_used: u32,
    pub context_max: u32,
}

/// 提问出口（ask_user 专用）：把问题推给客户端并等待回执。
/// 实现由 runtime 层注入（与审批共用挂起/等待/超时的同一套运行时机制）。
/// 返回每问的答案（按 id 映射）；None = 用户未回答（超时/取消）。
/// auto_resolution_ms = 非阻塞问题的自动解决窗口（客户端到点按推荐项/最佳判断处理）
#[async_trait::async_trait]
pub trait AskSink: Send + Sync {
    async fn ask(
        &self,
        questions: Vec<wem_protocol::event::UserQuestion>,
        auto_resolution_ms: Option<u64>,
    ) -> Option<Vec<wem_protocol::event::QuestionAnswer>>;
}

/// 快照出口（编辑工具落盘前调用）：把目标文件原文存入本轮编辑快照点
///（撤销的数据层）。同一轮内同一文件只存一次；
/// 实现归 runtime（会话数据目录的 SnapshotStore）——工具域零存储知识
pub type SnapshotSink = Arc<dyn Fn(&std::path::Path) + Send + Sync>;

/// App 目录的只读来源。工具执行面只需要查询 AppView，不需要完整 AppRegistry。
pub trait AppViewSource: Send + Sync {
    fn app_views(&self) -> Vec<ToolAppView>;
}

/// 历史检索中的一条追加记录。
#[derive(Debug, Clone)]
pub struct HistoryRecord {
    pub seq: i64,
    pub message: Message,
}

/// 一条命中及其相邻上下文。上下文按追加顺序取邻域，不参与查询匹配。
#[derive(Debug, Clone)]
pub struct HistorySearchHit {
    pub hit: HistoryRecord,
    pub before: Vec<HistoryRecord>,
    pub after: Vec<HistoryRecord>,
}

pub struct HistoryQuery {
    pub session_id: String,
    pub agent_id: String,
    pub query: String,
    pub limit: usize,
    pub context: usize,
}

/// 历史查询边界。工具只提供 agent id 与查询参数，不接触 Session 或数据库。
pub trait HistoryQuerySource: Send + Sync {
    fn search(&self, query: HistoryQuery) -> Result<Vec<HistorySearchHit>, String>;
}

/// 执行链注入的共享设施
pub struct ToolResources {
    /// App 目录与状态来源（app_list / app_get 使用）
    pub apps: Arc<dyn AppViewSource>,
    /// 按 agent id 查询完整追加历史。
    pub history: Arc<dyn HistoryQuerySource>,
    /// 当前角色与工具白名单可发现的 App id（目录查询不能泄露被策略隐藏的 App）。
    pub visible_apps: Arc<HashSet<String>>,
    /// 本 Step 实际进入工具声明面的 App id。
    pub active_apps: Arc<HashSet<String>>,
    /// 已启用但因 Tool schema 预算延迟暴露的 App id。
    pub deferred_apps: Arc<HashSet<String>>,
    /// 本 Session 的 App 实例存活状态。
    pub app_host: Arc<crate::agent::apps::AppHost>,
    /// 持久进程管理（shell_exec 的 process_id 分支 / task_output 用）
    pub exec: Arc<ExecManager>,
    /// 后台任务管理（shell_exec 的 run_in_background / task_terminate 用）
    pub background: Arc<BackgroundTaskManager>,
    /// 统一长任务登记（task_list / task_output / task_terminate 用）
    pub tasks: Arc<TaskRegistry>,
    /// 文件读取追踪（apply_patch 的「先读后改」mtime 校验）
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
    /// 出口：事件通道（emit 底座）
    pub progress: crate::agent::runtime::AgentEventStream,
}

impl ToolContext {
    /// 给人看：工具执行中的进度（「编译 50%」「端口就绪」）。
    /// 不进上下文、不限次数——UI 实时显示，不占模型窗口
    pub fn emit(&self, text: impl Into<String>) {
        let _ = self.progress.send(AgentEvent::ToolProgress {
            call_id: self.ident.call_id.clone(),
            text: text.into(),
        });
    }

    /// 给模型看：异步通知，下一个决策点进上下文（经注入管线，
    /// 忙入队/闲唤醒）。稀有 API：一次调用至多一条，多了丢弃——
    /// 只用于需要模型决策或知晓的状态变化；进度给人用 emit
    pub fn notify_model(&self, text: impl Into<String>) {
        self.resources.tasks.notify(crate::agent::tasks::Notice {
            target_agent_id: Some(self.ident.agent_id.clone()),
            text: text.into(),
            scheduled: false,
            kind: wem_protocol::message::MessageKind::Notice,
            sender: wem_protocol::message::MessageSender::tool(&self.ident.call_id),
        });
    }
}
