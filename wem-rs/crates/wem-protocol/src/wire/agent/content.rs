//! 内容块 — 一条消息里装的东西（出线这一份）
//!
//! 普通文字、思考链、工具调用、工具结果、图片各是一种块，五种变体就是全部，
//! 可以混在同一条消息里。界面就按这五种块渲染。
//!
//! 这是接口形状：内核自己记历史用的是另一份（wem-agent-core 的 vocabulary），由
//! daemon 逐块翻过去（两份定义各自独立，加一种块两边都会编译不过）。字段名与
//! 序列化形状（serde 标签式，tag = "type"，snake_case）与今天一致：
//! {"type":"tool_use","id":"...","name":"...","input":{...}}。

use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// 消息内容块（文本 / 思考 / 工具调用 / 工具结果 / 图片）
///
/// Thinking 只出现在 Assistant 消息里，且必须随块原样回传，否则下一轮报错。
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ContentBlock {
    Text {
        text: String,
    },
    Thinking {
        text: String,
        /// Anthropic 系端点的思考签名：收到时随流捕获、原样落盘，回传时随块
        /// 带回；其他协议恒 None
        #[serde(default, skip_serializing_if = "Option::is_none")]
        signature: Option<String>,
    },
    ToolUse {
        id: String,
        name: String,
        input: serde_json::Value,
    },
    ToolResult {
        tool_use_id: String,
        /// 结果块列表。合法子块只有 Text 与 Image，与 Anthropic tool_result.content 同构
        content: Vec<ContentBlock>,
        #[serde(default)]
        is_error: bool,
        /// 完整结果已落盘时的结构化引用；投影给模型时转成一句可读文本
        #[serde(default, skip_serializing_if = "Option::is_none")]
        artifact: Option<ToolArtifactRef>,
    },
    /// 图片输入（只存路径；界面自己读文件）
    Image {
        path: String,
    },
}

/// 工具结果落盘后的稳定引用。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ToolArtifactRef {
    pub path: String,
    #[ts(type = "number")]
    pub original_bytes: u64,
}

impl ToolArtifactRef {
    /// 喂给模型的那一句引用文案。接口对象和内部对象各有自己的块类型，
    /// 但这句话必须两边一字不差——它是模型看到的全文位置。
    pub fn model_reference(&self) -> String {
        format!(
            "[full output saved to: {} ({} bytes)]",
            self.path, self.original_bytes
        )
    }
}

impl ContentBlock {
    /// 图片扩展名到 MIME 类型；非图片扩展名返回 None。
    ///
    /// 只列三家协议通吃的格式（Anthropic 仅 png/jpeg/gif/webp，bmp 会被 400）。
    /// 判断「文件是不是图片」与投影时取 MIME 共用这一处。
    pub fn image_media_type(path: &str) -> Option<&'static str> {
        let ext = path.rsplit('.').next()?.to_ascii_lowercase();
        match ext.as_str() {
            "png" => Some("image/png"),
            "jpg" | "jpeg" => Some("image/jpeg"),
            "gif" => Some("image/gif"),
            "webp" => Some("image/webp"),
            _ => None,
        }
    }
}
