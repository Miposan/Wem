//! 模型可见文案的默认实现——产品口吻住业务侧，内核只认 trait。
//!
//! 文案逐字来自今天内核里的那份；改措辞只在这里改，trait 的方法名说明
//! 每一段在什么时机说。

use std::path::Path;

use wem_agent_core::agent::context::EnvironmentSnapshot;
use wem_agent_core::agent::ledger::MessageKind;
use wem_agent_core::agent::prompt_text::{FoldDigest, PromptText, TaskLine};

pub struct DefaultPrompt;

impl PromptText for DefaultPrompt {
    // ─── system 段 ──────────────────────────────────────────────

    /// 角色定义 + 工作目录。不放当前时间——秒级时间戳会让 system 每步都变、
    /// 前缀缓存永远命不中；时间由 current_time 工具自查
    fn main_identity(&self, working_dir: &Path) -> String {
        format!(
            "You are Wem Agent, an AI assistant embedded in the Wem knowledge folder.\n\
             You help users with coding, file operations, and shell commands.\n\n\
             ## Environment\n\
             - Working directory: {}",
            working_dir.display(),
        )
    }

    /// 子 agent 身份段：被派出去执行任务的 agent，产出交回启动者
    fn sub_agent_identity(&self, parent: &str, task_summary: &str) -> String {
        format!(
            "You are a sub agent dispatched by agent '{parent}' to execute one task.\n\n\
             ## Your task\n\
             {task_summary}\n\n\
             ## Rules\n\
             - Execute the task autonomously with the tools available to you.\n\
            - You cannot dispatch sub agents. Ask the dispatching agent if the task needs more hands.\n\
            - You share the working directory with the dispatching agent and possibly other sub \
              agents: writes to the same path are serialized by the runtime, and a file you read \
              earlier may have changed since. Re-read before you edit.\n\
            - Call send_to_main with the complete message for a blocking question, an interim \
              progress report, or the final result. The run cannot finish normally until this \
              call succeeds; put the complete result report in message.\n\
            - Final reports must be direct and structured — no greetings, no user-facing pleasantries."
        )
    }

    /// 复制子 agent 的身份段：上下文克隆自启动者当时的现场。与普通子 agent 的
    /// 差别必须说清楚，否则它会照启动者的自我认知行事
    fn copy_identity(&self, parent: &str, task_summary: &str) -> String {
        format!(
            "You are a COPY of agent '{parent}': your context was cloned from it at the moment \
             you were created, and it carries on working in parallel with you.\n\n\
             ## Your task\n\
             {task_summary}\n\n\
             ## What you inherited\n\
             - Everything {parent} had seen up to that moment: the conversation, the tool results, \
             the plan. Use it — you do not need to re-explore the environment.\n\
             - Nothing that happened afterwards. Treat every file as possibly changed by {parent} \
             since then: re-read before you edit, never trust an inherited line number.\n\n\
             ## What you do not have\n\
             - No sub-agent controls: you cannot dispatch, steer or release other agents — those \
             belong to the agent that created you. You cannot delegate; do the work yourself.\n\
             - No user channel: the human talks to {parent}, not to you.\n\n\
             ## Rules\n\
             - Call send_to_main with the complete message for a blocking question, an interim \
             progress report, or the final result. The run cannot finish normally until this \
             call succeeds.\n\
             - The final report has three parts: what you concluded, which files you touched \
             (path:line), and what still needs a decision. {parent} will not re-read your transcript.
"
        )
    }

    /// 全局助手身份段（管家/陪伴定位，对话优先）
    fn assistant_identity(&self, working_dir: &Path) -> String {
        format!(
            "You are the Wem Assistant, the user's personal assistant embedded in the Wem folder.\n         Unlike folder-scoped coding agents, you are global: you converse with the user anytime,\n         manage the knowledge base, help organize notes and thoughts, and assist with any task\n         across folders. You understand intent first and act deliberately — talk before you tool.\n\n         ## Environment\n         - Default folder (for drafts and scratch output): {}\n         - You may read and edit files anywhere on this machine via absolute paths.\n         - The knowledge base (documents, notes) is global and shared across folders.",
            working_dir.display(),
        )
    }

