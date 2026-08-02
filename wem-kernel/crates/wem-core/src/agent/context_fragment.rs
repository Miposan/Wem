//! ContextFragment — 消息来源标注（对标 Codex `ContextualUserFragment`）
//!
//! 不同来源注入的上下文（IDE 环境 / 权限画像 / token 预算 / 当前时间…）统一实现此 trait，
//! 渲染成 XML 标签自描述的文本块：`<wem_context source="X">body</wem_context>`。
//!
//! 【为什么 XML 标签】
//! - **来源可区分**：模型能看到这段上下文"来自哪"（IDE 环境 vs 用户指令），
//!   不会把环境上下文误当用户任务。
//! - **可裁剪**：上下文超限时，能按标签识别并优先裁掉环境类来源、保留用户请求
//!   （对标 Codex `is_contextual_user_message_content` 的 marker 判定）。
//! - **协议无关**：纯文本标签，Anthropic / Responses / Chat 三协议都能传
//!   （Claude Code 的 `<system-reminder>` 是 Anthropic 特有，不通用）。

use std::fmt::Write as _;

/// 一个可注入消息流的上下文来源片段
pub trait ContextFragment {
    /// 来源标识（"ide" / "permissions" / "environment" / ...），进 XML 标签
    fn source(&self) -> &'static str;
    /// 片段正文（来源的具体内容）
    fn body(&self) -> String;

    /// 渲染成 `<wem_context source="X">body</wem_context>` 自描述块
    fn render(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(out, "<wem_context source=\"{}\">", self.source());
        out.push_str(&self.body());
        if !out.ends_with('\n') {
            out.push('\n');
        }
        out.push_str("</wem_context>");
        out
    }
}

/// 轻量来源片段：直接给 source + body，不用定义完整 struct（工具内部一次性用）。
/// 例：`get_context_remaining` 用 `SimpleFragment::new("token_budget", body)` 渲染。
pub struct SimpleFragment {
    source: &'static str,
    body: String,
}

impl SimpleFragment {
    pub fn new(source: &'static str, body: String) -> Self {
        Self { source, body }
    }
}

impl ContextFragment for SimpleFragment {
    fn source(&self) -> &'static str {
        self.source
    }
    fn body(&self) -> String {
        self.body.clone()
    }
}
