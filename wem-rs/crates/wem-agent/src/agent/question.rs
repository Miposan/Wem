//! 提问的一问一答 — ask_user 的词汇（内核这一份）。
//!
//! 出线的另一份同名（wem-protocol 的 UserQuestion / QuestionOption / QuestionAnswer
//! / QuestionReply / QuestionResolution），由 daemon 投影过去；回执走 RPC 进来，
//! 也在 daemon 那一层翻成这里的形状。那边加一档结束原因，投影先编译不过。
//!
//! 三段路：内核问（Question 随 AgentUpdate::UserQuestionRequired 广播）→ 用户答
//! （QuestionReply 从回执进等待槽）→ 内核把答案编成工具结果回给模型。

/// 一问：标题 + 正文 + 选项，答案按稳定 id 映射回（跳题 / 部分回答不错位）。
/// kernel 只负责把问题和选项说清楚；「其它」自由文本项由客户端追加
#[derive(Debug, Clone)]
pub struct Question {
    /// 稳定标识（snake_case；答案按它映射回问题）
    pub id: String,
    /// 短标题（浮层行首标签，≤12 字，如「范围」）
    pub header: String,
    /// 完整问题文字
    pub question: String,
    /// 辅助文本（随问题渲染，不进选项标签；可为空）
    pub detail: Option<String>,
    /// 2-4 个选项（不含「其它」）
    pub options: Vec<QuestionOption>,
    /// 是否允许多选（缺省单选）
    pub multi_select: bool,
}

/// 提问选项
#[derive(Debug, Clone)]
pub struct QuestionOption {
    pub label: String,
    /// 选项说明（浮层副文字；可为空）
    pub description: String,
}

/// 一问的答案：按 id 映射回问题
#[derive(Debug, Clone)]
pub struct QuestionAnswer {
    /// 对应 Question.id
    pub id: String,
    /// 选中的选项索引（多选可 >1；空 = 未选 / 跳过）
    pub selected: Vec<usize>,
    /// 「其它」自由文本（选中自定义项时携带）
    pub custom: Option<String>,
}

/// 一批提问回执：答案（未答的题在这里是空 selected）+ 结束原因
#[derive(Debug, Clone)]
pub struct QuestionReply {
    pub answers: Vec<QuestionAnswer>,
    pub resolution: QuestionResolution,
}

/// 提问回执的结束原因：区分「用户作答」「超时自动继续」「用户放弃」。
/// 只传答案会让模型与历史无法分辨「用户选了 A」和「用户没答、按推荐继续」
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuestionResolution {
    Answered,
    Auto,
    Dismissed,
}
