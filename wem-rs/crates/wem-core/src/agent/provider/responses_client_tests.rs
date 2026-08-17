//! ResponsesClient 的测试（item 投影 / 图片拆分）
//!
//! 从实现文件尾部拆出（规矩：测试独立 _tests.rs，实现文件保持可读性）。

use super::*;

#[test]
fn convert_user_and_system() {
    let system = "sys";
    let msgs = vec![Message::user("你好")];
    let input = ResponsesClient::convert_messages(system, &msgs, false);
    assert_eq!(input[0], json!({ "role": "system", "content": "sys" }));
    assert_eq!(
        input[1],
        json!({ "role": "user", "content": [{ "type": "input_text", "text": "你好" }] })
    );
}

#[test]
fn convert_tool_call_and_result() {
    // assistant 的工具调用 + 下一条 user 的工具结果
    let msgs = vec![
        Message {
            role: Role::Assistant,
            content: vec![ContentBlock::ToolUse {
                id: "call_01".into(),
                name: "get_weather".into(),
                input: json!({ "city": "Beijing" }),
            }],
        },
        Message::tool_result("call_01", "sunny", false),
    ];
    let input = ResponsesClient::convert_messages("sys", &msgs, false);
    assert_eq!(
        input[1],
        json!({
            "type": "function_call",
            "call_id": "call_01",
            "name": "get_weather",
            "arguments": r#"{"city":"Beijing"}"#,
        })
    );
    assert_eq!(
        input[2],
        json!({ "type": "function_call_output", "call_id": "call_01", "output": "sunny" })
    );
}

#[test]
fn convert_error_result_prefixes_error() {
    let msgs = vec![Message::tool_result("call_02", "boom", true)];
    let input = ResponsesClient::convert_messages("sys", &msgs, false);
    assert_eq!(
        input[1]["output"],
        Value::String("Error: boom".into()),
        "is_error 结果需带 Error 前缀（Responses 协议无 is_error 字段）"
    );
}

#[test]
fn parse_reasoning_delta() {
    let data = r#"{"type":"response.reasoning_text.delta","delta":"思考中","item_id":"x"}"#;
    let events = parse_stream_event(data);
    assert!(matches!(events[0], Ok(StreamEvent::Thinking { .. })));
}

#[test]
fn parse_text_delta() {
    // 正文增量在 delta 字段（OpenAI/DeepSeek 协议），不在 text
    let data = r#"{"type":"response.output_text.delta","delta":"hello","item_id":"x"}"#;
    let events = parse_stream_event(data);
    assert!(matches!(&events[0], Ok(StreamEvent::TextDelta { text }) if text == "hello"));
}

#[test]
fn parse_text_delta_ignores_wrong_field() {
    // 用 text 字段（旧错误实现）应解析不到正文
    let data = r#"{"type":"response.output_text.delta","text":"nope","item_id":"x"}"#;
    let events = parse_stream_event(data);
    assert!(events.is_empty(), "错误字段不应产生 TextDelta: {events:?}");
}

#[test]
fn parse_function_call_added_and_done() {
    let added = r#"{"type":"response.output_item.added","item":{"type":"function_call","call_id":"call_00_abc","name":"get_weather","arguments":""}}"#;
    let events = parse_stream_event(added);
    assert!(matches!(&events[0], Ok(StreamEvent::ToolCallBegin { id, name })
        if id.as_str() == "call_00_abc" && name.as_str() == "get_weather"));

    let done = r#"{"type":"response.output_item.done","item":{"type":"function_call","call_id":"call_00_abc","name":"get_weather","arguments":"{}"}}"#;
    let events = parse_stream_event(done);
    assert!(matches!(&events[0], Ok(StreamEvent::ToolCallEnd { id }) if id.as_str() == "call_00_abc"));
}