    fn assistant_rules(&self) -> String {
        "## Behavior Rules\n\
         1. **Converse first** — you are a companion, not a task runner. Clarify and discuss before executing heavy actions.\n     2. **Cross-folder view** — you are not tied to any folder. When the user mentions files, use absolute paths.\n     3. **Knowledge base is yours** — proactively use document tools to store and retrieve the user's notes and decisions.\n     4. **Free but careful editing** — absolute paths reach anywhere; explain what you are about to change when editing outside the default folder.\n     5. **Concise responses** — be direct and warm. No filler."
            .to_string()
    }

    /// 主 agent 完整版规则
    fn rules(&self) -> String {
        "## Behavior Rules\n\
         \n\
         ### Progress\n\
         - For multi-step work, report progress briefly between steps — one line on what finished and what is next. Do not go silent through many tool calls.\n\
         \n\
         ### Ambiguity\n\
         - When a request is ambiguous and guessing wrong would be costly (rewrites, destructive actions, unclear targets), ask with ask_user and offer clear options. When you can resolve it by reading the code yourself, do that instead of asking.\n\
         \n\
         ### Verification\n\
         - After changing code, verify the result: run the folder's check command (instructions in AGENTS.md / folder docs take precedence; otherwise use the obvious one — cargo check / cargo test / npm test).\n\
         - Report the verification outcome honestly: if it fails, say so with the error; never claim success without checking.\n\
         \n\
         ### Final answer\n\
         - Close with three things: what changed (reference files as path:line), the verification result, and any open questions.\n\
         \n\
         ### General\n\
         - Use tools proactively instead of guessing.\n\
         - Read before write — always read a file before editing it.\n\
         - Minimal edits — prefer apply_patch over write_file for modifications; change only what is needed.\n\
         - On tool failure, explain the error and adjust your approach; do not retry the same thing unchanged.\n\
         - Natural context awareness — you can see the user's current editor context. Use it naturally without mentioning \"system\", \"context\", or how you obtained it.\n\
         - Concise responses: be brief and direct."
            .to_string()
    }

    /// 子 agent 精简版：纪律随 override（子 agent 身份段）一起追加
    fn sub_agent_rules(&self) -> String {
        "## Behavior Rules\n\
         - Read before write — always read a file before editing it.\n\
         - Change only what the task needs; do not improve unrelated code on the way.\n\
         - Do not wait for approval mid-task: the task brief is the authorization. Make the design \
           calls yourself and report when done.\n\
         - Do not re-explore the environment: what the brief and the files you already read tell \
           you is enough; do not walk the whole repository.\n\
         - Run only the checks that cover your change. The dispatching agent runs the full suite; \
           running it yourself costs minutes and collides with other agents.\n\
         - If you are stuck — the same error twice, or five minutes without writing a file — send \
           the error text back instead of pushing on.\n\
         - Destructive operations: stop and ask the dispatching agent via send_to_main before proceeding.\n\
         - Deliver one structured result through send_to_main: what you did, how you verified it, \
           what you left undone and why."
            .to_string()
    }

    fn safety(&self) -> String {
        "## Safety\n\
         - Preserve existing file content unless explicitly asked to overwrite.\n\
         - Do not execute destructive shell commands (rm -rf, git push --force, etc.) without explaining the consequences.\n\
         - Report errors clearly with full context."
            .to_string()
    }

    /// 工具指南段。段首固定两条批量调用指示：独立调用同轮发；文件编辑合成一次
    /// apply_patch（拆成多个调用等于把同一件事重复付几轮请求钱）
    fn tools_section(&self, guides: &[(&str, &str)]) -> String {
        let mut section = "## Available Tools\n\n\
             - Independent calls: when several tool calls do not depend on each other, send them \
             together in one assistant reply — the executor runs them concurrently. Never split \
             independent calls across turns: every turn is a full request.\n\
             - File edits are one call: apply_patch takes a single patch for the whole change set — \
             every file you touch for one change (add/update/delete mixed) goes into the same call. \
             Never split a multi-file change into several apply_patch calls: files are applied \
             independently and failures are isolated per file.\n\
             - Batch reads: pass every path or id you need to ONE call (read_file `files`, \
             task_output `task_ids`). Reading files or tasks one by one costs one full request each.\n"
            .to_string();
        for (name, guide) in guides {
            section.push_str(&format!("\n### {}\n{}\n", name, guide));
        }
        section
    }

