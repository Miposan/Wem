//! 重复只读工具结果的折叠 — 同一工具、同一参数、内容完全一致的后续结果折成一行。
//!
//! 模型反复读同一个文件时，后几份结果逐字重复前一份，等于把同一段上下文买了
//! 两三遍。折叠发生在组装期：composer 把候选消息变成冻结的 ModelContext 之前，
//! 把「与上文同一工具、同一参数、内容完全一致」的只读结果换成一行 stub。
//! ToolResult 块本身留在原位、tool_use_id 不动，与 ToolUse 的配对因此不受影响。
//!
//! 为什么在组装期折叠，而不是在执行期记住「这个文件刚读过」：
//! - 判「上文还在不在」时，组装器手里就是这一 Step 真正要发出去的窗口，精确；
//!   执行期只能靠「距上次读了几次工具」猜，压缩、清空、回退之后猜必错。
//! - 判「是不是同一份内容」时比的是结果本身，不比文件、不比路径。路径同一性
//!   （大小写、相对/绝对、符号链接）与「文件中途变没变」都成了无关问题：
//!   文件变了结果自然不同，自然不折叠；换个写法读到同一份内容，自然折叠。
//! - 压缩天然友好：上一条被摘要掉了，窗口里就没有可折叠的对象，不会出现
//!   stub 指向一条已经不在上下文里的全文。
//!
//! 折叠只作用于发往模型的那份请求：组装拿的是消息列表的副本，账本、界面、
//! 回退看到的仍是完整记录。

use std::collections::HashMap;

use crate::agent::ledger::LedgerMessage;
use crate::vocabulary::ContentBlock;

/// 允许折叠的只读检视类工具。
///
/// 白名单是安全边界的形状，不是越大越好：写入类、shell_exec（同一条命令跑
/// 两遍、输出一样，那是两次真实执行的事实）、任务类、来源类都不折。
///
/// 现阶段只放 read_file：它的结果只由「这一个文件的当前内容」决定，判据最
/// 干净。grep / glob 耦合整个工作区（未跟踪文件的增删不改参数却会改结果），
/// 语义上同参数同内容折叠也是安全的，但先用最窄的面跑一段时间，观察无异议
/// 再扩。白名单从宽收窄是零成本的决定，反过来则要重新验证。
const INSPECT_TOOLS: &[&str] = &["read_file"];

