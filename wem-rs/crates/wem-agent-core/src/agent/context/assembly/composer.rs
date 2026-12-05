//! 纯组装器 — 把本 Step 的候选消息变成冻结的 ModelContext。
//!
//! 这里不做 IO、不调用模型、不改 ContextManager 状态。异步环境采集、文件夹
//! 说明书加载和压缩兜底留在 pipeline；本模块只负责重复结果折叠、出口验证和
//! 组装产物构造，便于用同样输入做确定性测试。

use crate::agent::ledger::MessageKind;

use crate::agent::ledger::LedgerMessage;

use crate::agent::context::projection;
use crate::agent::context::{ContextEntry, ModelContext};
use crate::agent::tools::AgentToolSet;
use crate::agent::tools::sanitize_model_messages;
use crate::vocabulary::ProviderMessage;

pub(crate) struct CompositionInput {
    pub(crate) messages: Vec<LedgerMessage>,
    pub(crate) system: String,
    pub(crate) runtime: String,
    pub(crate) tool_set: AgentToolSet,
    pub(crate) context_budget: u32,
}

/// 只产出条目，不算占用：占多少由计量那一处按这份条目重算（ContextUsage），
/// 产物不携带第二个数字
pub(crate) fn compose(
    input: CompositionInput,
    prompt: &dyn crate::agent::prompt_text::PromptText,
) -> Result<ModelContext, String> {
    let mut messages = input.messages;
    // 重复只读结果的折叠先于截断：比对的是两份结果的完整内容（截断后的前缀
    // 相同不代表内容相同），且折掉长结果后剩下的那条能拿满本消息的预算
    super::repeat_results::collapse_repeat_results(&mut messages, prompt);

    sanitize_model_messages(&mut messages, input.context_budget, prompt);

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
    entries.extend(messages.into_iter().map(|message| match message.kind() {
        MessageKind::Environment => ContextEntry::Runtime {
            initial: false,
            content: message.text_content().unwrap_or_default().to_string(),
        },
        MessageKind::Hook => ContextEntry::Hook(message),
        _ => ContextEntry::Message(message),
    }));
    let context = ModelContext { entries };
    context.validate()?;
    Ok(context)
}

/// 一次模型调用的两个入参：system 字段与按序的消息
pub struct ProviderInput {
    pub system: String,
    pub messages: Vec<ProviderMessage>,
}

/// 把这一步的有效视图翻成模型输入。业务自定义的角色（子 agent 汇报、系统提示、
/// 环境注入）在这里决定「翻译成什么」或「丢掉」，引擎不认识这些角色
pub trait ContextProject: Send + Sync {
    fn project(&self, context: &ModelContext) -> ProviderInput;
}

/// 默认投影：System 条目与首次 Runtime 基线拼成 system 字段；消息、Hook 与
/// 后续 Runtime 更新按列表顺序投影成消息。结构不变量（基线在前缀、更新在尾部）
/// 由 compose 出口的 validate 守着，这里只做翻译
pub struct ContextProjector;

