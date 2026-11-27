//! 消息模型 — 对话消息的统一表示
//!
//! 整个文件夹的地基：内核、daemon、TUI、Web 前端都用这几个类型描述「一条消息」。
//!
//! ## 结构
//!
//! 一条消息（Message）= 发送者 + 语义类别 + 内容块 + 时间戳。
//! 普通文字、思考链、工具调用、工具结果、图片各是一种块，可以混在同一条消息里；
//! 清空、回退和运行结束是历史索引操作，不属于 Message。
//!
//! ## 构造纪律
//!
//! 种类决定内容块的合法形状：用户消息装正文与图片，助手消息装思考、正文与
//! 工具调用，工具结果消息装结果块（至少一条），其余种类只有正文。这条约束
//! 由唯一构造入口（impl Message 的各构造函数）守着，字段不开放；改写历史
//! （截断正文、丢过程块、修工具配对）走 content_mut，它不改种类。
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

fn now_unix_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .min(i64::MAX as u128) as i64
}

/// 消息角色
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, TS)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    System,
    User,
    Assistant,
}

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

/// 消息发出者。
///
/// 标准发送者使用稳定短名；来源、工具、子 Agent 和插件使用带命名空间的
/// 自定义 id，例如 source:shell、tool:mcp/github、agent:sub-123。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(transparent)]
pub struct MessageSender(String);

impl MessageSender {
    pub const USER: &'static str = "user";
    pub const ASSISTANT: &'static str = "assistant";
    pub const SYSTEM: &'static str = "system";
    pub const ENVIRONMENT: &'static str = "environment";
    pub const HOOK: &'static str = "hook";
    pub const TOOL: &'static str = "tool";

    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn source(id: impl AsRef<str>) -> Self {
        Self(format!("source:{}", id.as_ref()))
    }

    pub fn tool(id: impl AsRef<str>) -> Self {
        Self(format!("tool:{}", id.as_ref()))
    }

    pub fn agent(id: impl AsRef<str>) -> Self {
        Self(format!("agent:{}", id.as_ref()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for MessageSender {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<&str> for MessageSender {
    fn from(value: &str) -> Self {
        Self::new(value)
    }
}

impl From<String> for MessageSender {
    fn from(value: String) -> Self {
        Self::new(value)
    }
}

/// 一条内容消息的类别。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum MessageKind {
    User,
    Assistant,
    ToolResult,
    Environment,
    Hook,
    Compact,
    SubAgent,
    Notice,
}

impl MessageKind {
    /// 是否属于用户可见的对话历史（控制记录和现场注入不算）。
    pub fn is_history_visible(self) -> bool {
        matches!(
            self,
            Self::User | Self::Assistant | Self::ToolResult | Self::SubAgent | Self::Notice
        )
    }

    /// 该种类能不能装这个内容块。构造纪律只有这一份：Message::build 照它核，
    /// 文本类种类至少有正文这一条由各自的构造入口保证（参数就是正文）
    fn accepts(self, block: &ContentBlock) -> bool {
        match self {
            // 用户消息：正文 + 附件图片
            Self::User => matches!(
                block,
                ContentBlock::Text { .. } | ContentBlock::Image { .. }
            ),
            // 助手消息：思考链 + 正文 + 工具调用
            Self::Assistant => matches!(
                block,
                ContentBlock::Text { .. }
                    | ContentBlock::Thinking { .. }
                    | ContentBlock::ToolUse { .. }
            ),
            // 工具结果：一条消息装的就是结果块本身
            Self::ToolResult => matches!(block, ContentBlock::ToolResult { .. }),
            // 注入类与系统提示：只有正文（模型据此区分「谁在说」靠 sender）
            Self::Environment | Self::Hook | Self::Compact | Self::SubAgent | Self::Notice => {
                matches!(block, ContentBlock::Text { .. })
            }
        }
    }
}

impl std::fmt::Display for MessageKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::User => "user",
            Self::Assistant => "assistant",
            Self::ToolResult => "tool_result",
            Self::Environment => "environment",
            Self::Hook => "hook",
            Self::Compact => "compact",
            Self::SubAgent => "sub_agent",
            Self::Notice => "notice",
        })
    }
}

/// 一条 Agent 信息。盘上和消息窗口都只使用这个结构。
// 字段私有：种类与内容块能不能搭配，由下面各构造函数说了算（见文件头
// 「构造纪律」）；反序列化不设防——历史数据按当时写下的样子还原
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct Message {
    /// 谁发出了这条消息。该字段开放，供来源、工具和插件扩展。
    sender: MessageSender,
    /// 消息在上下文中的语义类别。该字段封闭，驱动 Provider 投影和历史重放。
    kind: MessageKind,
    content: Vec<ContentBlock>,
    /// UTC Unix 毫秒。用于排序、时间范围筛选和索引；展示层负责转本地时间。
    #[ts(type = "number")]
    created_at_ms: i64,
}

