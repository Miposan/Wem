//! 消息模型 — 对话消息的统一表示
//!
//! 整个项目的地基：内核、daemon、TUI、Web 前端都用这几个类型描述「一条消息」。
//!
//! ## 结构
//!
//! 一条消息（[`Message`]）= 角色（[`Role`]）+ 内容块列表（`Vec<ContentBlock>`）。
//! 普通文字、工具调用、工具结果各是一种块，可以混在同一条消息里。
//!
//! ## 工具配对铁律
//!
//! AI 与工具的配合在数据上是一问一答，靠 id 配对：
//!
//! ```text
//! Assistant 消息: [ToolUse(id="abc", name="file_read", 参数)]
//! User      消息: [ToolResult(tool_use_id="abc", content="文件内容...")]
//! ```
//!
//! - `ToolUse.id` ↔ `ToolResult.tool_use_id` 必须一一对应，不可拆散——改写历史的路径（如压缩）删旧消息时必须整对保留或整对删除，
//!   孤儿 tool_result 会导致 Anthropic/DeepSeek 端点 400
//! - 同一轮的多个 tool_result 必须合并在**一条** User 消息里，且与tool_use **同序**（Anthropic 协议严格要求，乱序也是 400）
//! - ToolResult 挂在 User 角色上：工具结果以「用户」身份喂回模型，
//!   这是 Anthropic Messages 接口的规矩
//!
//! ## 思考链回传规矩（deepseek 官方文档，2026-08）
//!
//! 模型在回答前的思考过程落在 [`ContentBlock::Thinking`]，随 assistant 消息进历史。
//! 三种 wire 协议对「旧思考要不要发回模型」规矩不同，convert 层负责投影：
//!
//! - **Chat**：带工具调用的 assistant 轮次，思考必须以 `reasoning_content`
//!   （字段名随 provider：reasoning_content / thinking / reasoning）回传，
//!   **不发回直接 400**（deepseek 官方明说；glm 同规矩）。
//!   无工具轮次的思考回传会被忽略，统一全量回传最简单
//! - **Responses**：转成扁平 `{type:"reasoning", content:[{type:"reasoning_text"}]}`
//!   item 明文回传（deepseek 支持；Codex 每轮都这么做，让模型延续上一轮思考）
//! - **Anthropic**：thinking 块回传需带原始 `signature` 加密签名，Wem 未存签名，
//!   convert 时剥离（无签名块发回会被真 Anthropic 拒绝；思考不延续，无 400 风险）
//!
//! ## 序列化
//!
//! serde 标签式（`tag = "type"`，snake_case），如
//! `{"type":"tool_use","id":"...","name":"...","input":{...}}`——
//! 与 Anthropic API 的内容块格式一致，wire 层无需再转换。

use serde::{Deserialize, Serialize};

/// 消息角色
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    System,
    User,
    Assistant,
}

/// 消息内容块（文本 / 思考 / 工具调用 / 工具结果）
///
/// Thinking 只出现在 Assistant 消息里（模型回答前的思考链），
/// 回传规矩见文件头「思考链回传规矩」。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ContentBlock {
    Text { text: String },
    Thinking {
        text: String,
    },
    ToolUse {
        id: String,
        name: String,
        input: serde_json::Value,
    },
    ToolResult {
        tool_use_id: String,
        content: String,
        #[serde(default)]
        is_error: bool,
    },
}

/// 一条消息
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Message {
    pub role: Role,
    pub content: Vec<ContentBlock>,
}

impl Message {
    pub fn user(text: impl Into<String>) -> Self {
        Self { role: Role::User, content: vec![ContentBlock::Text { text: text.into() }] }
    }

    pub fn assistant(text: impl Into<String>) -> Self {
        Self { role: Role::Assistant, content: vec![ContentBlock::Text { text: text.into() }] }
    }

    pub fn assistant_tool_calls(calls: Vec<ContentBlock>) -> Self {
        Self { role: Role::Assistant, content: calls }
    }

    pub fn tool_result(tool_use_id: String, content: String, is_error: bool) -> Self {
        Self {
            role: Role::User,
            content: vec![ContentBlock::ToolResult { tool_use_id, content, is_error }],
        }
    }

    pub fn text_content(&self) -> Option<&str> {
        self.content.iter().find_map(|b| match b {
            ContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        })
    }
}
