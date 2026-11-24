//! 消息投影 — Message 到 ChatEntry 的唯一显示协议
//!
//! 两条渲染路径共用这一份投影，同一条消息无论从哪条路径来都长一个样：
//! - 实时：handle_agent_event 收到 InputClaimed，按服务端落库的同一形态
//!   构造消息后投影（agent_events.rs）
//! - 重建：rebuild_entries 读历史逐条投影（session_ops.rs，恢复会话与
//!   子 agent 观察视图的存档装载都走它）
//!
//! 此前两条路径各维护一套 match 与过滤，改了这边忘那边——实拍症状是
//! 任务完成通知实时不显示、重启后冒出来。显示决策收敛到这里之后，
//! 这类漂移在结构上不可能再发生。

use wem_protocol::agent::message::{ContentBlock, Message, MessageKind, MessageSender};

use super::chat::ChatEntry;

/// 压缩摘要的固定前缀（写入侧见 wem-core compact.rs：内存里是 User 形态，
/// 落账本时改标 kind = Compact）。它不是谁说的话，是折叠历史的可见替身，
/// 按 SystemInfo 呈现——两种形态都认
const COMPACT_SUMMARY_PREFIX: &str = "[Summary of earlier conversation:";

/// 消息 → 对话条目的唯一投影。
/// 实时路径（handle_agent_event 收到 InputClaimed）与历史重建路径
/// （rebuild_entries 读库）都经过这里——显示协议只有这一份，不可能漂移。
///
/// 不进对话流的消息（返回 None）：
/// - Notice 且非 system 来源（任务完成 / 定时唤醒 / 进度报告）
/// - SYSTEM sender 且非 Notice（注入用，不是对话内容。注意 sender "system"
///   同时是系统提示的来源标记，只有 Notice 形态是给人看的——回退通知、
///   系统来源的排队输入——不能一条 sender 过滤连带埋掉）
/// - Environment / Hook / Compact（不进对话流的注入类；压缩摘要是例外）
/// - ToolResult 单独处理（由工具卡渲染，不在这里）
pub fn project_message(msg: &Message) -> Option<ChatEntry> {
    // 注入类（环境注入等）：SYSTEM sender 且非 Notice。判据顺序与上面注释
    // 一致——先放行 Notice 形态的系统提示，再拦真正的注入
    if msg.sender.as_str() == MessageSender::SYSTEM && msg.kind != MessageKind::Notice {
        return None;
    }
    // 机器事件：Notice 且非 system 来源 = 任务完成 / 定时唤醒 / 进度报告。
    // 进上下文不进对话流——人类不想读机器心跳，界面上它们只是静默的状态变化
    if msg.kind == MessageKind::Notice && msg.sender.as_str() != MessageSender::SYSTEM {
        return None;
    }
    let text = visible_text(msg);
    // 压缩摘要：历史折叠的替身，不冒充任何人的发言
    if text.starts_with(COMPACT_SUMMARY_PREFIX)
        && matches!(msg.kind, MessageKind::User | MessageKind::Compact)
    {
        return Some(ChatEntry::SystemInfo { text });
    }
    match msg.kind {
        MessageKind::User => (!text.is_empty()).then_some(ChatEntry::UserMessage { text }),
        // 子 agent 汇报：带名字的单行，不冒充用户消息
        MessageKind::SubAgent => Some(ChatEntry::SystemInfo {
            text: sub_agent_line(&text),
        }),
        // 到这里的 Notice 必是 system 来源：系统提示（回退通知 / 系统来源的
        // 排队输入），与 SystemNotice 事件同一种呈现
        MessageKind::Notice => Some(ChatEntry::SystemInfo {
            text: format!("ℹ {}", strip_system_label(&text)),
        }),
        MessageKind::Assistant => assistant_entry(msg),
        MessageKind::ToolResult
        | MessageKind::Environment
        | MessageKind::Hook
        | MessageKind::Compact => None,
    }
}

// ─── 组装辅助 ─────────────────────────────────────────────

/// 消息的可显示文本：Text 块逐条拼接；图片以占位行并入——图片是消息的
/// 一部分，不是独立提示条（终端内嵌图片渲染是后续课题）。Thinking /
/// ToolUse / ToolResult 块不是文本，跳过
fn visible_text(msg: &Message) -> String {
    let mut lines = Vec::new();
    for block in &msg.content {
        match block {
            ContentBlock::Text { text } => lines.push(text.clone()),
            ContentBlock::Image { path } => lines.push(format!("[image] {path}")),
            _ => {}
        }
    }
    lines.join("\n")
}