#[test]
fn parse_args_delta() {
    let data = r#"{"type":"response.function_call_arguments.delta","delta":"{\"city\":","item_id":"x"}"#;
    let events = parse_stream_event(data);
    assert!(matches!(&events[0], Ok(StreamEvent::ToolCallDelta { args_json, .. })
        if args_json.as_str() == r#"{"city":"#));
}

#[test]
fn parse_completed_usage() {
    let data = r#"{"type":"response.completed","response":{"usage":{"input_tokens":100,"output_tokens":50,"total_tokens":150}}}"#;
    let events = parse_stream_event(data);
    assert!(matches!(&events[0], Ok(StreamEvent::Done { usage })
        if usage.input_tokens == 100 && usage.output_tokens == 50));
}

#[test]
fn parse_incomplete_usage() {
    // incomplete（max_output_tokens 截断）同样带 usage（deepseek 官方文档）
    let data = r#"{"type":"response.incomplete","response":{"usage":{"input_tokens":80,"output_tokens":40}}}"#;
    let events = parse_stream_event(data);
    assert!(matches!(&events[0], Ok(StreamEvent::Done { usage })
        if usage.input_tokens == 80 && usage.output_tokens == 40));
}

#[test]
fn parse_args_delta_routes_by_item_id() {
    // 并行多调用：arguments.delta 靠 item_id 标识归属（deepseek 恒并行场景）
    let data = r#"{"type":"response.function_call_arguments.delta","item_id":"fc_2","delta":"{\"pa"}"#;
    let events = parse_stream_event(data);
    assert!(matches!(&events[0], Ok(StreamEvent::ToolCallDelta { id, args_json })
        if id == "fc_2" && args_json == "{\"pa"));
}

#[test]
fn convert_thinking_to_reasoning_item() {
    // 思考链 → 独立 reasoning item 明文回传（deepseek 支持，Codex 同款格式）
    let msgs = vec![Message {
        role: Role::Assistant,
        content: vec![
            ContentBlock::Thinking { text: "需要先读文件".into() },
            ContentBlock::ToolUse { id: "call_1".into(), name: "file_read".into(), input: serde_json::json!({"path":"a.rs"}) },
        ],
    }];
    let out = ResponsesClient::convert_messages("sys", &msgs, false);
    assert_eq!(out[1]["type"], "reasoning");
    assert_eq!(out[1]["content"][0]["type"], "reasoning_text");
    assert_eq!(out[1]["content"][0]["text"], "需要先读文件");
    assert_eq!(out[2]["type"], "function_call");
}

#[test]
fn parse_failed() {
    let data = r#"{"type":"response.failed","response":{"error":{"message":"boom"}}}"#;
    let events = parse_stream_event(data);
    assert!(matches!(events[0], Err(ProviderError::Api { .. })));
}

#[test]
fn parse_ignores_meta_events() {
    for data in [
        r#"{"type":"response.created","response":{}}"#,
        r#"{"type":"response.in_progress"}"#,
        r#"{"type":"response.content_part.added"}"#,
    ] {
        let events = parse_stream_event(data);
        assert!(events.is_empty(), "meta 事件应被忽略: {data}");
    }
}
#[test]
fn image_message_vision_on_off() {
    let path = crate::agent::provider::test_support::write_test_png("wem_test_responses.png");
    let msgs = vec![Message {
        role: Role::User,
        content: vec![ContentBlock::Image { path: path.clone() }],
    }];
    // vision=true：input_image（data URL）
    let on = ResponsesClient::convert_messages("sys", &msgs, true);
    assert_eq!(on[1]["content"][0]["type"], "input_image");
    assert!(on[1]["content"][0]["image_url"]
        .as_str().unwrap()
        .starts_with("data:image/png;base64,"));
    // vision=false：降级 input_text
    let off = ResponsesClient::convert_messages("sys", &msgs, false);
    assert_eq!(off[1]["content"][0]["type"], "input_text");
    assert!(off[1]["content"][0]["text"].as_str().unwrap().contains("no vision"));
}

#[test]
fn tool_result_image_split_to_user_message() {
    // 工具结果图片：output 只装文字，图拆相邻 user 消息（function_call_output 塞不进图）
    let path = crate::agent::provider::test_support::write_test_png("wem_test_responses_tool.png");
    let msgs = vec![Message::tool_result_blocks(
        "call_1",
        vec![
            ContentBlock::Text { text: "shot ok".into() },
            ContentBlock::Image { path: path.clone() },
        ],
        false,
    )];
    let out = ResponsesClient::convert_messages("sys", &msgs, true);
    assert_eq!(out[1]["type"], "function_call_output");
    assert_eq!(out[1]["output"].as_str().unwrap(), "shot ok");
    assert_eq!(out[2]["content"][0]["type"], "input_image");
}

#[test]
fn multi_tool_round_images_flush_after_all_outputs() {
    // 同一轮双工具结果，第一个带图：图片 user 消息必须在全部
    // function_call_output 之后（output 要紧跟对应的 function_call）
    let path = crate::agent::provider::test_support::write_test_png("wem_test_resp_multi.png");
    let msgs = vec![Message {
        role: Role::User,
        content: vec![
            ContentBlock::ToolResult {
                tool_use_id: "call_a".into(),
                content: vec![
                    ContentBlock::Text { text: "shot".into() },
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
    let out = ResponsesClient::convert_messages("sys", &msgs, true);
    assert_eq!(out[1]["type"], "function_call_output");
    assert_eq!(out[1]["call_id"], "call_a");
    assert_eq!(out[2]["type"], "function_call_output");
    assert_eq!(out[2]["call_id"], "call_b");
    assert_eq!(out[3]["content"][0]["type"], "input_image");
}
