//! 收件箱 — 投递给 agent 的输入：谁发的、什么时候生效、排队时是什么样。
//!
//! 队列本身与投递点（step 边界）在 runtime/agent.rs；这里只有「来源」与「档位」
//! 这两个所有投递方都要说的词，以及排队区的读模型 QueuedInput。出线的那一份在
//! wem-protocol 的 wire/agent/run，由 daemon 投影。

use serde::Serialize;

/// 入站消息的来源。
///
/// 队列里混着用户输入、子 agent 汇报、任务完成通知、定时唤醒与系统提示——
/// 来源是结构化属性（不靠文本前缀猜）：模型侧据此打来源标记，客户端据此选
/// 渲染样式，队列据此排优先级。
#[derive(Debug, Clone, PartialEq, Eq)]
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
}

/// 投递档位：这条输入最早什么时候能进窗口
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryTiming {
    /// 并入当前轮：下一个 step 边界
    NextStep,
    /// 等本轮结束：模型不再要工具时；队列非空就续跑
    #[default]
    NextTurn,
}

/// 排队等待投递的一条输入（排队区读模型）：id 是入队账的凭据，
/// timing 说清「下一步生效」还是「本轮结束后」
#[derive(Debug, Clone)]
pub struct QueuedInput {
    pub id: String,
    pub text: String,
    pub timing: DeliveryTiming,
}