/// 上下文里的元素：角色 + 内容块。发给模型的那一份，来源已剥。
/// 跟 Message 是两个结构体——投影是它们之间的翻译
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
pub struct ProviderMessage {
    pub role: Role,
    pub content: Vec<ContentBlock>,
}

impl Message {
    // ─── 构造 ─────────────────────────────────────────────
    //
    // 每个种类一个入口，种类与内容形状在入口处配好。发送者在构造时定下：
    // 单一声部的种类（用户 / 助手 / 工具 / 环境 / hook）不暴露它，带来源的
    // 种类（notice / sub_agent / compact）与块式入口按参数收。

    /// 用户输入的正文
    pub fn user(text: impl Into<String>) -> Self {
        Self::build(
            MessageSender::new(MessageSender::USER),
            MessageKind::User,
            vec![ContentBlock::Text { text: text.into() }],
        )
    }

    /// 用户消息的块式形态（正文 + 附件图片）。发送者是来源：排队输入回到
    /// 历史时挂 agent:<id>，客户端与内核按它区分谁说的
    pub fn user_blocks(sender: impl Into<MessageSender>, blocks: Vec<ContentBlock>) -> Self {
        Self::build(sender, MessageKind::User, blocks)
    }

    /// 助手回复的正文
    pub fn assistant(text: impl Into<String>) -> Self {
        Self::build(
            MessageSender::new(MessageSender::ASSISTANT),
            MessageKind::Assistant,
            vec![ContentBlock::Text { text: text.into() }],
        )
    }

    /// 助手消息的块式形态（思考 + 正文 + 工具调用）
    pub fn assistant_blocks(sender: impl Into<MessageSender>, blocks: Vec<ContentBlock>) -> Self {
        Self::build(sender, MessageKind::Assistant, blocks)
    }

    /// 纯文字工具结果（常见路径的便捷构造，内部包成 Text 子块）
    pub fn tool_result(
        tool_use_id: impl Into<String>,
        content: impl Into<String>,
        is_error: bool,
    ) -> Self {
        Self::tool_results(
            MessageSender::new(MessageSender::TOOL),
            vec![ContentBlock::ToolResult {
                tool_use_id: tool_use_id.into(),
                content: vec![ContentBlock::Text {
                    text: content.into(),
                }],
                is_error,
                artifact: None,
            }],
        )
    }

    /// 一条工具结果消息装多个结果块：一步的全部结果合并在一条里（并行批次
    /// 必须同序）、带图片、带 artifact 的都走这里，块由调用方拼
    pub fn tool_results(sender: impl Into<MessageSender>, blocks: Vec<ContentBlock>) -> Self {
        Self::build(sender, MessageKind::ToolResult, blocks)
    }

    /// 环境注入（工作目录、时间这类现场变化）
    pub fn environment(text: impl Into<String>) -> Self {
        Self::build(
            MessageSender::new(MessageSender::ENVIRONMENT),
            MessageKind::Environment,
            vec![ContentBlock::Text { text: text.into() }],
        )
    }

    /// hook 注入（生命周期钩子的附加说明）
    pub fn hook(text: impl Into<String>) -> Self {
        Self::build(
            MessageSender::new(MessageSender::HOOK),
            MessageKind::Hook,
            vec![ContentBlock::Text { text: text.into() }],
        )
    }

    /// 压缩摘要（折叠历史的替身）。发送者随来源：内存里的检查点挂 user
    /// （与折叠前的形态一致），账本重放与测试里也有 system 形态
    pub fn compact(sender: impl Into<MessageSender>, text: impl Into<String>) -> Self {
        Self::build(
            sender,
            MessageKind::Compact,
            vec![ContentBlock::Text { text: text.into() }],
        )
    }

    /// 子 agent 交回启动者的汇报（发送者是那个子 agent 的 id）
    pub fn sub_agent(sender: impl Into<MessageSender>, text: impl Into<String>) -> Self {
        Self::build(
            sender,
            MessageKind::SubAgent,
            vec![ContentBlock::Text { text: text.into() }],
        )
    }

    /// 系统提示、任务通知、机器催促（发送者即来源标记：system / timer /
    /// task:<id> / runtime-nudge…）
    pub fn notice(sender: impl Into<MessageSender>, text: impl Into<String>) -> Self {
        Self::build(
            sender,
            MessageKind::Notice,
            vec![ContentBlock::Text { text: text.into() }],
        )
    }

