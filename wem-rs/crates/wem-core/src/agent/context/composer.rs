//! 纯组装器 — 把本 Step 的候选视图变成冻结的 AssembledContext。
//!
//! 这里不做 IO、不调用模型、不改 ContextManager 状态。异步环境采集、项目
//! 说明书加载和压缩兜底留在 pipeline；本模块只负责出口验证、角色投影和
//! 组装产物构造，便于用同样输入做确定性测试。

use wem_protocol::message::{Message, MessageKind, ProviderMessage, Role};

use super::{AssembledContext, estimate_tokens};
use crate::agent::tools::AgentToolSet;

pub(crate) struct CompositionInput {
    pub(crate) messages: Vec<Message>,
    pub(crate) system: String,
    pub(crate) tool_set: AgentToolSet,
    pub(crate) max_context_tokens: u32,
}

pub(crate) struct CompositionOutput {
    pub(crate) context: AssembledContext,
    /// 出口验证后的消息。ContextManager 用它做来源分账和真实用量校准。
    pub(crate) messages: Vec<Message>,
}

pub(crate) fn compose(input: CompositionInput) -> CompositionOutput {
    let mut messages = input.messages;
    super::validate::truncate_tool_results(&mut messages, input.max_context_tokens);
    super::validate::ensure_tool_pairing(&mut messages);

    let mut estimated_tokens = super::usage::estimate_text_tokens(&input.system);
    estimated_tokens += estimate_tokens(&messages);
    let context_messages = messages.iter().map(project).collect();

    CompositionOutput {
        context: AssembledContext {
            system: input.system,
            messages: context_messages,
            tool_set: input.tool_set,
            estimated_tokens,
        },
        messages,
    }
}

fn project(message: &Message) -> ProviderMessage {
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
            tool_set,
            max_context_tokens: 100_000,
        });

        assert_eq!(output.context.messages[0].role, Role::User);
        assert_eq!(output.context.messages[1].role, Role::Assistant);
        assert!(output.context.estimated_tokens > 0);
        assert_eq!(output.context.estimated_tokens, {
            let mut expected = super::super::usage::estimate_text_tokens(&text);
            expected += crate::agent::context::estimate_tokens(&output.messages);
            expected
        });
    }
}
