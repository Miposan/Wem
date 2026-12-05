//! ToolDef — 发给模型的工具声明，与按 wire 拼 schema 的两个辅助

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolDef {
    pub name: String,
    pub description: String,
    pub input_schema: serde_json::Value,
}

/// Chat / Responses 共用的 function 体（{name, description, parameters}）：
/// 两条 wire 只差外层包不包一个 "function" 键
fn function_body(tool: &ToolDef) -> Value {
    serde_json::json!({
        "name": tool.name,
        "description": tool.description,
        "parameters": tool.input_schema,
    })
}

/// Chat Completions：{"type":"function","function":{name,description,parameters}}
pub(crate) fn chat_tool_schema(tool: &ToolDef) -> Value {
    serde_json::json!({
        "type": "function",
        "function": function_body(tool),
    })
}

/// Responses：{"type":"function", name, description, parameters}（不再套一层）
pub(crate) fn responses_tool_schema(tool: &ToolDef) -> Value {
    let Value::Object(body) = function_body(tool) else {
        // function_body 固定返回 object
        unreachable!("function_body 总是返回对象")
    };
    let mut out = serde_json::Map::new();
    out.insert("type".into(), Value::String("function".into()));
    out.extend(body);
    Value::Object(out)
}