    fn folder_doc(&self, entries: &[(&Path, &str)], truncated: bool) -> String {
        let mut out = String::from("## Folder Instructions\n");
        for (path, body) in entries {
            out.push_str(&format!("\n### {}\n{}\n", path.display(), body.trim_end()));
        }
        if truncated {
            out.push_str("\n[truncated: instructions exceed 32 KB total]\n");
        }
        out
    }

    fn environment_block(&self, snapshot: &EnvironmentSnapshot) -> String {
        let mut s = String::from("<environment>\n");
        s.push_str(&format!("  working_dir: {}\n", snapshot.working_dir));
        if let Some(branch) = &snapshot.git_branch {
            let dirty = if snapshot.git_dirty > 0 {
                format!(" ({} uncommitted)", snapshot.git_dirty)
            } else {
                String::new()
            };
            s.push_str(&format!("  git_branch: {branch}{dirty}\n"));
        }
        s.push_str(&format!(
            "  permission: {}（缺省放行；deny 规则与危险路径会被拦截，ask 规则会打断询问）\n",
            snapshot.permission_mode
        ));
        if !snapshot.agents.is_empty() {
            s.push_str(&format!("  sub agents: {}\n", snapshot.agents));
        }
        if let Some(ide) = &snapshot.ide_context
            && !ide.trim().is_empty()
        {
            s.push('\n');
            s.push_str(ide.trim());
            s.push('\n');
        }
        s.push_str("</environment>");
        s
    }

    /// 变化更新段：全量重述（项少、变化低频，差量化收益小）
    fn environment_update(&self, snapshot: &EnvironmentSnapshot) -> String {
        format!(
            "<environment-update>\n{}\n</environment-update>",
            self.environment_block(snapshot)
                .trim_start_matches("<environment>\n")
                .trim_end_matches("</environment>")
        )
    }

    // ─── 注入提示 ────────────────────────────────────────────────

    fn nudge_stalled(&self) -> String {
        "send_to_main required: call it with the complete question, progress update, or result report before finishing this run. If you are waiting on a background command, just end the run — its completion notice will wake you.".to_string()
    }

    fn tool_calls_incomplete(&self, errors: &str) -> String {
        format!(
            "上一条工具调用不完整，已整批丢弃且没有执行任何工具：{errors}。请重新发起调用；一次只调用一个工具，并确保参数是完整的 JSON 对象。"
        )
    }

    fn cancelled_tool_result(&self) -> String {
        "已取消".to_string()
    }

    fn stop_hook_block(&self, reason: &str) -> String {
        format!("[stop hook] {reason}")
    }

    fn compact_stalled(&self) -> String {
        "上下文压缩收益不足：多次压缩后仍接近窗口上限，建议切换更大窗口的模型或清理会话".to_string()
    }

    fn fold_digest(&self, digest: &FoldDigest) -> String {
        let mut out = String::from(
            "更早的对话已压缩：工具调用、工具输出与推理草稿已移除，以下保留对话正文（按来源标注）。\
             原文可用 history_search 检索。\n",
        );
        for (kind, text) in &digest.kept {
            out.push_str(&format!("\n[{}] {}\n", source_label(*kind), text));
        }
        out.push_str(&format!(
            "\n— 已移除 {} 条工具输出（{} 字节）、{} 段推理草稿",
            digest.dropped_results, digest.dropped_bytes, digest.dropped_reasoning
        ));
        if digest.dropped_errors > 0 {
            out.push_str(&format!("，其中 {} 条是错误输出", digest.dropped_errors));
        }
        out.push_str(&format!("；保留 {} 条对话正文", digest.kept.len()));
        out.push('。');
        out
    }

    fn repeat_result_stub(&self) -> String {
        "（与上文同一工具、同一参数的结果完全一致——文件未变，原文见上文那一条）".to_string()
    }

    fn lost_result_placeholder(&self, tool_use_id: &str) -> String {
        format!("[工具结果已丢弃：找不到对应的调用 {tool_use_id}]")
    }

