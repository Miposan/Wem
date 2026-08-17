//! AnthropicClient 的测试（块投影 / 图片物化）
//!
//! 从实现文件尾部拆出（规矩：测试独立 _tests.rs，实现文件保持可读性）。

use super::*;
use wem_protocol::message::{ContentBlock, Role};

#[test]
fn image_block_vision_on_off() {
    let path = crate::agent::provider::test_support::write_test_png("wem_test_anthropic.png");
    let msgs = vec![Message {
        role: Role::User,
        content: vec![ContentBlock::Image { path: path.clone() }],
    }];
    // vision=true：image 块（base64 source，media_type 按扩展名推断）
    let on = AnthropicClient::convert_messages(&msgs, true);
    assert_eq!(on[0]["content"][0]["type"], "image");
    assert_eq!(on[0]["content"][0]["source"]["media_type"], "image/png");
    assert!(!on[0]["content"][0]["source"]["data"].as_str().unwrap().is_empty());
    // vision=false：降级 text 块 → 单 text 块简化为字符串
    let off = AnthropicClient::convert_messages(&msgs, false);
    assert!(off[0]["content"].as_str().unwrap().contains("no vision"));
}

#[test]
fn tool_result_sub_blocks_stay_in_same_message() {
    // 工具结果子块：Text 直通 + Image 物化，全部留在同一条 user 消息的
    // tool_result.content 数组里（Anthropic 原生支持，无需拆消息）
    let path = crate::agent::provider::test_support::write_test_png("wem_test_anthropic_tool.png");
    let msgs = vec![Message::tool_result_blocks(
        "t1",
        vec![
            ContentBlock::Text { text: "shot ok".into() },
            ContentBlock::Image { path: path.clone() },
        ],
        false,
    )];
    let out = AnthropicClient::convert_messages(&msgs, true);
    let tr = &out[0]["content"][0];
    assert_eq!(tr["type"], "tool_result");
    assert_eq!(tr["tool_use_id"], "t1");
    assert_eq!(tr["content"][0]["type"], "text");
    assert_eq!(tr["content"][1]["type"], "image");
}
