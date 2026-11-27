//! 用量口径归一 —— 各协议的原始分量 → 协议里的 RequestUsage
//!
//! 字段口径（各 provider 在解析时归一到这里，消费方不按 provider 区分）：
//! - input_tokens：本次请求的完整 prompt token 数——包含命中缓存与写入
//!   缓存的部分（Anthropic 的 usage.input_tokens 不含这两项，解析时相加）
//! - cached_input_tokens：其中命中缓存的部分（input_tokens 的子集）
//! - cache_creation_input_tokens：其中写入缓存的部分（Anthropic 系）

use wem_protocol::RequestUsage;

/// Some compatible proxies return an empty usage object. Treating that as a
/// real zero would replace a valid local context estimate with 0%.
pub fn has_any(usage: &RequestUsage) -> bool {
    usage.input_tokens > 0
        || usage.output_tokens > 0
        || usage.cached_input_tokens > 0
        || usage.cache_creation_input_tokens > 0
}

/// 从 Anthropic 口径的原始分量构造：Anthropic 的 input_tokens 不含命中与
/// 写入缓存的部分，这里归一成「完整 prompt 数」——这是 RequestUsage 的唯一
/// 口径，解析器一律经这里构造，别在外面各自相加
pub fn from_anthropic_parts(
    raw_input_tokens: u32,
    cached_input_tokens: u32,
    cache_creation_input_tokens: u32,
    output_tokens: u32,
) -> RequestUsage {
    RequestUsage {
        input_tokens: raw_input_tokens
            .saturating_add(cached_input_tokens)
            .saturating_add(cache_creation_input_tokens),
        output_tokens,
        cached_input_tokens,
        cache_creation_input_tokens,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Anthropic 的 input 口径不含缓存：归一后 input = 原始 + 命中 + 写入
    #[test]
    fn anthropic_parts_fold_cache_into_input() {
        assert_eq!(
            from_anthropic_parts(10, 1_000, 200, 7),
            RequestUsage {
                input_tokens: 1_210,
                output_tokens: 7,
                cached_input_tokens: 1_000,
                cache_creation_input_tokens: 200,
            }
        );
    }

    /// 空壳 usage（兼容端点偶尔返回）不是「真的用了 0」，不能拿去顶替本地估算
    #[test]
    fn empty_usage_reports_nothing() {
        assert!(!has_any(&RequestUsage {
            input_tokens: 0,
            output_tokens: 0,
            cached_input_tokens: 0,
            cache_creation_input_tokens: 0,
        }));
        assert!(has_any(&from_anthropic_parts(0, 0, 0, 1)));
    }
}
