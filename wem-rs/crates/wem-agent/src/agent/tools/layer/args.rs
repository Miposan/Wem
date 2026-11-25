//! 模型给的调用：名字兼容 + 参数鲁棒解析 + 正确用法提示
//!
//! 模型给的参数串不总是合法 JSON——常见三种病：
//! 1. 双编码：整个参数又被包了一层字符串（"{\"path\":\"a.rs\"}"）
//! 2. 尾巴脏：JSON 后面跟了说明文字（{\"path\":\"a.rs\"} 注意这里…）
//! 3. 空参数：纯调一个不需要参数的工具却给了空串
//!
//! 能救就救：按上述次序修复后照常执行，并随结果回灌「正确用法」——
//! 模型下一轮自己改对，而不是把一次本可执行的调用判死。救不回来才
//! 判错（半截 JSON 通常是输出被截断，执行结果不可预期）。
//!
//! 工具名同理：「read」「bash」这类别名先映射到本工具集里的真名再执行。
//! 映射只在「名字不同、参数语义相同」时成立（见 aliases，edit 就不收）。

use serde_json::Value;

use super::interface::Tool;

/// 常见别名 → 本工具集的规范名。只收参数语义相同的对：read/cat 读文件与
/// read_file 同形；edit 不收——模型的 edit（old/new 串替换）与
/// apply_patch（补丁格式）参数语义不同，硬映射会执行出错误结果
const ALIASES: &[(&str, &str)] = &[
    // 旧名/别家写法统一收进来：模型在不同框架的训练下会把读/写叫成
    // file_read、FileRead、readFile……入口映射一次，下游只见规范名
    ("fileread", "read_file"),
    ("filewrite", "write_file"),
    ("read", "read_file"),
    ("cat", "read_file"),
    ("view", "read_file"),
    ("write", "write_file"),
    ("createfile", "write_file"),
    ("savefile", "write_file"),
    ("bash", "shell_exec"),
    ("sh", "shell_exec"),
    ("shell", "shell_exec"),
    ("exec", "shell_exec"),
    ("execute", "shell_exec"),
    ("executecommand", "shell_exec"),
    ("runshellcommand", "shell_exec"),
    ("runcommand", "shell_exec"),
    ("terminal", "shell_exec"),
    ("run", "shell_exec"),
    ("search", "grep"),
    ("ripgrep", "grep"),
    ("rg", "grep"),
    ("grepsearch", "grep"),
    ("searchfiles", "grep"),
    ("find", "glob"),
    ("findfiles", "glob"),
    ("globsearch", "glob"),
    ("list", "glob"),
    ("webfetch", "web_fetch"),
    ("fetch", "web_fetch"),
    ("websearch", "web_search"),
    // 改名前的旧名：目录查询三个工具从 app_* 改成 source_* 之后，
    // 模型可能照着旧会话里的写法调用
    ("applist", "source_list"),
    ("appget", "source_get"),
    ("appsetenabled", "source_set_enabled"),
];

/// 名字归一：小写、去掉分隔符（read-file / ReadFile / READ_FILE 同义）
fn normalize_name(name: &str) -> String {
    name.chars()
        .filter(|c| *c != '-' && *c != '_' && *c != ' ')
        .flat_map(char::to_lowercase)
        .collect()
}

/// 把一份工具名清单（例如 spawn_agent 的 tools 参数）归一成注册表里的规范名。
///
/// 为什么需要：清单是模型写的，模型在不同框架的训练下会把读/写叫成
/// file_read、readFile……直接拿去做集合求交会被静默剔除，子 agent 因此
/// 丢掉读文件这类工具（实测：一次工具改名之后，只有名字没动过的工具活了下来）。
/// 归一放在求交之前做，旧写法自愈。注册表里确实没有的名字仍然剔除
///（拼写错误 / 已下架）。
pub(crate) fn canonicalize_names(names: &[String], available: &[String]) -> Vec<String> {
    names
        .iter()
        .filter_map(|name| resolve_tool_name(name, available).map(|(canonical, _)| canonical))
        .collect()
}

/// 把模型给的工具名映射到本工具集里的规范名。
///
/// 先认拼写差异（大小写 / `-` / `_`），再查别名表；都不中返回 None
///（调用方按「未知工具」处理，附最近邻建议）。命中别名时返回说明文字，
/// 执行成功后会随结果回灌给模型——下一轮它直接用规范名
pub(crate) fn resolve_tool_name(
    name: &str,
    available: &[String],
) -> Option<(String, Option<String>)> {
    let wanted = normalize_name(name);
    if let Some(hit) = available
        .iter()
        .find(|candidate| normalize_name(candidate) == wanted)
    {
        let note = (hit.as_str() != name)
            .then(|| format!("工具名 {name} 不是本工具集的写法，已按 {hit} 执行"));
        return Some((hit.clone(), note));
    }
    let (_, target) = ALIASES.iter().find(|(alias, _)| *alias == wanted)?;
    // 目标工具不一定在本 step 可用（按权限/角色过滤）：不可用就不映射，
    // 走「未知工具」路径——否则等于给出「已知但不可用」的错误答案
    available
        .iter()
        .find(|candidate| candidate.as_str() == *target)
        .map(|hit| {
            (
                hit.clone(),
                Some(format!("工具名 {name} 不是本工具集的写法，已按 {hit} 执行")),
            )
        })
}

