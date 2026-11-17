//! 模型给的工具参数：鲁棒解析 + 正确用法提示
//!
//! 模型给的参数串不总是合法 JSON——常见三种病：
//! 1. 双编码：整个参数又被包了一层字符串（"{\"path\":\"a.rs\"}"）
//! 2. 尾巴脏：JSON 后面跟了说明文字（{\"path\":\"a.rs\"} 注意这里…）
//! 3. 空参数：纯调一个不需要参数的工具却给了空串
//!
//! 能救就救：按上述次序修复后照常执行，并随结果回灌「正确用法」——
//! 模型下一轮自己改对，而不是把一次本可执行的调用判死。救不回来才
//! 判错（半截 JSON 通常是输出被截断，执行结果不可预期）。

use serde_json::Value;

use super::interface::Tool;

/// 解析结果
pub(crate) struct ParsedArgs {
    pub value: Value,
    /// 修复说明（None = 原样合法，没动过）。非 None 时执行结束要附用法提示
    pub repair: Option<&'static str>,
}

/// 鲁棒解析参数串。Err 携带原始 serde 错误（判错路径拼进回灌文案）
pub(crate) fn parse(raw: &str) -> Result<ParsedArgs, String> {
    let raw = raw.trim();
    if raw.is_empty() {
        // 无参数工具被调成空串：按空对象执行（工具自己会判缺字段）
        return Ok(ParsedArgs {
            value: Value::Object(Default::default()),
            repair: Some("参数为空"),
        });
    }
    match serde_json::from_str::<Value>(raw) {
        Ok(Value::String(inner)) => {
            // 双编码：值是一个字符串，但内容本身是 JSON 对象/数组
            let inner = inner.trim();
            if (inner.starts_with('{') || inner.starts_with('['))
                && let Ok(value) = serde_json::from_str::<Value>(inner)
            {
                return Ok(ParsedArgs {
                    value,
                    repair: Some("参数被双重编码，已解出内层 JSON"),
                });
            }
            Ok(ParsedArgs {
                value: Value::String(inner.to_string()),
                repair: None,
            })
        }
        Ok(value) => Ok(ParsedArgs {
            value,
            repair: None,
        }),
        Err(error) => {
            // 尾巴脏：取第一个括号配对完整的 JSON 前缀再试
            if let Some(prefix) = balanced_prefix(raw)
                && let Ok(value) = serde_json::from_str::<Value>(&prefix)
            {
                return Ok(ParsedArgs {
                    value,
                    repair: Some("JSON 之后有多余内容，已取有效前缀"),
                });
            }
            Err(error.to_string())
        }
    }
}

/// 括号配对的 JSON 前缀：从首个 { / [ 起扫到深度归零处（字符串内的括号不算）。
/// 没找到完整配对（半截 JSON）返回 None——那属于截断，不猜
fn balanced_prefix(raw: &str) -> Option<String> {
    let mut depth = 0i32;
    let mut in_string = false;
    let mut escaped = false;
    for (index, ch) in raw.char_indices() {
        if in_string {
            match ch {
                '\\' if !escaped => escaped = true,
                '"' if !escaped => in_string = false,
                _ => escaped = false,
            }
            continue;
        }
        match ch {
            '"' => in_string = true,
            '{' | '[' => depth += 1,
            '}' | ']' => {
                depth -= 1;
                if depth == 0 {
                    return Some(raw[..index + ch.len_utf8()].to_string());
                }
                if depth < 0 {
                    return None;
                }
            }
            _ => {}
        }
    }
    None
}

/// 工具正确用法摘要（参数被修复 / 校验失败后随结果回灌）。
/// 只讲模型需要的那几件事：叫什么、干什么、参数长什么样
pub(crate) fn usage_hint(tool: &dyn Tool) -> String {
    let schema = tool.input_schema();
    let required: Vec<&str> = schema["required"]
        .as_array()
        .map(|list| list.iter().filter_map(|v| v.as_str()).collect())
        .unwrap_or_default();
    let mut params = Vec::new();
    if let Some(properties) = schema["properties"].as_object() {
        for (name, sub) in properties {
            let kind = sub["type"].as_str().unwrap_or("any");
            let values = sub["enum"]
                .as_array()
                .map(|list| {
                    list.iter()
                        .filter_map(|v| v.as_str())
                        .collect::<Vec<_>>()
                        .join("/")
                })
                .filter(|values| !values.is_empty())
                .map(|values| format!(" {values}"))
                .unwrap_or_default();
            let mark = if required.contains(&name.as_str()) {
                "必填"
            } else {
                "可选"
            };
            params.push(format!("\"{name}\": {kind}{values} {mark}"));
        }
    }
    let params = if params.is_empty() {
        "该工具不收参数".to_string()
    } else {
        format!("参数 JSON：{{{}}}", params.join(", "))
    };
    format!(
        "正确用法：{} 用于「{}」。{params}",
        tool.name(),
        tool.description()
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::tools::current_time::CurrentTime;

    #[test]
    fn legal_json_passes_untouched() {
        let parsed = parse(r#"{"path":"a.rs"}"#).unwrap();
        assert_eq!(parsed.value["path"], "a.rs");
        assert!(parsed.repair.is_none());
    }

    #[test]
    fn empty_args_become_object_with_repair_note() {
        let parsed = parse("  ").unwrap();
        assert_eq!(parsed.value, serde_json::json!({}));
        assert!(parsed.repair.is_some());
    }

    #[test]
    fn double_encoded_args_are_unwrapped() {
        let parsed = parse(r#""{\"path\":\"a.rs\"}""#).unwrap();
        assert_eq!(parsed.value["path"], "a.rs");
        assert!(parsed.repair.unwrap().contains("双重编码"));
    }

    #[test]
    fn trailing_garbage_keeps_balanced_prefix() {
        // 模型把说明写在 JSON 后面 —— 取有效前缀照常执行
        let parsed = parse(r#"{"path":"a.rs"} 注意这里是相对路径"#).unwrap();
        assert_eq!(parsed.value["path"], "a.rs");
        assert!(parsed.repair.unwrap().contains("多余内容"));
    }

    #[test]
    fn truncated_json_is_an_error_not_a_guess() {
        // 半截 JSON = 输出被截断，执行结果不可预期，不猜
        assert!(parse(r#"{"path":"a"#).is_err());
    }

    #[test]
    fn usage_hint_lists_required_and_optional_params() {
        let hint = usage_hint(&CurrentTime);
        assert!(hint.contains("current_time"), "{hint}");
        assert!(hint.contains("该工具不收参数"), "{hint}");
    }
}
