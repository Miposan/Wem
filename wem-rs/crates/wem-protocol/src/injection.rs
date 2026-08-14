//! ContextFragment — 消息来源标注（对标 Codex `ContextualUserFragment`）
//!
//! 不同来源注入的上下文（IDE 环境 / 权限画像 / token 预算 / 当前时间…）统一实现此 trait，
//! 渲染成 XML 标签自描述的文本块：`<wem_context source="X">body</wem_context>`。
//! 这是「消息注入协议」——客户端构造注入内容、服务端识别标签裁剪，双方共享同一约定。

use std::fmt::Write as _;

/// 一个可注入消息流的上下文来源片段
pub trait ContextFragment {
    fn source(&self) -> &'static str;
    fn body(&self) -> String;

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

/// 轻量来源片段：直接给 source + body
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
