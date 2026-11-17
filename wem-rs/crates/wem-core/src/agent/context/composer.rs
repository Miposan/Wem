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
    /// 机械压缩做到哪一级（None = 不动）。只有过线时才开——
    /// 平时不动前缀，缓存才保得住
    pub(crate) mask: Option<super::masking::MaskStep>,
}

pub(crate) struct CompositionOutput {
    pub(crate) context: ModelContext,
}

pub(crate) fn compose(input: CompositionInput) -> Result<CompositionOutput, String> {
    let mut messages = input.messages;
    // 重复只读结果的折叠先于截断：比对的是两份结果的完整内容（截断后的前缀
    // 相同不代表内容相同），且折掉长结果后剩下的那条能拿满本消息的预算
    super::repeat_results::collapse_repeat_results(&mut messages);
    // 机械压缩：先做不花模型的减法。排在截断之前——折叠之后才由截断兜底
    if let Some(step) = input.mask {
        let stats = super::masking::apply(&mut messages, step);
        if stats.folded_blocks > 0 || stats.dropped_batches > 0 || stats.dropped_reasoning > 0 {
            tracing::debug!(
                level = super::masking::level_name(step.level),
                folded_blocks = stats.folded_blocks,
                folded_bytes = stats.folded_bytes,
                dropped_reasoning = stats.dropped_reasoning,
                dropped_batches = stats.dropped_batches,
                "机械压缩已生效"
            );
        }
    }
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

    /// 带一个可选 App（builtin:web）的工具面：可选 App 走的是另一条解析分支
    /// （先按预算取舍再并入），顺序不稳最容易在那里出现
    fn tool_set(registry: &crate::agent::tools::AppRegistry) -> crate::agent::tools::AgentToolSet {
        crate::agent::tools::AgentToolSet::resolve(
            registry,
            crate::agent::tools::ToolRole::Main,
            &[],
            &["builtin:web".to_string()],
            0,
        )
    }

    // ─── 前缀缓存的三条不变量 ─────────────────────────────────────
    // 服务端的 prompt cache 只认「与上一次请求逐字节相同的前缀」。三条不变量
    // 各守一处：静态头排在最前（且不被运行时内容插队）、工具声明字节稳定、
    // 历史只追加。任一条破了，缓存就从破口之后全部重算——长会话里那等于
    // 每次请求都付整份历史的价格。

    /// ① 静态在前的骨架：System、ToolSet 固定占头部两位，运行时基线紧随其
    /// 后（它是唯一允许进前缀的运行时内容，且挂在 system 字段尾部——变了只
    /// 废掉自己的尾巴），历史按顺序追加，动态更新只在最末
    #[test]
    fn static_headers_come_first_and_dynamic_updates_stay_in_the_tail() {
        let registry = crate::agent::tools::AppRegistry::new();
        let update = Message::from_parts(
            wem_protocol::message::MessageSender::new(
                wem_protocol::message::MessageSender::ENVIRONMENT,
            ),
            MessageKind::Environment,
            vec![wem_protocol::message::ContentBlock::Text {
                text: "<environment-update>drift</environment-update>".into(),
            }],
        );
        let output = compose(CompositionInput {
            messages: vec![Message::user("q"), Message::assistant("a"), update],
            system: "STATIC".into(),
            runtime: "<environment>base</environment>".into(),
            tool_set: tool_set(&registry),
            context_budget: 100_000,
            mask: None,
        })
        .unwrap();

        let order: Vec<&str> = output
            .context
            .entries
            .iter()
            .map(|entry| match entry {
                ContextEntry::System(_) => "system",
                ContextEntry::ToolSet(_) => "toolset",
                ContextEntry::Runtime { initial: true, .. } => "baseline",
                ContextEntry::Runtime { initial: false, .. } => "runtime-update",
                ContextEntry::Hook(_) => "hook",
                ContextEntry::Message(_) => "message",
            })
            .collect();
        assert_eq!(
            order,
            vec![
                "system",
                "toolset",
                "baseline",
                "message",
                "message",
                "runtime-update"
            ],
            "静态头 → 基线 → 历史 → 动态更新，这个顺序不能变"
        );

        // 基线拼在 system 字段尾部：它变化只废掉 system 的尾巴，不动正文
        assert_eq!(
            output.context.system_prompt(),
            "STATIC\n\n<environment>base</environment>"
        );
        // 动态更新是尾部的一条 user 消息，前缀里不能出现本轮才产生的内容
        let messages = output.context.provider_messages();
        assert_eq!(messages.len(), 3);
        assert_eq!(messages[0].role, Role::User);
        assert_eq!(messages[1].role, Role::Assistant);
        assert_eq!(messages[2].role, Role::User);
        assert!(
            matches!(
                messages[2].content.as_slice(),
                [wem_protocol::message::ContentBlock::Text { text }]
                    if text == "<environment-update>drift</environment-update>"
            ),
            "动态更新原样投影为尾部一条 user 消息"
        );
        assert!(!output.context.system_prompt().contains("drift"));
    }

    /// ② 工具声明字节稳定：同一 config 下两次解析（含两个独立注册表实例，
    /// 各自的 map 种子不同）序列化必须逐字节相同。map 迭代序或 JSON 键序
    /// 一旦不稳，每次请求的前缀都不同，缓存永远命不中
    #[test]
    fn tool_declarations_are_byte_stable_across_resolves() {
        let encode = |set: &crate::agent::tools::AgentToolSet| {
            serde_json::to_string(set.defs()).unwrap_or_default()
        };
        let first_registry = crate::agent::tools::AppRegistry::new();
        let second_registry = crate::agent::tools::AppRegistry::new();
        let first = tool_set(&first_registry);
        let again = tool_set(&first_registry);
        let other = tool_set(&second_registry);

        let bytes = encode(&first);
        assert!(!bytes.is_empty(), "工具面不能是空的（测试前提）");
        assert_eq!(bytes, encode(&again), "同一注册表两次解析必须逐字节相同");
        assert_eq!(
            bytes,
            encode(&other),
            "两个注册表实例的解析结果必须逐字节相同"
        );

        // 顺序按名排序（与 BTreeMap 解析出的序一致），指南与声明同序：
        // system 里的工具段和请求里的 tools 数组必须成对地稳定
        let names: Vec<&str> = first.defs().iter().map(|def| def.name.as_str()).collect();
        let mut sorted = names.clone();
        sorted.sort_unstable();
        assert_eq!(
            names, sorted,
            "工具声明顺序必须按名排序，不受 map 迭代序影响"
        );
        let guides: Vec<&str> = first.prompts().iter().map(|(name, _)| *name).collect();
        assert_eq!(guides, names, "system 里的工具指南与声明面同序");
    }

    /// ③ 历史只追加：下一轮的 messages 必须以上一轮的完整列表为前缀（system
    /// 与工具声明同样逐字节不变）——否则缓存断在中间，断点之后全部重算
    #[test]
    fn history_is_append_only_so_the_prefix_never_moves() {
        let registry = crate::agent::tools::AppRegistry::new();
        let set = tool_set(&registry);
        let turn = |messages: Vec<Message>| {
            compose(CompositionInput {
                messages,
                system: "STATIC".into(),
                runtime: "<environment>base</environment>".into(),
                tool_set: set.clone(),
                context_budget: 100_000,
                mask: None,
            })
            .unwrap()
        };

        let first = turn(vec![Message::user("q1"), Message::assistant("a1")]);
        let second = turn(vec![
            Message::user("q1"),
            Message::assistant("a1"),
            Message::user("q2"),
            Message::assistant("a2"),
        ]);

        assert_eq!(
            first.context.system_prompt(),
            second.context.system_prompt(),
            "system 字段每轮都必须逐字节相同"
        );
        let defs = |context: &ModelContext| {
            serde_json::to_string(context.tool_set().expect("必须包含 ToolSet").defs())
                .unwrap_or_default()
        };
        assert_eq!(
            defs(&first.context),
            defs(&second.context),
            "工具声明每轮都必须逐字节相同"
        );

        let encoded_first =
            serde_json::to_string(&first.context.provider_messages()).unwrap_or_default();
        let prefix: Vec<_> = second
            .context
            .provider_messages()
            .into_iter()
            .take(2)
            .collect();
        assert_eq!(
            encoded_first,
            serde_json::to_string(&prefix).unwrap_or_default(),
            "上一轮的消息必须原样留在下一轮的前缀里"
        );
        assert_eq!(second.context.provider_messages().len(), 4);
    }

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
            mask: None,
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
            mask: None,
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
