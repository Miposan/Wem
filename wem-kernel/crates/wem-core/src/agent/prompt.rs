//! Prompt Assembly — System Prompt 模块化拼接
//!
//! 将 identity、工具指南、行为规则、安全约束分节组装为 system prompt。
//!
//! ## 拼装结构（按顺序）
//!
//! ```text
//! System Prompt:
//!   1. identity_section()     — Agent 角色定义 + 环境信息（工作目录、时间）
//!   2. tools_section()        — 工具使用指南
//!   3. rules_section()        — 行为规则
//!   4. user_context_section() — 用户当前打开的文档（前端注入）
//!   5. safety_section()       — 安全约束
//! ```
//!
//! 注：workspace 知识注入、选中 block 内容查询已随「agent 与笔记系统分离」移除。
//! agent 不再直接读知识库；用户上下文由前端通过 `UserContext` 显式传入；
//! 后续如需 agent 感知知识库，以独立注入层（走 daemon API）接回，而非在 agent 内耦合。

use crate::agent::tools::ToolRegistry;

/// 构建 system prompt。
///
/// 优先使用 system_prompt_override（非空时只用 override + 工具指南 + 用户上下文），
/// 否则按默认结构拼接：identity → tools → rules → user_context → safety。
pub fn build_system_prompt(
    allowed_tools: &[String],
    registry: &ToolRegistry,
    working_dir: &std::path::Path,
    system_prompt_override: Option<&str>,
    user_context: Option<&crate::agent::session::UserContext>,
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
                if let Some(section) = user_context_section(ctx) {
                    parts.push(section);
                }
            }
            return parts.join("\n\n");
        }
    }

    parts.push(identity_section(working_dir));

    let tool_guides = registry.tool_prompts(allowed_tools);
    if !tool_guides.is_empty() {
        parts.push(tools_section(&tool_guides));
    }

    parts.push(rules_section());

    if let Some(ctx) = user_context {
        if let Some(section) = user_context_section(ctx) {
            parts.push(section);
        }
    }

    parts.push(safety_section());

    parts.join("\n\n")
}

fn identity_section(working_dir: &std::path::Path) -> String {
    format!(
        "You are Wem Agent, an AI assistant embedded in the Wem knowledge workspace.\n\
         You help users with coding, file operations, and shell commands.\n\n\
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
     7. **Natural context awareness** — you can see the user's current document context. Use this information naturally without mentioning \"system\", \"context\", or how you obtained it.".to_string()
}

fn safety_section() -> String {
    "## Safety\n\
     - Preserve existing file content unless explicitly asked to overwrite.\n\
     - Do not execute destructive shell commands (rm -rf, git push --force, etc.) without explaining the consequences.\n\
     - Report errors clearly with full context.".to_string()
}

/// 用户上下文段落：当前打开的文档标题（由前端经 `UserContext` 注入）。
///
/// 选中 block 的内容查询已移除（原依赖笔记系统）；前端如需让 agent 感知选中内容，
/// 后续通过扩展 `UserContext` 字段直接传入文本，而非 agent 反查知识库。
fn user_context_section(ctx: &crate::agent::session::UserContext) -> Option<String> {
    ctx.open_document_title.as_ref().map(|title| {
        let mut s = format!("## Context\nDocument: \"{}\"", title);
        if let Some(ref id) = ctx.open_document_id {
            s.push_str(&format!(" (id: {})", id));
        }
        s
    })
}
