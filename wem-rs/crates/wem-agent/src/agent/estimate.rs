//! token 粗估。上下文计量和工具面裁剪都按这一份算法算：两份实现一旦漂移，
//! 裁剪算得下、组装却超预算

use crate::agent::provider::ToolDef;

/// 单个工具的声明估算：工具名、说明和 JSON schema 都会进入请求，按完整声明
/// 编码后估
pub(crate) fn estimate_tool(tool: &ToolDef) -> u32 {
    let encoded = serde_json::to_string(tool).unwrap_or_default();
    estimate_text_tokens(&encoded)
}

/// 工具列表的声明估算：逐个求和
pub(crate) fn estimate_tools(tools: &[ToolDef]) -> u32 {
    tools.iter().map(estimate_tool).sum()
}

/// ASCII 正文的字符/token（约 4 字节/token）
const ASCII_CHARS_PER_TOKEN: f32 = 4.0;

/// 粗估文本 token：ASCII 约 4 字节/token，非 ASCII（CJK 等）约 1 字/token。
///
/// 单遍同时统计两类字符——这函数每个 step 对整份上下文的所有文本调用一次。
///
/// 非 ASCII 取「1 字 1 token」是偏保守的一侧：中文分词器实测约 0.7–1
/// token/字，而两侧出错的代价不对等——低估会让上下文悄悄超出预算被服务端
/// 拒（400），高估只是提前压缩。此前这一支写的是字节数除以 1.5（注释却写
/// 1.5 字符/token）：一个汉字 3 字节估成 2 token，中文为主的会话里把上下文
/// 夸大了 2 倍以上，默认压缩线被误触，白跑一次全量历史摘要
pub(crate) fn estimate_text_tokens(text: &str) -> u32 {
    if text.is_empty() {
        return 0;
    }
    let mut ascii_bytes = 0u32;
    let mut wide_chars = 0u32;
    for c in text.chars() {
        if c.is_ascii() {
            ascii_bytes += 1;
        } else {
            wide_chars += 1;
        }
    }
    (ascii_bytes as f32 / ASCII_CHARS_PER_TOKEN + wide_chars as f32) as u32
}

/// estimate_text_tokens 的反向换算：这么多 token 按 ASCII 正文折成多少字符。
/// 按窗口比例定的字符阈值都走这一侧——工具结果以代码、日志为主；同一阈值遇到
/// 纯中文正文时 token 占用到 4 倍（窗口的 5% 在中文里是 20%），仍在单轮之内
pub(crate) fn tokens_to_chars(tokens: u32) -> usize {
    (tokens as f32 * ASCII_CHARS_PER_TOKEN) as usize
}
