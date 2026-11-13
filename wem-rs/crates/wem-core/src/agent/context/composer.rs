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
    super::validate::truncate_tool_results(&mut messages, input.context_budget);
    super::validate::ensure_tool_pairing(&mut messages);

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
    ProviderMessage {
        role,
        content: message.content.clone(),
    }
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
}
