//! ChatClient 的测试（流解析 / 消息投影 / 图片投影）
//!
//! 从实现文件尾部拆出（规矩：测试独立 _tests.rs，实现文件保持可读性）。

use super::*;
use crate::agent::provider::ContentBlock;

#[test]
fn parse_text_delta() {
    let data = r#"{"choices":[{"delta":{"content":"hello"}}]}"#;
    let events = ChatStreamParser::new(None).parse_event(data);
    assert!(matches!(events[0], Ok(StreamEvent::TextDelta { .. })));
}

#[test]
fn parse_reasoning_content() {
    // GLM/DeepSeek 思考链：thinking_field = ReasoningContent 解析 reasoning_content
    let data = r#"{"choices":[{"delta":{"reasoning_content":"思考中..."}}]}"#;
    let events = ChatStreamParser::new(Some(ThinkingField::ReasoningContent)).parse_event(data);
    assert!(matches!(events[0], Ok(StreamEvent::Thinking { .. })));
}

#[test]
fn parse_thinking_skipped_when_field_none() {
    // thinking_field = None 时不解析思考链（普通 OpenAI 模型）
    let data = r#"{"choices":[{"delta":{"reasoning_content":"忽略"}}]}"#;
    let events = ChatStreamParser::new(None).parse_event(data);
    assert!(events.is_empty(), "应忽略 reasoning_content: {events:?}");
}

#[test]
fn parse_tool_call_begin() {
    let data = r#"{"choices":[{"delta":{"tool_calls":[{"id":"call_1","function":{"name":"file_read"}}]}}]}"#;
    let events = ChatStreamParser::new(None).parse_event(data);
    assert!(matches!(events[0], Ok(StreamEvent::ToolCallBegin { .. })));
}

#[test]
fn parse_usage_done() {
    let data = r#"{"choices":[],"usage":{"prompt_tokens":100,"completion_tokens":50}}"#;
    let events = ChatStreamParser::new(None).parse_event(data);
    assert!(matches!(events[0], Ok(StreamEvent::Done { .. })));
}

#[test]
fn parse_done_marker() {
    let events = ChatStreamParser::new(None).parse_event("[DONE]");
    assert!(matches!(events[0], Ok(StreamEvent::Done { .. })));
}

#[test]
fn parallel_tool_calls_routed_by_index() {
    // 并行两调用（deepseek 恒并行场景）：id 只在首 chunk 出现，
    // 后续 arguments 片段按 index 路由到正确 id，不串槽
    let mut p = ChatStreamParser::new(None);
    let begin = p.parse_event(
        r#"{"choices":[{"delta":{"tool_calls":[
            {"index":0,"id":"call_a","function":{"name":"file_read","arguments":""}},
            {"index":1,"id":"call_b","function":{"name":"grep","arguments":""}}
        ]}}]}"#,
    );
    assert_eq!(begin.len(), 2);
    // 两调用的参数片段交错到达
    let d1 = p.parse_event(
        r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"{\"pa"}}]}}]}"#,
    );
    let d2 = p.parse_event(
        r#"{"choices":[{"delta":{"tool_calls":[{"index":1,"function":{"arguments":"{\"q\""}}]}}]}"#,
    );
    let d3 = p.parse_event(
        r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"th\":\"a.rs\"}"}}]}}]}"#,
    );
    let delta_id = |e: &Result<StreamEvent, ProviderError>| match e {
        Ok(StreamEvent::ToolCallDelta { id, .. }) => id.clone(),
        _ => String::new(),
    };
    assert_eq!(delta_id(&d1[0]), "call_a");
    assert_eq!(delta_id(&d2[0]), "call_b");
    assert_eq!(delta_id(&d3[0]), "call_a");
}