/// 子 agent 汇报行：从来源标签里取回名字，还原成带名字的单行。标签由
/// InboundSource::label 在注入时加上（格式固定「[sub agent 名字]」+ 空格），
/// 这里做它的逆运算；标签不在（手工构造 / 旧数据）就原样显示
fn sub_agent_line(text: &str) -> String {
    let Some(rest) = text.strip_prefix("[sub agent ") else {
        return text.to_string();
    };
    let Some(close) = rest.find("] ") else {
        return text.to_string();
    };
    let name = &rest[..close];
    let report = &rest[close + 2..];
    format!("🤖 {name}：{report}")
}

/// 系统提示文本：剥掉排队路径注入时加的「[system]」来源标签；回退通知
/// 直接写原文（不带标签），剥不到就原样保留
fn strip_system_label(text: &str) -> &str {
    text.strip_prefix("[system] ").unwrap_or(text)
}

/// 助手消息投影：正文 + 思考。思考挂在正文下面（AssistantText 的字段），
/// 不独立成条；纯思考轮（流截断时出现）用空正文承载，不丢显示。
/// ToolUse 块不在这里——它与后续消息的 tool_result 跨消息配对成工具卡，
/// 由 rebuild_entries 的配对逻辑渲染
fn assistant_entry(msg: &Message) -> Option<ChatEntry> {
    let thinking = msg.content.iter().find_map(|b| match b {
        ContentBlock::Thinking { text, .. } => Some(text.clone()),
        _ => None,
    });
    let text = msg.content.iter().find_map(|b| match b {
        ContentBlock::Text { text } if !text.trim().is_empty() => Some(text.clone()),
        _ => None,
    });
    // 无正文也无思考（纯工具轮）：没有对话条目，只有工具卡
    if text.is_none() && thinking.is_none() {
        return None;
    }
    Some(ChatEntry::AssistantText {
        text: text.unwrap_or_default(),
        thinking,
        // 惰性解析缓存：首次渲染时才解析 Markdown（字段类型见 ChatEntry）
        parsed: std::cell::OnceCell::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn msg(sender: &str, kind: MessageKind, text: &str) -> Message {
        Message::from_parts(
            MessageSender::new(sender),
            kind,
            vec![ContentBlock::Text {
                text: text.to_string(),
            }],
        )
    }

    // ─── 必须显示的来源 ──────────────────────────────────

    /// 用户输入是对话流的正式条目
    #[test]
    fn user_message_projects_to_user_entry() {
        assert!(matches!(
            project_message(&msg("user", MessageKind::User, "你好")),
            Some(ChatEntry::UserMessage { text }) if text == "你好"
        ));
    }

    /// 系统来源的 Notice（系统来源的排队输入）按系统提示显示；注入时带的
    /// 「[system]」标签剥掉——那是给模型看的来源标记，不是界面文案
    #[test]
    fn system_notice_projects_with_label_stripped() {
        assert!(matches!(
            project_message(&msg("system", MessageKind::Notice, "[system] 连接已恢复")),
            Some(ChatEntry::SystemInfo { text }) if text == "ℹ 连接已恢复"
        ));
    }

    /// 回退通知也是 system 来源的 Notice，但写入时不带标签——剥不到就原样
    #[test]
    fn rewind_notice_projects_as_is() {
        assert!(matches!(
            project_message(&msg("system", MessageKind::Notice, "已撤销到快照点 p1")),
            Some(ChatEntry::SystemInfo { text }) if text == "ℹ 已撤销到快照点 p1"
        ));
    }

    /// 子 agent 汇报：带名字的单行（名字从注入时加的来源标签里取回），
    /// 不冒充用户消息
    #[test]
    fn sub_agent_report_becomes_named_line() {
        let report = msg(
            "agent:sub-1",
            MessageKind::SubAgent,
            "[sub agent 检索员] 找到了三个候选",
        );
        assert!(matches!(
            project_message(&report),
            Some(ChatEntry::SystemInfo { text }) if text == "🤖 检索员：找到了三个候选"
        ));
    }

    /// 标签不在（旧数据 / 手工构造）：原样显示，不丢内容
    #[test]
    fn sub_agent_without_label_displays_raw_text() {
        assert!(matches!(
            project_message(&msg("agent:sub-1", MessageKind::SubAgent, "裸汇报")),
            Some(ChatEntry::SystemInfo { text }) if text == "裸汇报"
        ));
    }

    /// 助手消息：正文成条，思考挂在正文下面（不独立成条）
    #[test]
    fn assistant_text_carries_thinking() {
        let m = Message::from_parts(
            MessageSender::new(MessageSender::ASSISTANT),
            MessageKind::Assistant,
            vec![
                ContentBlock::Thinking {
                    text: "先想一下".into(),
                    signature: None,
                },
                ContentBlock::Text {
                    text: "结论".into(),
                },
            ],
        );
        assert!(matches!(
            project_message(&m),
            Some(ChatEntry::AssistantText { text, thinking: Some(t), .. })
                if text == "结论" && t == "先想一下"
        ));
    }

    /// 纯思考轮（流截断）：空正文承载思考，不丢显示
    #[test]
    fn assistant_thinking_only_survives_with_empty_text() {
        let m = Message::from_parts(
            MessageSender::new(MessageSender::ASSISTANT),
            MessageKind::Assistant,
            vec![ContentBlock::Thinking {
                text: "只想到一半".into(),
                signature: None,
            }],
        );
        assert!(matches!(
            project_message(&m),
            Some(ChatEntry::AssistantText { text, thinking: Some(t), .. })
                if text.is_empty() && t == "只想到一半"
        ));
    }

    /// 纯工具轮：没有对话条目（工具卡由 rebuild_entries 的配对逻辑渲染）
    #[test]
    fn assistant_tool_only_has_no_chat_entry() {
        let m = Message::from_parts(
            MessageSender::new(MessageSender::ASSISTANT),
            MessageKind::Assistant,
            vec![ContentBlock::ToolUse {
                id: "t1".into(),
                name: "read_file".into(),
                input: serde_json::json!({"path": "a.rs"}),
            }],
        );
        assert!(project_message(&m).is_none());
    }

    /// 压缩摘要：历史折叠的替身，按系统信息呈现。内存里是 User 形态、
    /// 账本里是 Compact 形态，两种都认
    #[test]
    fn compact_summary_renders_as_system_info() {
        for kind in [MessageKind::User, MessageKind::Compact] {
            let m = msg(
                "user",
                kind,
                "[Summary of earlier conversation: 做完了重构]",
            );
            assert!(
                matches!(
                    project_message(&m),
                    Some(ChatEntry::SystemInfo { text })
                        if text == "[Summary of earlier conversation: 做完了重构]"
                ),
                "kind {kind:?} 的摘要都该显示"
            );
        }
    }

    /// 用户消息的图片附件并入正文（占位行）：图片是消息的一部分
    #[test]
    fn user_image_folds_into_the_message() {
        let m = Message::from_parts(
            MessageSender::new(MessageSender::USER),
            MessageKind::User,
            vec![
                ContentBlock::Text {
                    text: "看这张图".into(),
                },
                ContentBlock::Image {
                    path: "C:/up/a.png".into(),
                },
            ],
        );
        assert!(matches!(
            project_message(&m),
            Some(ChatEntry::UserMessage { text })
                if text == "看这张图\n[image] C:/up/a.png"
        ));
    }

    // ─── 必须不显示的来源 ──────────────────────────────

    /// 机器事件（任务完成 / 定时唤醒 / 进度报告）进上下文不进对话流
    #[test]
    fn machine_notices_stay_out() {
        assert!(
            project_message(&msg("task:t1", MessageKind::Notice, "[task t1] 构建完成")).is_none()
        );
        assert!(
            project_message(&msg(
                "task-progress:t1",
                MessageKind::Notice,
                "[task t1 progress] 60%"
            ))
            .is_none()
        );
        assert!(project_message(&msg("timer", MessageKind::Notice, "[timer] 回来看看")).is_none());
    }

    /// 注入类：Environment / Hook / Compact 不是对话内容
    #[test]
    fn injection_kinds_stay_out() {
        assert!(
            project_message(&msg(
                MessageSender::ENVIRONMENT,
                MessageKind::Environment,
                "cwd 变了"
            ))
            .is_none()
        );
        assert!(project_message(&msg("hook", MessageKind::Hook, "hook 输出")).is_none());
        assert!(project_message(&msg("user", MessageKind::Compact, "普通压缩检查点")).is_none());
    }

    /// SYSTEM sender 且非 Notice：注入用（防御位——现有生产写入都配 Notice，
    /// 将来谁用 system sender 写别的，默认不进对话流）
    #[test]
    fn system_sender_non_notice_stays_out() {
        assert!(
            project_message(&msg(
                MessageSender::SYSTEM,
                MessageKind::Environment,
                "注入"
            ))
            .is_none()
        );
    }

    /// ToolResult 不在投影里：由工具卡配对逻辑渲染
    #[test]
    fn tool_result_is_left_to_tool_cards() {
        assert!(
            project_message(&msg(MessageSender::TOOL, MessageKind::ToolResult, "输出")).is_none()
        );
    }
}
