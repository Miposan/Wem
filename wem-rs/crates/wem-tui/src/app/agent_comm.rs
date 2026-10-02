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
    /// 当前题内的光标：0..=options.len()。== options.len() 是客户端自动追加的
    /// 「其它…」项（自由文本）
    pub cursor: usize,
    /// 每题选中的选项索引（多选可多个；「其它」不在其中，见 custom）
    pub selected: Vec<Vec<usize>>,
    /// 每题的「其它」自由文本（None = 未用「其它」）
    pub custom: Vec<Option<String>>,
    /// 正在输入「其它」自由文本（焦点在文本框）
    pub typing: bool,
    /// 非阻塞自动解决窗口（毫秒）；到点未答则按下标 0（推荐项）自动提交
    pub auto_resolution_ms: Option<u64>,
    /// 自动解决的截止时刻（创建时记；用 Instant 便于 tick 比较）
    pub auto_resolve_at: Option<Instant>,
    /// 用户已有任何交互 → 暂停自动解决（对标 Codex 的 snooze）
    pub interacted: bool,
}

impl PendingQuestionCtx {
    /// 当前题的「其它」项下标（= 选项数）
    pub fn other_index(&self) -> usize {
        self.questions
            .get(self.current)
            .map(|q| q.options.len())
            .unwrap_or(0)
    }

    /// 当前题是否多选
    pub fn multi_select(&self) -> bool {
        self.questions
            .get(self.current)
            .is_some_and(|q| q.multi_select)
    }

    /// 整批答案（按 id 映射；空题为未答）
    pub fn build_answers(&self) -> Vec<wem_protocol::event::QuestionAnswer> {
        self.questions
            .iter()
            .enumerate()
            .map(|(i, q)| wem_protocol::event::QuestionAnswer {
                id: q.id.clone(),
                selected: self.selected.get(i).cloned().unwrap_or_default(),
                custom: self.custom.get(i).cloned().flatten(),
            })
            .collect()
    }

    /// 自动解决：给每道尚无答案的题按下标 0（推荐项）填上，返回整批答案
    pub fn auto_resolve_answers(&self) -> Vec<wem_protocol::event::QuestionAnswer> {
        self.questions
            .iter()
            .enumerate()
            .map(|(i, q)| {
                let selected = self.selected.get(i).cloned().unwrap_or_default();
                let custom = self.custom.get(i).cloned().flatten();
                let answered = !selected.is_empty() || custom.is_some();
                wem_protocol::event::QuestionAnswer {
                    id: q.id.clone(),
                    selected: if answered { selected } else { vec![0] },
                    custom,
                }
            })
            .collect()
    }
}

/// 提问的提交结果（key_handling 置位，tick 消费发送）
#[derive(Debug, Clone)]
pub enum QuestionAnswer {
    /// 各问的答案（按 id 映射）
    Picked(Vec<wem_protocol::event::QuestionAnswer>),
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

/// 待发送的输入：目标 + 文本。输入框回车把草稿交给它，tick 消费落到 WS。
/// 目标是输入栏当前跟的视图——观察子 agent 时发给它，否则发给主 agent
#[derive(Debug, Clone)]
pub struct Outgoing {
    /// None = 主 agent；Some(agent) = 子 agent（id 或名字）
    pub agent: Option<String>,
    pub text: String,
}

impl Outgoing {
    /// 发给主 agent
    pub fn to_main(text: String) -> Self {
        Self { agent: None, text }
    }

    /// 发给指定子 agent
    pub fn to_sub(agent: String, text: String) -> Self {
        Self { agent: Some(agent), text }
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
    /// 待发送的输入（目标 + 文本）。sync 提交置位，tick 消费落到 WS——
    /// 目标是主 agent 还是某个子 agent 由它自己带，发送入口只有一个
    pub pending_outgoing: Option<Outgoing>,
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
            pending_outgoing: None,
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

#[cfg(test)]
mod tests {
    use super::*;
    use wem_protocol::event::{QuestionOption, UserQuestion};

    fn q(id: &str, n_opts: usize, multi: bool) -> UserQuestion {
        UserQuestion {
            id: id.into(),
            header: id.into(),
            question: format!("{id}?"),
            detail: None,
            options: (0..n_opts)
                .map(|i| QuestionOption {
                    label: format!("o{i}"),
                    description: String::new(),
                })
                .collect(),
            multi_select: multi,
        }
    }

    fn ctx() -> PendingQuestionCtx {
        PendingQuestionCtx {
            questions: vec![q("a", 2, false), q("b", 3, true)],
            current: 0,
            cursor: 0,
            selected: vec![Vec::new(), Vec::new()],
            custom: vec![None, None],
            typing: false,
            auto_resolution_ms: None,
            auto_resolve_at: None,
            interacted: false,
        }
    }

    /// 回执按 id 映射回问题（不是按下标）——跳题 / 部分回答不错位
    #[test]
    fn build_answers_maps_by_id() {
        let mut c = ctx();
        c.selected[0] = vec![1];
        c.custom[1] = Some("自定义".into());
        let a = c.build_answers();
        assert_eq!(a[0].id, "a");
        assert_eq!(a[0].selected, vec![1]);
        assert_eq!(a[0].custom, None);
        assert_eq!(a[1].id, "b");
        assert_eq!(a[1].custom.as_deref(), Some("自定义"));
    }

    /// 自动解决：已答的题保留，未答的题按下标 0（推荐项）填上
    #[test]
    fn auto_resolve_fills_recommended() {
        let mut c = ctx();
        c.selected[0] = vec![1];
        let a = c.auto_resolve_answers();
        assert_eq!(a[0].selected, vec![1], "已答保留");
        assert_eq!(a[1].selected, vec![0], "未答按下标 0 填");
    }

    /// 「其它」项的下标 = 选项数（客户端自动追加，模型不写）
    #[test]
    fn other_index_is_options_len() {
        assert_eq!(ctx().other_index(), 2, "a 题 2 选项 → 「其它」下标 2");
    }
}