/// 折叠窗口内完全重复的只读工具结果。
///
/// 一趟扫描做三件事：给每条工具结果编窗口内序号（stub 指向它）、把
/// (工具名, 参数) 归组、组内比对结果内容指纹。
pub(crate) fn collapse_repeat_results(
    messages: &mut [LedgerMessage],
    prompt: &dyn crate::agent::prompt_text::PromptText,
) {
    // ① 调用账：tool_use_id → (工具名, 规范参数键)。
    //    结果块本身不带工具名与参数，它们在紧邻上文的 ToolUse 块里。
    //    只收白名单工具的——其它工具连键都不用造
    let mut inspect_calls: HashMap<String, (&'static str, String)> = HashMap::new();
    for message in messages.iter() {
        for block in message.content() {
            let ContentBlock::ToolUse { id, name, input } = block else {
                continue;
            };
            let Some(tool) = INSPECT_TOOLS.iter().find(|known| **known == name.as_str()) else {
                continue;
            };
            // 参数规范化：serde_json 的 Map 是 BTreeMap（未开 preserve_order），
            // 序列化天生按键排序——同一组参数换个书写顺序仍是同一个键
            let Ok(args_key) = serde_json::to_string(input) else {
                continue;
            };
            inspect_calls.insert(id.clone(), (tool, args_key));
        }
    }
    if inspect_calls.is_empty() {
        return;
    }

    // ② 组：工具名 → 参数键 → 已保留结果的内容指纹列表
    let mut groups: HashMap<&'static str, HashMap<String, Vec<u64>>> = HashMap::new();
    for message in messages.iter_mut() {
        for block in message.content_mut().iter_mut() {
            let ContentBlock::ToolResult {
                tool_use_id,
                content,
                is_error,
                ..
            } = block
            else {
                continue;
            };
            // 两次同样的失败本身就是信号（重试仍然失败），不折
            if *is_error {
                continue;
            }
            let Some((tool, args_key)) = inspect_calls.get(tool_use_id.as_str()) else {
                continue;
            };
            let Some(fingerprint) = content_fingerprint(content) else {
                continue;
            };
            let kept = groups
                .entry(*tool)
                .or_default()
                .entry(args_key.clone())
                .or_default();
            // 组内找「内容完全一致且仍保留全文」的那条：找到就把本条折成 stub。
            // 找不到才登记自己——所以两条内容不同、各自出现两次时，各自指向
            // 自己那一族的第一条，不会出现「stub 指向一条已被折掉的结果」
            if kept.contains(&fingerprint) {
                *content = vec![ContentBlock::Text {
                    text: prompt.repeat_result_stub(),
                }];
            } else {
                kept.push(fingerprint);
            }
        }
    }
}

/// 结果内容指纹（只用于同一次组装内的相等判定，不落盘、不跨进程）。
///
/// 只认 Text 子块；遇到 Image 或其它形状返回 None = 不折：把图片折掉等于把
/// 像素从上下文里拿走，模型要重看就得再付一次图，省下的不如丢掉的多。
fn content_fingerprint(content: &[ContentBlock]) -> Option<u64> {
    use std::hash::{Hash, Hasher};

    if content.is_empty() {
        return None;
    }
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    for block in content {
        let ContentBlock::Text { text } = block else {
            return None;
        };
        // 块类型前缀：防止 [Text("a"), Text("b")] 与 [Text("ab")] 撞成同一串
        0u8.hash(&mut hasher);
        text.hash(&mut hasher);
    }
    // 64 位哈希：误判要两条结果的哈希恰好相同，概率可忽略；真撞上了代价是
    // 模型少看见一份内容（窗口里那份不是原文），不会造成错误的编辑动作
    Some(hasher.finish())
}

/// 折叠后的替身：一行指向上文那条结果。
///
/// 指向用内容特征而不是序号：模型看不见「第 N 条」的计数，按同一工具同一
/// 参数去找上文那条才是它能执行的指引。「原文见上文」是构造保证——保留的
/// 那条就在同一个窗口里，折叠的判据正是拿它比出来的；它若被压缩掉，这次
/// 折叠根本不会发生。

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::ledger::MessageSender;

    use crate::agent::context::assembly::composer::{CompositionInput, compose};
    use crate::agent::context::{ContextProject, ContextProjector};

    /// 一次模型调用的集合：calls = (tool_use_id, 工具名, 参数)
    fn call_message(calls: &[(&str, &str, serde_json::Value)]) -> LedgerMessage {
        LedgerMessage::assistant_blocks(
            MessageSender::new(MessageSender::ASSISTANT),
            calls
                .iter()
                .map(|(id, name, input)| ContentBlock::ToolUse {
                    id: (*id).to_string(),
                    name: (*name).to_string(),
                    input: input.clone(),
                })
                .collect(),
        )
    }

    /// 一条工具结果消息（每个 id 一条 Text 结果）
    fn result_message(results: &[(&str, &str)]) -> LedgerMessage {
        LedgerMessage::tool_results(
            MessageSender::new(MessageSender::TOOL),
            results
                .iter()
                .map(|(id, text)| ContentBlock::ToolResult {
                    tool_use_id: (*id).to_string(),
                    content: vec![ContentBlock::Text {
                        text: (*text).to_string(),
                    }],
                    is_error: false,
                    artifact: None,
                })
                .collect(),
        )
    }

    /// 窗口内每条工具结果的文字内容（子块拼起来）
    fn result_texts(messages: &[LedgerMessage]) -> Vec<String> {
        messages
            .iter()
            .flat_map(|message| message.content())
            .filter_map(|block| match block {
                ContentBlock::ToolResult { content, .. } => Some(
                    content
                        .iter()
                        .filter_map(|sub| match sub {
                            ContentBlock::Text { text } => Some(text.as_str()),
                            _ => None,
                        })
                        .collect::<String>(),
                ),
                _ => None,
            })
            .collect()
    }

    /// 一次 read_file 的完整往返（调用 + 结果）
    fn read_round(id: &str, args: serde_json::Value, body: &str) -> Vec<LedgerMessage> {
        vec![
            call_message(&[(id, "read_file", args)]),
            result_message(&[(id, body)]),
        ]
    }

    /// 同一参数、同一内容 → 第二条折成 stub，第一条全文保留
    #[test]
    fn identical_reads_fold_into_a_stub() {
        let body = "     1\tfn main() {}\n     2\t// 一段正文\n";
        let mut messages = read_round("t1", serde_json::json!({"path": "a.rs"}), body);
        messages.extend(read_round("t2", serde_json::json!({"path": "a.rs"}), body));

        collapse_repeat_results(&mut messages, &crate::tests::TestPrompt::default());
        let texts = result_texts(&messages);
        assert_eq!(texts[0], body, "第一条必须全文保留");
        assert!(
            !texts[1].contains("fn main"),
            "第二条不该再出现正文：{texts:?}"
        );
        assert!(texts[1].contains("<repeat-result-stub>"), "{}", texts[1]);
    }

    /// 内容变了（文件真被改过）→ 两份都保留
    #[test]
    fn changed_content_is_not_folded() {
        let mut messages = read_round("t1", serde_json::json!({"path": "a.rs"}), "v1\n");
        messages.extend(read_round(
            "t2",
            serde_json::json!({"path": "a.rs"}),
            "v2\n",
        ));

        collapse_repeat_results(&mut messages, &crate::tests::TestPrompt::default());
        assert_eq!(
            result_texts(&messages),
            vec!["v1\n".to_string(), "v2\n".to_string()]
        );
    }

    /// 参数不同（换了 offset/limit / 换了路径）→ 不是同一件事，不折叠
    #[test]
    fn different_args_are_not_folded() {
        let mut messages = read_round("t1", serde_json::json!({"path": "a.rs"}), "same\n");
        messages.extend(read_round(
            "t2",
            serde_json::json!({"path": "a.rs", "offset": 10}),
            "same\n",
        ));

        collapse_repeat_results(&mut messages, &crate::tests::TestPrompt::default());
        assert_eq!(
            result_texts(&messages),
            vec!["same\n".to_string(), "same\n".to_string()]
        );
    }

    /// 非只读检视工具（shell_exec）结果一致也不折：那是两次真实执行的事实
    #[test]
    fn non_inspect_tools_are_never_folded() {
        let args = serde_json::json!({"command": "git status"});
        let mut messages = vec![
            call_message(&[("t1", "shell_exec", args.clone())]),
            result_message(&[("t1", "clean\n")]),
            call_message(&[("t2", "shell_exec", args)]),
            result_message(&[("t2", "clean\n")]),
        ];

        collapse_repeat_results(&mut messages, &crate::tests::TestPrompt::default());
        assert_eq!(
            result_texts(&messages),
            vec!["clean\n".to_string(), "clean\n".to_string()]
        );
    }

    /// 折叠走完整组装：tool_use 与 tool_result 仍然按 id 一一配对
    #[test]
    fn folding_keeps_tool_use_pairing() {
        let body = "1\tbody\n".to_string();
        let args = serde_json::json!({"path": "a.rs"});
        let messages = vec![
            call_message(&[("t1", "read_file", args.clone())]),
            result_message(&[("t1", &body)]),
            call_message(&[("t2", "read_file", args)]),
            result_message(&[("t2", &body)]),
        ];
        let registry = crate::agent::tools::ToolRegistry::new();
        let tool_set = crate::agent::tools::AgentToolSet::resolve(
            &registry,
            &registry.all_names(),
            &[],
            &[],
            0,
        );
        let context = compose(
            CompositionInput {
                messages,
                system: String::new(),
                runtime: String::new(),
                tool_set,
                context_budget: 100_000,
            },
            &crate::tests::TestPrompt::default(),
        )
        .unwrap();

        let projected = ContextProjector.project(&context).messages;
        let uses: Vec<&str> = projected
            .iter()
            .flat_map(|message| &message.content)
            .filter_map(|block| match block {
                ContentBlock::ToolUse { id, .. } => Some(id.as_str()),
                _ => None,
            })
            .collect();
        let results: Vec<(&str, &str)> = projected
            .iter()
            .flat_map(|message| &message.content)
            .filter_map(|block| match block {
                ContentBlock::ToolResult {
                    tool_use_id,
                    content,
                    ..
                } => {
                    let text = content.iter().find_map(|sub| match sub {
                        ContentBlock::Text { text } => Some(text.as_str()),
                        _ => None,
                    });
                    Some((tool_use_id.as_str(), text.unwrap_or_default()))
                }
                _ => None,
            })
            .collect();

        assert_eq!(uses, vec!["t1", "t2"], "折叠不许动调用侧");
        assert_eq!(results.len(), 2, "每个调用都有配对的结果");
        assert_eq!(results[0], ("t1", body.as_str()));
        assert_eq!(results[1].0, "t2");
        assert!(
            results[1].1.contains("<repeat-result-stub>"),
            "第二条应是 stub：{}",
            results[1].1
        );
    }

    /// 折叠确实省 token：同一段正文读三遍，窗口估算明显变小
    #[test]
    fn folding_shrinks_the_estimate() {
        let body = "     1\tuse std::collections::HashMap;\n".repeat(60);
        let args = serde_json::json!({"path": "big.rs"});
        let mut messages = Vec::new();
        for id in ["t1", "t2", "t3"] {
            messages.extend(read_round(id, args.clone(), &body));
        }

        let before = crate::agent::context::metering::usage::estimate_tokens(&messages);
        let mut folded = messages.clone();
        collapse_repeat_results(&mut folded, &crate::tests::TestPrompt::default());
        let after = crate::agent::context::metering::usage::estimate_tokens(&folded);

        // 三份相同正文折掉两份，剩下的一份正文 + 两条 stub：省下的必须远超
        // 两条 stub 的成本，估算至少腰斩。只断言比例不断言绝对值——估算口径
        // （字符分档）会演进，比例才是这件事的性质
        assert!(
            after * 2 < before,
            "折掉两份重复正文后估算应腰斩（{before} → {after}）"
        );
    }
}