impl ContextProject for ContextProjector {
    fn project(&self, context: &ModelContext) -> ProviderInput {
        let mut system = String::new();
        for entry in &context.entries {
            match entry {
                ContextEntry::System(content) => system.push_str(content),
                ContextEntry::Runtime {
                    initial: true,
                    content,
                } => {
                    if !system.is_empty() && !content.is_empty() {
                        system.push_str("\n\n");
                    }
                    system.push_str(content);
                }
                _ => {}
            }
        }
        let messages = context
            .entries
            .iter()
            .filter_map(|entry| match entry {
                ContextEntry::Message(message) | ContextEntry::Hook(message) => {
                    Some(projection::project(message))
                }
                ContextEntry::Runtime {
                    initial: false,
                    content,
                } => Some(ProviderMessage::user(content)),
                ContextEntry::System(_)
                | ContextEntry::ToolSet(_)
                | ContextEntry::Runtime { initial: true, .. } => None,
            })
            .collect();
        ProviderInput { system, messages }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vocabulary::Role;

    /// 带一个可选来源（mcp:demo）的工具面：可选来源走的是另一条解析分支
    /// （先按预算取舍再并入），顺序不稳最容易在那里出现
    fn tool_set_with_optional_source(
        registry: &crate::agent::tools::ToolRegistry,
    ) -> crate::agent::tools::AgentToolSet {
        crate::tests::install_optional_source(registry, "demo", "mcp__demo__probe");
        crate::agent::tools::AgentToolSet::resolve(
            registry,
            &registry.all_names(),
            &[],
            &["mcp:demo".to_string()],
            0,
        )
    }

    // ─── 前缀缓存的三条不变量 ─────────────────────────────────────
    // 服务端的 prompt cache 只认「与上一次请求逐字节相同的前缀」。
    // 三条不变量各守一处：静态头排在最前（且不被运行时内容插队）、工具声明字节稳定、历史只追加。
    // 任一条破了，缓存就从破口之后全部重算。
    // 长会话里那等于每次请求都付整份历史的价格。

    /// ① 静态在前的骨架：System、ToolSet 固定占头部两位，运行时基线紧随其
    /// 后（它是唯一允许进前缀的运行时内容，且挂在 system 字段尾部——变了只
    /// 废掉自己的尾巴），历史按顺序追加，动态更新只在最末
    #[test]
    fn static_headers_come_first_and_dynamic_updates_stay_in_the_tail() {
        let registry = crate::agent::tools::ToolRegistry::new();
        let update = LedgerMessage::environment("<environment-update>drift</environment-update>");
        let context = compose(
            CompositionInput {
                messages: vec![
                    LedgerMessage::user("q"),
                    LedgerMessage::assistant("a"),
                    update,
                ],
                system: "STATIC".into(),
                runtime: "<environment>base</environment>".into(),
                tool_set: tool_set_with_optional_source(&registry),
                context_budget: 100_000,
            },
            &crate::tests::TestPrompt::default(),
        )
        .unwrap();

        let order: Vec<&str> = context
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
        let projected = ContextProjector.project(&context);
        assert_eq!(
            projected.system,
            "STATIC\n\n<environment>base</environment>"
        );
        // 动态更新是尾部的一条 user 消息，前缀里不能出现本轮才产生的内容
        let messages = projected.messages;
        assert_eq!(messages.len(), 3);
        assert_eq!(messages[0].role, Role::User);
        assert_eq!(messages[1].role, Role::Assistant);
        assert_eq!(messages[2].role, Role::User);
        assert!(
            matches!(
                messages[2].content.as_slice(),
                [crate::vocabulary::ContentBlock::Text { text }]
                    if text == "<environment-update>drift</environment-update>"
            ),
            "动态更新原样投影为尾部一条 user 消息"
        );
        assert!(!projected.system.contains("drift"));
    }

    /// ② 工具声明字节稳定：同一 config 下两次解析（含两个独立注册表实例，
    /// 各自的 map 种子不同）序列化必须逐字节相同。map 迭代序或 JSON 键序
    /// 一旦不稳，每次请求的前缀都不同，缓存永远命不中
    #[test]
    fn tool_declarations_are_byte_stable_across_resolves() {
        let encode = |set: &crate::agent::tools::AgentToolSet| {
            serde_json::to_string(set.defs()).unwrap_or_default()
        };
        let first_registry = crate::agent::tools::ToolRegistry::new();
        let second_registry = crate::agent::tools::ToolRegistry::new();
        let first = tool_set_with_optional_source(&first_registry);
        let again = tool_set_with_optional_source(&first_registry);
        let other = tool_set_with_optional_source(&second_registry);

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
    /// 与工具声明同样逐字节不变）。
    /// 否则缓存断在中间，断点之后全部重算
    #[test]
    fn history_is_append_only_so_the_prefix_never_moves() {
        let registry = crate::agent::tools::ToolRegistry::new();
        let set = tool_set_with_optional_source(&registry);
        let turn = |messages: Vec<LedgerMessage>| {
            compose(
                CompositionInput {
                    messages,
                    system: "STATIC".into(),
                    runtime: "<environment>base</environment>".into(),
                    tool_set: set.clone(),
                    context_budget: 100_000,
                },
                &crate::tests::TestPrompt::default(),
            )
            .unwrap()
        };

        let first = turn(vec![
            LedgerMessage::user("q1"),
            LedgerMessage::assistant("a1"),
        ]);
        let second = turn(vec![
            LedgerMessage::user("q1"),
            LedgerMessage::assistant("a1"),
            LedgerMessage::user("q2"),
            LedgerMessage::assistant("a2"),
        ]);

        assert_eq!(
            ContextProjector.project(&first).system,
            ContextProjector.project(&second).system,
            "system 字段每轮都必须逐字节相同"
        );
        let defs = |context: &ModelContext| {
            serde_json::to_string(context.tool_set().expect("必须包含 ToolSet").defs())
                .unwrap_or_default()
        };
        assert_eq!(defs(&first), defs(&second), "工具声明每轮都必须逐字节相同");

        let encoded_first =
            serde_json::to_string(&ContextProjector.project(&first).messages).unwrap_or_default();
        let prefix: Vec<_> = ContextProjector
            .project(&second)
            .messages
            .into_iter()
            .take(2)
            .collect();
        assert_eq!(
            encoded_first,
            serde_json::to_string(&prefix).unwrap_or_default(),
            "上一轮的消息必须原样留在下一轮的前缀里"
        );
        assert_eq!(ContextProjector.project(&second).messages.len(), 4);
    }

    #[test]
    fn compose_folders_sources_into_one_context() {
        let registry = crate::agent::tools::ToolRegistry::new();
        let tool_set = crate::agent::tools::AgentToolSet::resolve(
            &registry,
            &registry.all_names(),
            &[],
            &[],
            0,
        );
        let text = "1234567890".to_string();
        let assistant = LedgerMessage::assistant(text.clone());
        let context = compose(
            CompositionInput {
                messages: vec![LedgerMessage::user(text.clone()), assistant],
                system: text.clone(),
                runtime: String::new(),
                tool_set,
                context_budget: 100_000,
            },
            &crate::tests::TestPrompt::default(),
        )
        .unwrap();

        let messages = ContextProjector.project(&context).messages;
        assert_eq!(messages[0].role, Role::User);
        assert_eq!(messages[1].role, Role::Assistant);
    }

    #[test]
    fn artifact_reference_survives_context_constraint() {
        let registry = crate::agent::tools::ToolRegistry::new();
        let tool_set = crate::agent::tools::AgentToolSet::resolve(
            &registry,
            &registry.all_names(),
            &[],
            &[],
            0,
        );
        let call = LedgerMessage::assistant_blocks(
            crate::agent::ledger::MessageSender::new(
                crate::agent::ledger::MessageSender::ASSISTANT,
            ),
            vec![crate::vocabulary::ContentBlock::ToolUse {
                id: "call-1".into(),
                name: "shell_exec".into(),
                input: serde_json::json!({}),
            }],
        );
        let result = LedgerMessage::tool_results(
            crate::agent::ledger::MessageSender::tool("shell_exec"),
            vec![crate::vocabulary::ContentBlock::ToolResult {
                tool_use_id: "call-1".into(),
                content: vec![crate::vocabulary::ContentBlock::Text {
                    text: "x".repeat(20_000),
                }],
                is_error: false,
                artifact: Some(crate::vocabulary::ToolArtifactRef {
                    path: "C:/tools/result.txt".into(),
                    original_bytes: 50_000,
                }),
            }],
        );
        let context = compose(
            CompositionInput {
                messages: vec![call, result],
                system: String::new(),
                runtime: String::new(),
                tool_set,
                context_budget: 100_000,
            },
            &crate::tests::TestPrompt::default(),
        )
        .unwrap();

        let projected = ContextProjector.project(&context).messages;
        let block = projected
            .iter()
            .flat_map(|message| &message.content)
            .find(|block| matches!(block, crate::vocabulary::ContentBlock::ToolResult { .. }))
            .expect("expected tool result");
        let crate::vocabulary::ContentBlock::ToolResult { content, .. } = block else {
            panic!("expected tool result");
        };
        let crate::vocabulary::ContentBlock::Text { text } = &content[0] else {
            panic!("expected artifact reference");
        };
        assert!(text.contains("C:/tools/result.txt"));
        assert!(text.contains("50000 bytes"));
    }
}