    /// 唯一内核：四个字段在这里凑齐，顺手核对种类与内容块的搭配。
    /// 不合法是调用方的 bug，debug 构建（含全部测试）当场停下，线上不为它
    /// 付运行期分支。工具结果不许空：空的结果块列表在线上就是个孤儿结果
    fn build(
        sender: impl Into<MessageSender>,
        kind: MessageKind,
        content: Vec<ContentBlock>,
    ) -> Self {
        debug_assert!(
            content.iter().all(|block| kind.accepts(block))
                && (kind != MessageKind::ToolResult || !content.is_empty()),
            "{kind} 不接受这些内容块: {content:?}"
        );
        Self {
            sender: sender.into(),
            kind,
            content,
            created_at_ms: now_unix_ms(),
        }
    }

    // ─── 读 ───────────────────────────────────────────────

    pub fn sender(&self) -> &MessageSender {
        &self.sender
    }

    pub fn kind(&self) -> MessageKind {
        self.kind
    }

    pub fn content(&self) -> &[ContentBlock] {
        &self.content
    }

    /// 改写块内容：丢弃过程块、截断正文、修工具调用与结果的配对都在这上面
    /// 做（历史重写不改种类，也不该把块换成该种类不接受的类型）
    pub fn content_mut(&mut self) -> &mut Vec<ContentBlock> {
        &mut self.content
    }

    pub fn created_at_ms(&self) -> i64 {
        self.created_at_ms
    }

    /// 按原始时刻落库（重放、导入、构造历史用）：构造入口只给「现在」，
    /// 时间不参与种类与内容的纪律，所以只开放这一个字段
    pub fn with_created_at_ms(mut self, created_at_ms: i64) -> Self {
        self.created_at_ms = created_at_ms;
        self
    }

    pub fn text_content(&self) -> Option<&str> {
        self.content.iter().find_map(|b| match b {
            ContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        })
    }
}

impl ProviderMessage {
    pub fn user(text: impl Into<String>) -> Self {
        Self {
            role: Role::User,
            content: vec![ContentBlock::Text { text: text.into() }],
        }
    }

    pub fn assistant(text: impl Into<String>) -> Self {
        Self {
            role: Role::Assistant,
            content: vec![ContentBlock::Text { text: text.into() }],
        }
    }

    /// 纯文字工具结果（测试与手工构造用；生产路径的这条由投影产生）
    pub fn tool_result(
        tool_use_id: impl Into<String>,
        content: impl Into<String>,
        is_error: bool,
    ) -> Self {
        Self::tool_result_blocks(
            tool_use_id.into(),
            vec![ContentBlock::Text {
                text: content.into(),
            }],
            is_error,
        )
    }

    /// 块式工具结果（含图片时用；合法子块 Text / Image）
    pub fn tool_result_blocks(
        tool_use_id: impl Into<String>,
        content: Vec<ContentBlock>,
        is_error: bool,
    ) -> Self {
        let tool_use_id = tool_use_id.into();
        Self {
            role: Role::User,
            content: vec![ContentBlock::ToolResult {
                tool_use_id,
                content,
                is_error,
                artifact: None,
            }],
        }
    }

    pub fn text_content(&self) -> Option<&str> {
        self.content.iter().find_map(|b| match b {
            ContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{ContentBlock, Message, MessageKind, MessageSender};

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

    #[test]
    fn message_keeps_custom_sender_kind_and_timestamp() {
        let message = Message::notice(MessageSender::source("shell"), "command finished")
            .with_created_at_ms(1234);

        let encoded = serde_json::to_string(&message).unwrap();
        let decoded: Message = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded.sender().as_str(), "source:shell");
        assert_eq!(decoded.kind(), MessageKind::Notice);
        assert_eq!(decoded.created_at_ms(), 1234);
    }

    /// 序列化形状是跨进程与 TS 的约定：四个字段平铺，一个不多一个不少
    #[test]
    fn message_serializes_as_a_flat_record() {
        let encoded = serde_json::to_value(Message::user("hi").with_created_at_ms(7)).unwrap();
        assert_eq!(
            encoded,
            serde_json::json!({
                "sender": "user",
                "kind": "user",
                "content": [{ "type": "text", "text": "hi" }],
                "created_at_ms": 7,
            })
        );
    }

    /// 种类与内容块的搭配在构造入口就把关：错配在 debug 构建里当场停下
    #[test]
    #[should_panic(expected = "不接受这些内容块")]
    fn tool_result_rejects_a_bare_text_block() {
        let _ = Message::tool_results(
            MessageSender::new(MessageSender::TOOL),
            vec![ContentBlock::Text { text: "x".into() }],
        );
    }
}