/// 参数形状归一：把常见别名参数搬到规范形状（只做无歧义的搬移）。
/// 返回说明文字（搬过就提示）；未动返回 None
pub(crate) fn normalize_args(tool: &str, args: &mut Value) -> Option<String> {
    let object = args.as_object_mut()?;
    match tool {
        // read_file 的规范形状是 files 数组；模型常给单数 path / file_path
        "read_file" if !object.contains_key("files") => {
            let path = object
                .remove("path")
                .or_else(|| object.remove("file_path"))?;
            let mut entry = serde_json::Map::new();
            entry.insert("path".into(), path);
            for key in ["offset", "limit"] {
                if let Some(value) = object.remove(key) {
                    entry.insert(key.into(), value);
                }
            }
            object.insert("files".into(), Value::Array(vec![Value::Object(entry)]));
            Some("单数 path 已按 files[0] 处理".to_string())
        }
        // task_output 的规范形状是 task_ids 数组
        "task_output" if !object.contains_key("task_ids") => {
            let id = object.remove("task_id")?;
            object.insert("task_ids".into(), Value::Array(vec![id]));
            Some("单数 task_id 已按 task_ids[0] 处理".to_string())
        }
        _ => None,
    }
}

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

/// 工具调用落盘时使用的输入形状。
///
/// Anthropic 要求 `tool_use.input` 是对象；模型偶尔会给出截断或非对象的参数，
/// 这时保留原文，但包成对象，保证失败调用也能在后续轮次原样重放。
pub(crate) fn model_input(raw: &str) -> Value {
    let value = parse(raw)
        .map(|parsed| parsed.value)
        .unwrap_or_else(|_| Value::String(raw.to_string()));
    into_object(value)
}

pub(crate) fn into_object(value: Value) -> Value {
    match value {
        Value::Object(_) => value,
        other => serde_json::json!({ "_raw_arguments": other }),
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
    use crate::agent::tools::builtin::current_time::CurrentTime;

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
    fn truncated_raw_input_stays_replayable() {
        assert_eq!(
            model_input(r#"{"path":"a"#),
            serde_json::json!({ "_raw_arguments": r#"{"path":"a"# })
        );
    }

    #[test]
    fn usage_hint_lists_required_and_optional_params() {
        let hint = usage_hint(&CurrentTime);
        assert!(hint.contains("current_time"), "{hint}");
        assert!(hint.contains("该工具不收参数"), "{hint}");
    }

    // ─── 名字兼容层 ───

    fn available() -> Vec<String> {
        ["read_file", "write_file", "shell_exec", "grep"]
            .iter()
            .map(|s| s.to_string())
            .collect()
    }

    /// 别名与拼写差异都映射到规范名，并带回说明（执行后回灌给模型）
    #[test]
    fn alias_and_spelling_map_to_the_canonical_name() {
        let names = available();
        let (name, note) = resolve_tool_name("read", &names).expect("read 别名");
        assert_eq!(name, "read_file");
        assert!(note.unwrap().contains("read_file"));

        let (name, note) = resolve_tool_name("FileRead", &names).expect("拼写差异");
        assert_eq!(name, "read_file");
        assert!(note.is_some(), "拼写不同也要说明");

        let (name, note) = resolve_tool_name("read_file", &names).expect("规范名");
        assert_eq!(name, "read_file");
        assert!(note.is_none(), "规范名不该产生说明");
    }

    /// 目标不在本步可用集合时不映射：给「已知但不可用」比「未知工具」更误导
    #[test]
    fn alias_target_missing_from_the_set_is_not_mapped() {
        let only_read = vec!["read_file".to_string()];
        assert!(resolve_tool_name("bash", &only_read).is_none());
    }

    /// 单数路径搬进 files[0]，offset/limit 一并带走——模型常给单数形状
    #[test]
    fn single_path_is_normalized_into_files() {
        let mut args = serde_json::json!({"path": "a.rs", "offset": 5});
        let note = normalize_args("read_file", &mut args).expect("应搬移");
        assert!(note.contains("files[0]"));
        assert_eq!(args["files"][0]["path"], "a.rs");
        assert_eq!(args["files"][0]["offset"], 5);
        assert!(args.get("path").is_none(), "旧键应被搬走");
    }

    /// 已经是对的形状不动（幂等），空对象也不动
    #[test]
    fn normalized_shapes_are_left_alone() {
        let mut args = serde_json::json!({"files": [{"path": "a.rs"}]});
        assert!(normalize_args("read_file", &mut args).is_none());
        let mut empty = serde_json::json!({});
        assert!(normalize_args("read_file", &mut empty).is_none());
    }
}
