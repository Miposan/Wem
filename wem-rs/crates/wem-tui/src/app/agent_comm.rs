//! AgentComm — Agent 通信状态（WS client/session/event/pending）
//!
//! 持有 daemon 连接、当前 session、event receiver、以及所有 pending 标记
//! （handle_key 是 sync，tick 异步消耗 pending）。

use std::sync::Arc;
use std::time::Instant;

use tokio::sync::broadcast;

use wem_protocol::event::AgentEvent;
use wem_protocol::permission::ApprovalDecision;

use crate::daemon_api::DaemonApi;

/// 待审批的权限请求上下文（供 CLI 渲染 y/a/n 提示）
#[derive(Debug, Clone)]
pub struct PendingPermissionCtx {
    /// 工具名（事件字段直取，不再从说明文案里解析）
    pub tool_name: String,
    /// 调用参数（卡片里渲染 command / path 等关键字段——用户盲批的最小信息）
    pub args: serde_json::Value,
    pub message: String,
    /// 引擎为什么问（规则命中 / 安全检查 / 无规则兜底）——风险标注由它派生，
    /// 客户端不再按参数名自己猜一遍（猜的那版把 web_fetch 标成「常规」）
    pub reason: wem_protocol::permission::DecisionReason,
    pub suggestions: Vec<wem_protocol::permission::RuleUpdate>,
}

/// 待回答的提问（ask_user；浮层逐题选择，最后一题确认后整批提交）
#[derive(Debug, Clone)]
pub struct PendingQuestionCtx {
    pub questions: Vec<wem_protocol::event::UserQuestion>,
    /// 当前题号
    pub current: usize,
    /// 已完成的每题选中索引（按问序）
    pub answers: Vec<usize>,
    /// 当前题内的选项光标
    pub cursor: usize,
}

/// 提问的提交结果（key_handling 置位，tick 消费发送）
#[derive(Debug, Clone)]
pub enum QuestionAnswer {
    /// 各问的选中索引（按问序）
    Picked(Vec<usize>),
    /// 用户放弃回答（按未回答处理）
    Dismissed,
}

impl PendingPermissionCtx {
    /// 提取建议规则（引擎为所有 Ask 生成）：a 键落为 allow、d 键落为 deny——
    /// 同一规则值，用户按键决定方向
    pub fn suggested_rule(&self) -> Option<wem_protocol::permission::RuleValue> {
        use wem_protocol::permission::{Behavior, RuleUpdate};
        for s in &self.suggestions {
            if let RuleUpdate::AddRules {
                behavior, rules, ..
            } = s
                && *behavior == Behavior::Allow
                && !rules.is_empty()
            {
                return Some(rules[0].clone());
            }
        }
        None
    }
}

pub struct AgentComm {
    pub client: Arc<dyn DaemonApi>,
    pub models: Vec<String>,
    pub session_id: String,
    /// 主 agent 事件订阅（常驻：loop 结束不释放——后台任务完成等异步
    /// 通知在空闲时也要收；事件按会话 focus 过滤，切会话无需重订阅）
    pub rx: Option<broadcast::Receiver<AgentEvent>>,
    /// 子 agent 实时事件流（agent_id → 事件；App::new 订阅，常驻不失效）
    pub sub_rx: Option<broadcast::Receiver<(String, AgentEvent)>>,
    /// roster 推送（session_id → 名册；执行单元条数据源；App::new 订阅）
    pub roster_rx: Option<broadcast::Receiver<(String, wem_protocol::session::SessionRoster)>>,

    // pending（sync handle_key 设，async tick 消耗）
    pub pending_message: Option<String>,
    pub pending_approval: Option<ApprovalDecision>,
    pub pending_permission_ctx: Option<PendingPermissionCtx>,
    /// 待回答的提问（浮层状态；key_handling 推进，最后一题确认后整批提交）
    pub pending_question: Option<PendingQuestionCtx>,
    /// 提问的提交结果（key_handling 置位，tick 消费发送）
    pub pending_question_answer: Option<QuestionAnswer>,
    pub pending_model: Option<String>,
    /// tick 消费：把当前模型写为全局默认（wem.json default_model；/model default）
    pub pending_default_model: bool,
    pub cancel_started: Option<Instant>,
    /// 排队中的输入（id → 文本；InputQueued/InputClaimed 事件维护）——
    /// Alt+↑ 逐条撤回编辑
    pub queued_inputs: Vec<(String, String)>,
    /// tick 消费：撤回全部排队输入
    pub pending_dequeue_all: bool,
    /// request_id 发号序列（每条消息唯一——daemon 按它做幂等去重，
    /// 复用同一 id 会让第二条消息起全部被判重复拒绝）
    pub request_seq: u64,
    /// 连接失联起始时刻（loop 进行中断联超过阈值即放弃等待，防永久卡住）
    pub disconnected_since: Option<Instant>,
}

impl AgentComm {
    pub fn new(client: Arc<dyn DaemonApi>, models: Vec<String>, session_id: String) -> Self {
        // 子 agent 事件流与 roster 推送一次性订阅（broadcast receiver 常驻，
        // 不随 loop 重建）
        let sub_rx = client.subscribe_sub_events();
        let roster_rx = client.subscribe_roster();
        Self {
            client,
            models,
            session_id,
            rx: None,
            sub_rx: Some(sub_rx),
            roster_rx: Some(roster_rx),
            pending_message: None,
            pending_approval: None,
            pending_permission_ctx: None,
            pending_question: None,
            pending_question_answer: None,
            pending_model: None,
            pending_default_model: false,
            cancel_started: None,
            queued_inputs: Vec::new(),
            pending_dequeue_all: false,
            request_seq: 0,
            disconnected_since: None,
        }
    }
}
