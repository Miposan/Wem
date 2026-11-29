//! 输入怎么投递，一轮运行怎么收尾。

use crate::wire::agent::kind::MAIN_AGENT_ID;
use serde::{Deserialize, Serialize};
use ts_rs::TS;

use crate::wire::agent::message::Message;

/// 排队等待投递的一条输入。
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct QueuedInput {
    pub id: String,
    pub text: String,
    /// "next_step" 或 "next_turn"
    pub timing: String,
}

/// session.dequeue 的返回：撤回的那条排队输入的正文（客户端塞回输入框，
/// 让用户接着改）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DequeuedInput {
    pub text: String,
}

/// 一轮 Run 的终态类别。它记录事实，不进入模型上下文。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum RunOutcome {
    Completed,
    Cancelled,
    Failed,
}

/// 写入对话日志的 Run 终态事实。
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct RunEnded {
    pub outcome: RunOutcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub at: String,
}

/// 消息投递模式（忙时生效；会话空闲时两种都直接开工）。
/// 语义：两档投递时机
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default, TS)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryMode {
    /// 下一个 step：模型本轮就看到（即时纠正「别动测试文件」这类）
    Steer,
    /// 下一个 loop：run 终止判定时续跑（缺省——「干完顺手把文档也更新了」）
    #[default]
    FollowUp,
}

/// 入站消息的来源。
///
/// 队列里混着用户输入、子 agent 汇报、任务完成通知、定时唤醒与系统提示——
/// 来源是结构化属性（不靠文本前缀猜）：模型侧据此打来源标记，
/// 客户端据此选渲染样式，队列据此排优先级。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum InboundSource {
    /// 用户输入（唯一可撤回、可编辑的来源）
    User,
    /// 后台任务完成 / 失败
    Task { id: String },
    /// 后台任务的周期进度（只在有新增输出时报；不唤醒空闲 agent）
    TaskProgress { id: String },
    /// 子 agent 交回主 agent 的汇报
    SubAgent { id: String, name: String },
    /// 定时唤醒（agent 自己设的提醒）
    Timer,
    /// 系统提示（hook、错误、环境变化）
    System,
}

impl InboundSource {
    /// 队列内排序权重：越小越先被消费。
    ///
    /// 任务完成与定时唤醒排最前——它们是模型正在等的「答案」，越早进上下文
    /// 越好；用户输入其次（同一边界内才比先后，抢占不存在）；子 agent 汇报
    /// 再次，系统提示最后。
    pub fn priority(&self) -> u8 {
        match self {
            Self::Task { .. } | Self::Timer => 0,
            Self::User => 1,
            // 进度是过程信息：排在用户输入之后——它不该把人的话挤到后面
            Self::TaskProgress { .. } => 2,
            Self::SubAgent { .. } => 3,
            Self::System => 4,
        }
    }

    /// 是否在对话流里显示。机器事件（任务完成、定时唤醒）人类不想读——
    /// 它们进上下文但不进界面；用户输入与子 agent 汇报照常显示
    pub fn shown_in_chat(&self) -> bool {
        matches!(self, Self::User | Self::SubAgent { .. } | Self::System)
    }

    /// 该来源能否唤醒空闲 agent。
    ///
    /// 完成通知、子 agent 汇报、定时器都是「有人在等的答案」，可以叫醒；
    /// 进度报告只是过程——每次都叫醒等于把自激循环重新装回去
    pub fn wakes(&self) -> bool {
        !matches!(self, Self::TaskProgress { .. })
    }

    /// 模型可见的来源前缀。注入文本统一以它打头——模型据此区分
    /// 「用户说的」与「机器报的」，不用从文案里猜
    pub fn label(&self) -> String {
        match self {
            Self::User => String::new(),
            Self::Task { id } => format!("[task {id}]"),
            Self::TaskProgress { id } => format!("[task {id} progress]"),
            Self::SubAgent { name, .. } => format!("[sub agent {name}]"),
            Self::Timer => "[timer]".to_string(),
            Self::System => "[system]".to_string(),
        }
    }

    /// 该来源的一条入站文本消息（进历史后仍可辨来源）。
    ///
    /// 来源与消息身份（类别 + 发送者）的对应只此一份：服务端落库与客户端
    /// 实时投影都从它取，两边不会各判各的
    pub fn message(&self, text: impl Into<String>) -> Message {
        use crate::wire::agent::content::ContentBlock;
        use crate::wire::agent::sender::MessageSender;
        let text = text.into();
        match self {
            Self::User => Message::user_blocks(
                MessageSender::agent(MAIN_AGENT_ID),
                vec![ContentBlock::Text { text }],
            ),
            Self::Task { id } => Message::notice(MessageSender::new(format!("task:{id}")), text),
            Self::TaskProgress { id } => {
                Message::notice(MessageSender::new(format!("task-progress:{id}")), text)
            }
            Self::SubAgent { id, .. } => Message::sub_agent(MessageSender::agent(id), text),
            Self::Timer => Message::notice(MessageSender::new("timer"), text),
            Self::System => Message::notice(MessageSender::new("system"), text),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::InboundSource;
    use crate::wire::agent::message::MessageKind;

    /// 任务进度是过程信息：不唤醒空闲 agent（否则后台任务自己把自己叫醒，
    /// 又装回了自激循环），也不进对话流（人类不想读机器心跳）。
    /// 它仍在排队、仍按优先级让位给用户输入——内容不丢，只是不主动叫人
    #[test]
    fn task_progress_never_wakes_and_stays_out_of_chat() {
        let source = InboundSource::TaskProgress { id: "bg-1".into() };
        assert!(!source.wakes());
        assert!(!source.shown_in_chat());
        assert_eq!(source.priority(), 2);
        assert_eq!(source.label(), "[task bg-1 progress]");
        let message = source.message("60%");
        assert_eq!(message.kind(), MessageKind::Notice);
        assert_eq!(message.sender().as_str(), "task-progress:bg-1");

        // 对照组：完成通知必须能叫醒人，否则「任务跑完了没人管」
        let done = InboundSource::Task { id: "bg-1".into() };
        assert!(done.wakes());
    }
}
