//! SessionEvent — 会话事件类型（事件流本体的载荷模型）


use serde::{Deserialize, Serialize};

use wem_protocol::message::Message;
use wem_protocol::session::AgentConfig;

/// loop 结束原因（崩溃恢复时合成 interrupted 闭合）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LoopEndReason {
    /// 正常完成（模型不再调用工具）
    Completed,
    /// 进程中断（崩溃恢复合成 / daemon 被 kill）
    Interrupted,
    /// 用户主动取消（Ctrl+C / abort）
    Aborted,
    /// 执行错误终止（连续失败保护 / provider 不可用等）
    Failed,
}

/// 后台执行单元的落定结局
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskOutcome {
    Done,
    Failed,
    Cancelled,
    /// daemon 重启打断的进行中任务（恢复时改标此结局，支持重新发起）
    Interrupted,
}

/// 主 agent 的固定 actor 标识（事件流 actor 列的约定值；主 agent 恒为它）
pub const MAIN_ACTOR: &str = "main";
/// 用户参与者的固定 actor 标识
pub const USER_ACTOR: &str = "user";

/// 会话事件（data 列的载荷模型；type/actor 是行级列）
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SessionEvent {
    /// 会话元信息（落盘物化标志：首条用户消息时写）。
    /// 会话定格的全部事实：工作目录 + 主 agent 配置——resume 时一个事件
    /// 读全（执行能力恢复的真相来源）。成员机制的群聊语义已撤：固定
    /// user / main 两个角色，隐含在事件的 actor 约定里，不单独登记
    Meta {
        workspace: Option<String>,
        #[serde(default)]
        main_agent: AgentConfig,
    },
    /// 一次执行开始（actor 列标明执行者）。
    /// agent_id：哪个 agent 的 loop（None = 主 agent / 旧流）
    LoopStart {
        #[serde(default)]
        agent_id: Option<String>,
    },
    /// 一次执行结束
    LoopEnd {
        reason: LoopEndReason,
        #[serde(default)]
        agent_id: Option<String>,
    },
    /// 对话消息（user / assistant；tool_use/tool_result 在 Message 内容块里）。
    /// actor 列区分发言人（"user" 或 agent_id）。
    /// source 是账本标注的输入来源（重放恢复后上下文仍知每条从哪来）；
    /// None = assistant（模型产出非输入）。旧流无此字段（serde default），
    /// 派生时按内容与 actor 归位
    Message {
        message: Message,
        #[serde(default)]
        source: Option<wem_protocol::session::MessageSource>,
    },
    /// 压缩投影标记：此前（该 agent 视角的）全部消息被摘要遮蔽。
    /// 不改写历史——原始事件永在盘上，派生时跳过被遮蔽段。
    /// 只落在 tool_use↔tool_result 配对完整边界。
    CompactBoundary {
        /// 视角 agent（None = 会话级通用视角；多 agent 各自压缩用）
        agent_id: Option<String>,
        /// 摘要消息（派生时作为历史头部插入）
        summary: Message,
        /// 保留尾部（compact_keep_tail 条）：事件按落流顺序无法区分「被遮蔽」
        /// 与「保留」，不带上它重放会丢掉压缩特意留下的近期上下文。
        /// 旧流无此字段（serde default 空）——旧会话重启后尾部缺失，按不兼容原则接受
        #[serde(default)]
        retained_tail: Vec<Message>,
    },
    /// 对话清空（/clear）：此前（该 agent 视角的）全部消息作废，派生视图从这里
    /// 重来。与压缩的区别是「没有摘要也没有保留尾部」——压缩是换一种说法继续，
    /// 清空是重新开始。落在流上是持久事实：恢复会话看到的就是清空后的样子
    Cleared {
        /// 视角 agent（None = 会话级 / 主 agent）
        agent_id: Option<String>,
    },
    /// fork 出生：主 agent 的执行封装为 Sub agent 送后台（边界事件，
    /// session 流里的唯一足迹；执行细节进任务私有流）。
    /// 变体已定义、写入路径随 fork 实施接线
    TaskForked {
        task_id: String,
        summary: String,
    },
    /// 后台单元落定（fork 型 Sub；派发型 Sub 用交回事件，随子 agent 立项定义）。
    /// 变体已定义、写入路径随 fork 实施接线
    TaskSettled {
        task_id: String,
        outcome: TaskOutcome,
        summary: String,
    },
    /// 计划更新（update_plan 提交的完整计划）：会话事实——恢复时重放
    /// 取最后一条即当前计划；实时 UI 显示走 AgentEvent::PlanUpdated
    PlanUpdated {
        plan: Vec<wem_protocol::event::PlanStep>,
    },
    /// 输入入队（忙时投递，02 末节）：排队等待被消费的用户消息。
    /// id 供 InputClaimed 对账；崩溃恢复靠「已 queued 未 claimed」重投
    InputQueued {
        id: String,
        delivery: wem_protocol::session::DeliveryMode,
        message: Message,
    },
    /// 输入出队（排空落账）：被消费条目的 id 清单。消息内容本身会另以
    /// 正常 user 消息落流（排空不单独广播——03 末节排空语义）
    InputClaimed {
        ids: Vec<String>,
    },
}

