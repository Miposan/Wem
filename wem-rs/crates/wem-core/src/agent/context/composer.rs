//! 纯组装器 — 把本 Step 的候选消息变成冻结的 ModelContext。
//!
//! 这里不做 IO、不调用模型、不改 ContextManager 状态。异步环境采集、项目
//! 说明书加载和压缩兜底留在 pipeline；本模块只负责出口验证、角色投影和
//! 组装产物构造，便于用同样输入做确定性测试。

use wem_protocol::message::{Message, MessageKind, ProviderMessage, Role};

use super::{ContextEntry, ModelContext};
use crate::agent::tools::AgentToolSet;

pub(crate) struct CompositionInput {
    pub(crate) messages: Vec<Message>,
    pub(crate) system: String,
    pub(crate) runtime: String,
    pub(crate) tool_set: AgentToolSet,
    pub(crate) context_budget: u32,
}

pub(crate) struct CompositionOutput {
    pub(crate) context: ModelContext,
}

pub(crate) fn compose(input: CompositionInput) -> Result<CompositionOutput, String> {
    let mut messages = input.messages;
    super::validate::sanitize_model_messages(&mut messages, input.context_budget);

    let mut entries = vec![
        ContextEntry::System(input.system),
        ContextEntry::ToolSet(input.tool_set),
    ];
    if !input.runtime.is_empty() {
        entries.push(ContextEntry::Runtime {
            initial: true,
            content: input.runtime,
        });
    }
    entries.extend(messages.into_iter().map(|message| match message.kind {
        MessageKind::Environment => ContextEntry::Runtime {
            initial: false,
            content: message.text_content().unwrap_or_default().to_string(),
        },
        MessageKind::Hook => ContextEntry::Hook(message),
        _ => ContextEntry::Message(message),
    }));
    let estimated_tokens = super::usage::estimate_entries(&entries);

    let output = CompositionOutput {
        context: ModelContext {
            entries,
            estimated_tokens,
        },
    };
    output.context.validate()?;
    Ok(output)
}

pub(super) fn project(message: &Message) -> ProviderMessage {
    let role = match message.kind {
        MessageKind::Assistant => Role::Assistant,
        _ => Role::User,
    };
    let mut content = message.content.clone();
    for block in &mut content {
        if let wem_protocol::message::ContentBlock::ToolResult {
            content,
            artifact: Some(artifact),
            ..
        } = block
        {
            content.insert(
                0,
                wem_protocol::message::ContentBlock::Text {
                    text: artifact.model_reference(),
                },
            );
        }
    }
    ProviderMessage { role, content }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compose_projects_sources_and_freezes_the_estimate() {
        let registry = crate::agent::tools::AppRegistry::new();
        let tool_set = crate::agent::tools::AgentToolSet::resolve(
            &registry,
            crate::agent::tools::ToolRole::Main,
            &[],
            &[],
            0,
        );
        let text = "1234567890".to_string();
        let assistant = Message::assistant(text.clone());
        let output = compose(CompositionInput {
            messages: vec![Message::user(text.clone()), assistant],
            system: text.clone(),
            runtime: String::new(),
            tool_set,
            context_budget: 100_000,
        })
        .unwrap();

        let messages = output.context.provider_messages();
        assert_eq!(messages[0].role, Role::User);
        assert_eq!(messages[1].role, Role::Assistant);
        assert!(output.context.estimated_tokens > 0);
        assert_eq!(
            output.context.estimated_tokens,
            super::super::usage::estimate_entries(&output.context.entries)
        );
    }

    #[test]
    fn artifact_reference_survives_context_constraint() {
        let registry = crate::agent::tools::AppRegistry::new();
        let tool_set = crate::agent::tools::AgentToolSet::resolve(
            &registry,
            crate::agent::tools::ToolRole::Main,
            &[],
            &[],
            0,
        );
        let call = Message::from_parts(
            wem_protocol::message::MessageSender::new(
                wem_protocol::message::MessageSender::ASSISTANT,
            ),
            MessageKind::Assistant,
            vec![wem_protocol::message::ContentBlock::ToolUse {
                id: "call-1".into(),
                name: "shell_exec".into(),
                input: serde_json::json!({}),
            }],
        );
        let result = Message::from_parts(
            wem_protocol::message::MessageSender::tool("shell_exec"),
            MessageKind::ToolResult,
            vec![wem_protocol::message::ContentBlock::ToolResult {
                tool_use_id: "call-1".into(),
                content: vec![wem_protocol::message::ContentBlock::Text {
                    text: "x".repeat(20_000),
                }],
                is_error: false,
                artifact: Some(wem_protocol::message::ToolArtifactRef {
                    path: "C:/tools/result.txt".into(),
                    original_bytes: 50_000,
                }),
            }],
        );
        let output = compose(CompositionInput {
            messages: vec![call, result],
            system: String::new(),
            runtime: String::new(),
            tool_set,
            context_budget: 100_000,
        })
        .unwrap();

        let projected = output.context.provider_messages();
        let block = projected
            .iter()
            .flat_map(|message| &message.content)
            .find(|block| {
                matches!(
                    block,
                    wem_protocol::message::ContentBlock::ToolResult { .. }
                )
            })
            .expect("expected tool result");
        let wem_protocol::message::ContentBlock::ToolResult { content, .. } = block else {
            panic!("expected tool result");
        };
        let wem_protocol::message::ContentBlock::Text { text } = &content[0] else {
            panic!("expected artifact reference");
        };
        assert!(text.contains("C:/tools/result.txt"));
        assert!(text.contains("50000 bytes"));
    }
}