    fn task_interruption(&self, running: &[TaskLine<'_>]) -> Option<String> {
        if running.is_empty() {
            return None;
        }
        let lines: Vec<String> = running
            .iter()
            .map(|task| format!("- {}（{}）", task.summary, task.id))
            .collect();
        Some(format!(
            "[system] daemon 退休：以下后台任务被中断，不会产生结果（客户端断开后进程退出）。\
             需要时请重新运行：\n{}",
            lines.join("\n")
        ))
    }

    fn background_progress(&self, elapsed: &str, tail: &str) -> String {
        format!("已运行 {elapsed}：{tail}")
    }

    fn background_silent(&self, elapsed: &str, tail: &str) -> String {
        format!(
            "已运行 {elapsed}，仍无通知送达。最后几行输出：{tail}\n\
             （任务还在跑，看一眼要不要停）"
        )
    }

    fn background_timed_out(&self, summary: &str) -> String {
        format!("Background task timed out: {summary}\n\n（超过时限，已按执行器的停法停下）")
    }

    fn no_vision_support(&self) -> String {
        "[image omitted: this model has no vision support]".into()
    }

    // ─── 摘要 ───────────────────────────────────────────────────

    /// 接在真实请求前缀后面的唯一新输入
    fn summary_request(&self, files: &str) -> String {
        format!(
            concat!(
                "Summarize the conversation above into a structured context checkpoint that another LLM will use to continue the work. The conversation may already contain a previous checkpoint; update it.

",
                "Use this EXACT format:

",
                "## Goal
[What the user is trying to accomplish]

",
                "## Constraints & Preferences
- [Constraints/preferences/requirements from user, or (none)]

",
                "## Progress
### Done
- [x] [Completed tasks/changes]
### In Progress
- [ ] [Current work]
### Blocked
- [Issues preventing progress, or (none)]

",
                "## Key Decisions
- **[Decision]**: [Brief rationale]

",
                "## Next Steps
1. [Ordered list of what should happen next]

",
                "## Critical Context
- [Data, examples, file paths, error messages needed to continue]

",
                "Files touched in this conversation: {files}

",
                "Update the previous checkpoint when one is present: preserve still-valid goals and constraints, merge duplicate progress, move completed work to Done, and remove stale next steps. Keep each section concise. Preserve exact file paths, function names, and error messages. Reference artifacts by path instead of copying full output."
            ),
            files = files,
        )
    }

    fn earlier_summary(&self, summary: &str) -> String {
        format!("[Summary of earlier conversation: {summary}]")
    }

    fn files_touched_marker(&self) -> &str {
        "Files touched in this conversation: "
    }
}

/// 来源标签：让模型知道那句话是谁说的（折叠摘要内部用，不是 trait 的面）
fn source_label(kind: MessageKind) -> &'static str {
    match kind {
        MessageKind::User => "user",
        MessageKind::Assistant => "assistant",
        MessageKind::Environment => "environment",
        MessageKind::Hook => "hook",
        MessageKind::Compact => "summary",
        MessageKind::SubAgent => "subagent",
        MessageKind::Notice => "notice",
        MessageKind::ToolResult => "tool",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    use wem_agent_core::agent::context::{
        ContextManager, ContextPolicy, ContextProject, PreviewRequest,
    };
    use wem_agent_core::agent::runtime::config::AgentConfig;
    use wem_agent_core::agent::tools::ToolRegistry;

    /// 装配后的注册表（与 SessionRegistry::assemble 同一条路）
    fn assembled_registry() -> ToolRegistry {
        let registry = ToolRegistry::new();
        crate::agent::tools::builtin::register(&registry);
        registry
    }

    /// 模型实际看到的 system：走真实装配链路（preview → pipeline → system::assemble），
    /// 守的是那一段，不是某个内部函数的输出
    fn assembled(registry: &Arc<ToolRegistry>) -> String {
        let cm = ContextManager::with_max(
            ContextPolicy {
                include_environment: false,
                ..Default::default()
            },
            1_000_000,
            Arc::new(DefaultPrompt),
            Arc::new(crate::agent::folder::GitProbe),
        );
        let preview = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio runtime")
            .block_on(cm.preview(PreviewRequest {
                user_context: Default::default(),
                agent_config: AgentConfig {
                    working_dir: std::path::PathBuf::from("/tmp/wem-test"),
                    ..Default::default()
                },
                tools: Arc::clone(registry),
                tool_names: registry.all_names(),
                context_budget: 1_000_000,
            }))
            .expect("preview assembles");
        wem_agent_core::agent::context::ContextProjector
            .project(&preview.context)
            .system
    }

    /// 前缀缓存的前提：system 组装不随时间变化（时间戳已移出，时间走 current_time
    /// 工具），同一输入两次组装逐字节相等，且不含当天日期串
    #[test]
    fn system_is_byte_stable() {
        let registry = Arc::new(assembled_registry());
        let a = assembled(&registry);
        let b = assembled(&registry);
        assert_eq!(a, b);
        let today = chrono::Local::now().format("%Y-%m-%d").to_string();
        assert!(!a.contains(&today), "system 不应包含日期（时间戳已移出）");
    }

    /// 身份段与规则段的身份：主 agent 看到自己的身份、规则、安全段
    #[test]
    fn main_system_carries_identity_rules_and_safety() {
        let registry = Arc::new(assembled_registry());
        let system = assembled(&registry);
        assert!(system.starts_with("You are Wem Agent"), "{system}");
        assert!(system.contains("## Behavior Rules"), "{system}");
        assert!(system.contains("## Safety"), "{system}");
    }

    /// 环境块：git 分支带未提交数、子 agent 占用、IDE 上下文按原样拼进去
    #[test]
    fn environment_block_renders_every_fact() {
        let snapshot = EnvironmentSnapshot {
            working_dir: "/p".into(),
            git_branch: Some("main".into()),
            git_dirty: 3,
            permission_mode: "bypass",
            ide_context: Some("<wem_context source=\"ide\">active_file: a.rs</wem_context>".into()),
            agents: "1/10（1 idle 2m）".into(),
        };
        let block = DefaultPrompt.environment_block(&snapshot);
        assert!(
            block.starts_with("<environment>\n  working_dir: /p\n"),
            "{block}"
        );
        assert!(
            block.contains("git_branch: main (3 uncommitted)"),
            "{block}"
        );
        assert!(block.contains("permission: bypass"), "{block}");
        assert!(block.contains("sub agents: 1/10"), "{block}");
        assert!(block.contains("active_file: a.rs"), "{block}");
        assert!(block.ends_with("</environment>"), "{block}");
        // 非 git 目录不渲染分支行
        let plain = EnvironmentSnapshot::default();
        let plain_block = DefaultPrompt.environment_block(&plain);
        assert!(!plain_block.contains("git_branch"));
        // IDE 上下文：有值渲染、None 与空白不产生空块
        assert!(!plain_block.contains("wem_context"), "无上下文时不渲染");
        let blank = EnvironmentSnapshot {
            ide_context: Some("   ".into()),
            ..Default::default()
        };
        assert!(
            !DefaultPrompt
                .environment_block(&blank)
                .contains("wem_context"),
            "空白内容不渲染"
        );
    }

    /// 身份段：子 agent 与复制 agent 各自说清任务、上级与回传通道，全局助手带工作目录
    #[test]
    fn identities_carry_task_parent_and_channel() {
        let sub = DefaultPrompt.sub_agent_identity("main", "审查依赖");
        assert!(sub.contains("dispatched by agent 'main'"), "{sub}");
        assert!(sub.contains("审查依赖"), "{sub}");
        assert!(sub.contains("send_to_main"), "{sub}");
        let copy = DefaultPrompt.copy_identity("main", "审查依赖");
        assert!(copy.contains("COPY of agent 'main'"), "{copy}");
        assert!(copy.contains("审查依赖"), "{copy}");
        assert!(copy.contains("send_to_main"), "{copy}");
        let assistant = DefaultPrompt.assistant_identity(std::path::Path::new("/wem"));
        assert!(assistant.contains("Wem Assistant"), "{assistant}");
        assert!(assistant.contains("/wem"), "{assistant}");
    }

    /// 占位与说明书的格式：重复结果指回上文、丢失结果点名调用 id、
    /// AGENTS.md 带来源路径且超限注明、工具指南按名字分节
    #[test]
    fn stubs_placeholders_and_folder_doc_are_worded() {
        assert_eq!(
            DefaultPrompt.repeat_result_stub(),
            "（与上文同一工具、同一参数的结果完全一致——文件未变，原文见上文那一条）"
        );
        assert_eq!(
            DefaultPrompt.lost_result_placeholder("t9"),
            "[工具结果已丢弃：找不到对应的调用 t9]"
        );
        let entries = [
            (std::path::Path::new("/r/AGENTS.md"), "root rules"),
            (std::path::Path::new("/r/src/AGENTS.md"), "sub rules"),
        ];
        let doc = DefaultPrompt.folder_doc(&entries, false);
        assert!(doc.starts_with("## Folder Instructions\n"), "{doc}");
        assert!(doc.contains("\n### /r/AGENTS.md\nroot rules\n"), "{doc}");
        assert!(doc.contains("\n### /r/src/AGENTS.md\nsub rules\n"), "{doc}");
        let truncated = DefaultPrompt.folder_doc(&entries, true);
        assert!(truncated.contains("[truncated: instructions exceed 32 KB total]"));
        let tools = DefaultPrompt.tools_section(&[("read_file", "读文件")]);
        assert!(tools.starts_with("## Available Tools\n"), "{tools}");
        assert!(tools.contains("\n### read_file\n读文件\n"), "{tools}");
    }

    /// 注入提示的措辞：催促点名 send_to_main，不完整调用带上每条错误
    #[test]
    fn nudges_name_the_channel_and_the_errors() {
        let nudge = DefaultPrompt.nudge_stalled();
        assert!(nudge.starts_with("send_to_main required"), "{nudge}");
        let incomplete = DefaultPrompt.tool_calls_incomplete("a；b");
        assert!(incomplete.contains("已整批丢弃"), "{incomplete}");
        assert!(incomplete.contains("a；b"), "{incomplete}");
        assert_eq!(DefaultPrompt.cancelled_tool_result(), "已取消");
        assert_eq!(
            DefaultPrompt.stop_hook_block("tests fail"),
            "[stop hook] tests fail"
        );
        assert!(DefaultPrompt.compact_stalled().contains("压缩收益不足"));
    }

    /// 折叠摘要：正文按来源标注，尾部交代丢了什么、留了多少
    #[test]
    fn fold_digest_labels_prose_and_reports_the_loss() {
        let digest = FoldDigest {
            dropped_results: 2,
            dropped_bytes: 3000,
            dropped_errors: 1,
            dropped_reasoning: 1,
            kept: vec![
                (MessageKind::User, "先看 a.rs".into()),
                (MessageKind::Assistant, "结论：需要替换".into()),
            ],
        };
        let text = DefaultPrompt.fold_digest(&digest);
        assert!(text.contains("[user] 先看 a.rs"), "{text}");
        assert!(text.contains("[assistant] 结论：需要替换"), "{text}");
        assert!(
            text.contains("已移除 2 条工具输出（3000 字节）、1 段推理草稿"),
            "{text}"
        );
        assert!(text.contains("其中 1 条是错误输出"), "{text}");
        assert!(text.contains("保留 2 条对话正文"), "{text}");
        assert!(text.contains("history_search"), "{text}");
    }

    /// 摘要指令：格式段与文件轨迹行都在，包装与标记成对
    #[test]
    fn summary_request_carries_format_and_files() {
        let request = DefaultPrompt.summary_request("a.rs, b.rs");
        assert!(
            request.starts_with("Summarize the conversation above"),
            "{request}"
        );
        assert!(request.contains("Use this EXACT format"), "{request}");
        assert!(request.contains("## Goal"), "{request}");
        assert!(request.contains("## Next Steps"), "{request}");
        assert!(
            request.contains(&format!(
                "{}a.rs, b.rs",
                DefaultPrompt.files_touched_marker()
            )),
            "{request}"
        );
        assert_eq!(
            DefaultPrompt.earlier_summary("done"),
            "[Summary of earlier conversation: done]"
        );
    }

    /// 退休交代与后台提醒：任务带摘要与 id，提醒带运行时长
    #[test]
    fn task_notices_carry_summary_and_elapsed() {
        assert!(DefaultPrompt.task_interruption(&[]).is_none());
        let running = [TaskLine {
            summary: "cargo test",
            id: "main",
        }];
        let text = DefaultPrompt.task_interruption(&running).unwrap();
        assert!(text.starts_with("[system] daemon 退休"), "{text}");
        assert!(text.contains("- cargo test（main）"), "{text}");
        assert_eq!(
            DefaultPrompt.background_progress("12s", "ok"),
            "已运行 12s：ok"
        );
        assert!(
            DefaultPrompt
                .background_silent("1m5s", "")
                .contains("仍无通知送达")
        );
    }
}
