//! 内容块 — 一条消息里装的东西
//!
//! 普通文字、思考链、工具调用、工具结果、图片各是一种块，五种变体就是全部，
//! 可以混在同一条消息里。块的形状在这里定死：契约层把它当线上形状，内核把
//! 它当历史形状，provider 投影成各家 wire 的写法。
//!
//! ## 工具配对铁律
//!
//! AI 与工具的配合在数据上是一问一答，靠 id 配对：
//!
//! ```text
//! Assistant 消息: [ToolUse(id="abc", name="read_file", 参数)]
//! User      消息: [ToolResult(tool_use_id="abc", content=[Text("文件内容...")])]
//! ```
//!
//! - ToolUse.id 与 ToolResult.tool_use_id 必须一一对应，不可拆散——改写历史的路径（如压缩）删旧消息时必须整对保留或整对删除，
//!   孤儿 tool_result 会导致 Anthropic/DeepSeek 端点 400
//! - 同一轮的多个 tool_result 必须合并在一条 User 消息里，且与 tool_use 同序（Anthropic 协议严格要求，乱序也是 400）
//! - ToolResult 挂在 User 角色上：工具结果以「用户」身份喂回模型，
//!   这是 Anthropic Messages 接口的规矩
//!
//! ## 思考链回传规矩（deepseek 官方文档，2026-08）
//!
//! 模型在回答前的思考过程落在 ContentBlock::Thinking，随 assistant 消息进历史。
//! 三种 wire 协议对「旧思考要不要发回模型」规矩不同，convert 层负责投影：
//!
//! - Chat：带工具调用的 assistant 轮次，思考必须以 reasoning_content 字段
//!   回传，不发回直接 400（deepseek 官方明说；glm 同规矩）。
//!   无工具轮次的思考回传会被忽略，统一全量回传最简单。
//!   reasoning_content 是 deepseek/glm/kimi/qwen3 一致的事实标准，内建在
//!   ChatClient（CHAT_THINKING_FIELD），非配置项
//! - Responses：转成扁平 {type:"reasoning", content:[{type:"reasoning_text"}]}
//!   item 明文回传（deepseek 支持；Codex 每轮都这么做，让模型延续上一轮思考）
//! - Anthropic：thinking 块回传带原始 signature 签名。签名在流里随
//!   signature_delta 捕获、随消息落盘，回传时原样带回；没有签名的块默认转成
//!   普通文本块（真 Anthropic 拒收无签名 thinking 块，转文本内容不丢）；端点
//!   在配置里标了 allow_empty_signature 的按空签名形态保留（对齐 Pi）
//!
//! ## 多模态规矩
//!
//! 图片输入是 ContentBlock::Image，只存路径不存数据（DB/事件流轻、资产文件化、
//! 可追溯）。媒体类型从扩展名推断（image_media_type），读取和 base64 编码
//! 延迟到 provider 投影时（client 层）才做。三种 wire 协议的投影：
//!
//! - Chat：content 数组加 image_url 块（data: URL 内嵌 base64）
//! - Responses：input_image 块；工具结果里的图片走不通（function_call_output
//!   的 output 是纯字符串），投影时拆成相邻的 user 消息发
//! - Anthropic：image 块（base64 source）；工具结果图片直接放 tool_result 的
//!   content 数组（wire 直通，本模型的形状即 Anthropic 的形状）
//!
//! ToolResult.content 是块数组（与 Anthropic 一致），合法子块只有 Text 和 Image
//! ——压缩路径丢弃图片时只删 Image 子块，铁律照守。
//!
//! ## 序列化
//!
//! serde 标签式（tag = "type"，snake_case），如
//! {"type":"tool_use","id":"...","name":"...","input":{...}}——
//! 与 Anthropic API 的内容块格式一致，wire 层无需再转换。

use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// 消息内容块（文本 / 思考 / 工具调用 / 工具结果 / 图片）
///
/// Thinking 只出现在 Assistant 消息里（模型回答前的思考链），
/// 回传规矩见文件头「思考链回传规矩」；Image 的投影规矩见文件头「多模态规矩」。
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ContentBlock {
    Text {
        text: String,
    },
    Thinking {
        text: String,
        /// Anthropic 系端点的思考签名：收到时随流捕获、原样落盘，回传时随块
        /// 带回（见文件头「思考链回传规矩」）；其他协议恒 None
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
        /// 结果块列表（合法子块：Text / Image，与 Anthropic tool_result.content 同构）
        content: Vec<ContentBlock>,
        #[serde(default)]
        is_error: bool,
        /// 完整结果已落盘时的结构化引用；provider 投影时转成模型可读文本。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        artifact: Option<ToolArtifactRef>,
    },
    /// 图片输入（只存路径；投影时读文件转 base64，媒体类型按扩展名推断）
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
    pub fn model_reference(&self) -> String {
        format!(
            "[full output saved to: {} ({} bytes)]",
            self.path, self.original_bytes
        )
    }
}

impl ContentBlock {
    /// 图片扩展名 → MIME 类型；非图片扩展名返回 None。
    /// 判断「文件是不是图片」（read_file 等）与投影时取 MIME 共用这一处。
    /// 只列三家协议通吃的格式（Anthropic 仅 png/jpeg/gif/webp，bmp 会被 400）。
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

#[cfg(test)]
mod tests {
    use super::ContentBlock;

    #[test]
    fn image_media_type_cases() {
        assert_eq!(
            ContentBlock::image_media_type("a/b/c.PNG"),
            Some("image/png")
        ); // 大写
        assert_eq!(
            ContentBlock::image_media_type("photo.Jpg"),
            Some("image/jpeg")
        );
        assert_eq!(
            ContentBlock::image_media_type("anim.webp"),
            Some("image/webp")
        );
        assert_eq!(ContentBlock::image_media_type("doc.pdf"), None);
        assert_eq!(ContentBlock::image_media_type("noext"), None);
        // bmp 不在协议通吃清单（Anthropic 400），明确不识别
        assert_eq!(ContentBlock::image_media_type("old.bmp"), None);
    }
}