#[test]
fn convert_thinking_roundtrip() {
    // 工具轮 assistant（含思考）→ 回传 reasoning_content 顶层字段（deepseek 官方规矩）
    use crate::agent::provider::ContentBlock;
    let msgs = vec![Message {
        role: Role::Assistant,
        content: vec![
            ContentBlock::Thinking { text: "需要先读文件".into() },
            ContentBlock::ToolUse { id: "call_1".into(), name: "file_read".into(), input: serde_json::json!({"path":"a.rs"}) },
        ],
    }];
    let out = ChatClient::convert_messages("sys", &msgs, Some(ThinkingField::ReasoningContent), false);
    assert_eq!(out[1]["reasoning_content"], "需要先读文件");
    assert_eq!(out[1]["tool_calls"][0]["id"], "call_1");

    // thinking_field = None 的 provider：思考字段剥离（不认识该字段）
    let out2 = ChatClient::convert_messages("sys", &msgs, None, false);
    assert!(out2[1].get("reasoning_content").is_none());
}

#[test]
fn image_projection_vision_on_off() {
    let path = crate::agent::provider::test_support::write_test_png("wem_test_chat.png");
    let msgs = vec![Message {
        role: Role::User,
        content: vec![crate::agent::provider::ContentBlock::Image { path: path.clone() }],
    }];
    // vision=true：content 数组 + image_url 块（data URL 内嵌 base64）
    let on = ChatClient::convert_messages("sys", &msgs, None, true);
    assert_eq!(on[1]["content"][0]["type"], "image_url");
    assert!(on[1]["content"][0]["image_url"]["url"]
        .as_str().unwrap()
        .starts_with("data:image/png;base64,"));
    // vision=false：降级文字占位（纯文本模型收图会 400）
    let off = ChatClient::convert_messages("sys", &msgs, None, false);
    assert_eq!(off[1]["content"].as_str().unwrap(), "[image omitted: this model has no vision support]");
}

#[test]
fn tool_result_image_split_to_user_message() {
    // 工具结果里的图片：文字进 role:tool（字符串），图拆相邻 user 消息发
    let path = crate::agent::provider::test_support::write_test_png("wem_test_chat_tool.png");
    let msgs = vec![Message::tool_result_blocks(
        "call_1",
        vec![
            crate::agent::provider::ContentBlock::Text { text: "(image: a.png, 0.1 KB)".into() },
            crate::agent::provider::ContentBlock::Image { path: path.clone() },
        ],
        false,
    )];
    let out = ChatClient::convert_messages("sys", &msgs, None, true);
    assert_eq!(out[1]["role"], "tool");
    assert_eq!(out[1]["tool_call_id"], "call_1");
    assert_eq!(out[1]["content"].as_str().unwrap(), "(image: a.png, 0.1 KB)");
    assert_eq!(out[2]["content"][0]["type"], "image_url");
}

#[test]
fn multi_tool_round_images_flush_after_all_tools() {
    // 同一轮双工具结果（配对铁律：合并在一条 user 消息），第一个带图：
    // 图片消息必须排在全部 tool 消息之后——OpenAI 严格校验 assistant(tool_calls)
    // 后紧跟 tool 消息，中间插 user 会 400
    let path = crate::agent::provider::test_support::write_test_png("wem_test_chat_multi.png");
    let msgs = vec![Message {
        role: Role::User,
        content: vec![
            ContentBlock::ToolResult {
                tool_use_id: "call_a".into(),
                content: vec![
                    ContentBlock::Text { text: "read image".into() },
                    ContentBlock::Image { path },
                ],
                is_error: false,
            },
            ContentBlock::ToolResult {
                tool_use_id: "call_b".into(),
                content: vec![ContentBlock::Text { text: "plain".into() }],
                is_error: false,
            },
        ],
    }];
    let out = ChatClient::convert_messages("sys", &msgs, None, true);
    assert_eq!(out[1]["role"], "tool");
    assert_eq!(out[1]["tool_call_id"], "call_a");
    assert_eq!(out[2]["role"], "tool");
    assert_eq!(out[2]["tool_call_id"], "call_b");
    assert_eq!(out[3]["role"], "user");
    assert_eq!(out[3]["content"][0]["type"], "image_url");
}
