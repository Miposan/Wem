//! Prompt Assembly — System Prompt 模块化拼接
//!
//! 将 workspace 内容、工具指南、行为规则、安全约束分节组装为 system prompt。
//! 每轮从 Block System（通过 DB）加载 workspace 文件（OpenClaw 风格）。
//!
//! ## 拼装结构（按顺序）
//!
//! ```text
//! System Prompt:
//!   1. identity_section()     — Agent 角色定义 + 环境信息（工作目录、时间）
//!   2. Workspace 注入         — 从 /wem/ 加载的 soul / user / agents / longterm / today
//!   3. tools_section()        — 工具使用指南
//!   4. rules_section()        — 行为规则
//!   5. user_context_section() — 用户当前打开的文档和选中的 block
//!   6. safety_section()       — 安全约束
//! ```
//!
//! 如果提供了 system_prompt_override，则只使用 override + 工具指南 + 用户上下文，
//! 跳过 identity、workspace、rules、safety 等默认段落。

use crate::agent::tools::ToolRegistry;
use crate::agent::workspace::Workspace;
use crate::repo::Db;

/// 构建 system prompt。
///
/// 优先使用 system_prompt_override（如果提供且非空），
/// 否则按默认结构拼接：identity → workspace → tools → rules → user_context → safety。
pub fn build_system_prompt(
    allowed_tools: &[String],
    registry: &ToolRegistry,
    working_dir: &std::path::Path,
    system_prompt_override: Option<&str>,
    user_context: Option<&crate::agent::session::UserContext>,
    db: Option<&Db>,
) -> String {
    let mut parts = Vec::new();

    if let Some(override_prompt) = system_prompt_override {
        if !override_prompt.trim().is_empty() {
            parts.push(override_prompt.trim().to_string());
            let tool_guides = registry.tool_prompts(allowed_tools);
            if !tool_guides.is_empty() {
                parts.push(tools_section(&tool_guides));
            }
            if let Some(ctx) = user_context {
                if let Some(section) = user_context_section(ctx, db) {
                    parts.push(section);
                }
            }
            return parts.join("\n\n");
        }
    }

    parts.push(identity_section(working_dir));

    // Workspace 内容注入：从 Block System 加载 /wem/ 下的文档
    // 当前为扁平加载（L0 全量注入），后续按 Stable/Dynamic 分层
    if let Some(db) = db {
        if let Some(ws) = Workspace::load(db) {
            if let Some(ref soul) = ws.soul {
                parts.push(format!("## Soul\n{}", soul));
            }
            if let Some(ref user) = ws.user {
                parts.push(format!("## User\n{}", user));
            }
            if let Some(ref agents) = ws.agents {
                parts.push(format!("## Agents\n{}", agents));
            }
            if let Some(ref mem) = ws.global_memory {
                parts.push(format!("## Long-term Memory\n{}", mem));
            }
            if let Some(ref note) = ws.today_note {
                parts.push(format!("## Today's Note\n{}", note));
            }
        }
    }

    let tool_guides = registry.tool_prompts(allowed_tools);
    if !tool_guides.is_empty() {
        parts.push(tools_section(&tool_guides));
    }

    parts.push(rules_section());

    if let Some(ctx) = user_context {
        if let Some(section) = user_context_section(ctx, db) {
            parts.push(section);
        }
    }

    parts.push(safety_section());

    parts.join("\n\n")
}

fn identity_section(working_dir: &std::path::Path) -> String {
    format!(
        "You are Wem Agent, an AI assistant embedded in the Wem knowledge management system.\n\
         You help users manage documents, blocks, and files in their knowledge base.\n\n\
         ## Environment\n\
         - Working directory: {}\n\
         - Current time: {}",
        working_dir.display(),
        chrono::Local::now().format("%Y-%m-%d %H:%M:%S"),
    )
}

fn tools_section(guides: &[(&str, &str)]) -> String {
    let mut section = "## Available Tools\n".to_string();
    for (name, guide) in guides {
        section.push_str(&format!("\n### {}\n{}\n", name, guide));
    }
    section
}

fn rules_section() -> String {
    "## Behavior Rules\n\
     1. **Use tools proactively** — when a task involves file access or command execution, use tools rather than guessing.\n\
     2. **Read before write** — always read a file before editing to understand current content.\n\
     3. **Minimal edits** — prefer `file_edit` over `file_write` for modifications; change only what needs changing.\n\
     4. **Concise responses** — be brief and direct. Do not explain what you did unless asked.\n\
     5. **Error recovery** — if a tool fails, explain the error and suggest alternatives. Do not retry without changing your approach.\n\
     6. **Step by step** — for complex tasks, break them into clear sequential steps and execute one at a time.\n\
     7. **Natural context awareness** — you can see the user's current document and selection. Use this information naturally without mentioning \"system\", \"context\", or how you obtained it.\n\
     8. **Memory management** — use memory_write to persist important facts, user preferences, and insights. Use memory_search to recall past information. Keep workspace documents concise and high-signal.".to_string()
}

fn safety_section() -> String {
    "## Safety\n\
     - Preserve existing file content unless explicitly asked to overwrite.\n\
     - Do not execute destructive shell commands (rm -rf, git push --force, etc.) without explaining the consequences.\n\
     - Report errors clearly with full context.".to_string()
}

fn user_context_section(
    ctx: &crate::agent::session::UserContext,
    db: Option<&Db>,
) -> Option<String> {
    let doc_part = ctx.open_document_title.as_ref().map(|title| {
        let mut s = format!("## Context\nDocument: \"{}\"", title);
        if let Some(ref id) = ctx.open_document_id {
            s.push_str(&format!(" (id: {})", id));
        }
        s
    });

    let block_part = ctx.selected_blocks.as_ref().and_then(|blocks| {
        if blocks.is_empty() {
            return None;
        }
        let mut s = "Selected:\n".to_string();
        for b in blocks {
            let content = db
                .and_then(|db| {
                    let conn = crate::repo::lock_db(db);
                    crate::repo::block_repo::find_by_id(&conn, &b.id).ok()
                })
                .map(|block| String::from_utf8_lossy(&block.content).to_string())
                .unwrap_or_else(|| "<block not found>".to_string());

            let preview = if content.len() > 200 {
                format!("{}…", &content[..content.floor_char_boundary(200)])
            } else {
                content
            };
            s.push_str(&format!("- {}\n", preview));
        }
        Some(s)
    });

    match (doc_part, block_part) {
        (Some(d), Some(b)) => Some(format!("{}\n{}", d, b)),
        (Some(d), None) => Some(d),
        (None, Some(b)) => Some(format!("## Context\n{}", b)),
        (None, None) => None,
    }
}