impl SessionEvent {
    /// 各事件的 type 列名（写入与查询共用；查询侧别手写字符串——
    /// 曾经查询写 'meta'、写入写 'session_meta'，漂移静默落空：
    /// 物化读不到 workspace、恢复读不到配置。与 type_name 的一致性
    /// 由本文件 tests 锁死，改名字只改这里）
    pub const META_TYPE_NAME: &str = "session_meta";
    /// 清空边界的事件类型名
    pub const CLEARED_TYPE_NAME: &str = "cleared";
    pub const MESSAGE_TYPE_NAME: &str = "message";
    pub const LOOP_START_TYPE_NAME: &str = "loop_start";
    pub const LOOP_END_TYPE_NAME: &str = "loop_end";

    /// 事件类型标识（存 type 列；Self::type_name 的逆）
    pub fn type_name(&self) -> &'static str {
        match self {
            Self::Meta { .. } => Self::META_TYPE_NAME,
            Self::LoopStart { .. } => Self::LOOP_START_TYPE_NAME,
            Self::LoopEnd { .. } => Self::LOOP_END_TYPE_NAME,
            Self::Message { .. } => Self::MESSAGE_TYPE_NAME,
            Self::CompactBoundary { .. } => "compact_boundary",
            Self::Cleared { .. } => "cleared",
            Self::TaskForked { .. } => "task_forked",
            Self::TaskSettled { .. } => "task_settled",
            Self::PlanUpdated { .. } => "plan_updated",
            Self::InputQueued { .. } => "input_queued",
            Self::InputClaimed { .. } => "input_claimed",
        }
    }

    /// 是否为消息事件（计数 / title 派生用）
    pub fn is_message(&self) -> bool {
        matches!(self, Self::Message { .. })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 查询侧常量与 type_name 的 match 分支绑死：改事件名只改常量一处，
    /// 任何一侧漂移都会在这里红（曾经 'meta' vs 'session_meta' 漂移，
    /// 静默落空很久才被发现）
    #[test]
    fn type_name_constants_stay_in_sync() {
        assert_eq!(
            SessionEvent::Meta { workspace: None, main_agent: Default::default() }.type_name(),
            SessionEvent::META_TYPE_NAME,
        );
        assert_eq!(
            SessionEvent::Message { message: Message::user("x"), source: None }.type_name(),
            SessionEvent::MESSAGE_TYPE_NAME,
        );
        assert_eq!(
            SessionEvent::LoopStart { agent_id: None }.type_name(),
            SessionEvent::LOOP_START_TYPE_NAME,
        );
        assert_eq!(
            SessionEvent::LoopEnd { reason: LoopEndReason::Completed, agent_id: None }.type_name(),
            SessionEvent::LOOP_END_TYPE_NAME,
        );
        assert_eq!(
            SessionEvent::Cleared { agent_id: None }.type_name(),
            "cleared",
        );
    }
}
