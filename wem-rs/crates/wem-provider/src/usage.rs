//! 用量 —— 服务商对一次请求的回报，各协议的原始分量归一到这一处
//!
//! 这份形状属于 provider：由「供应商报什么字段」决定，不是接口层、内核、provider
//! 三边共用的语言（那种原子住 wem-primitives）。线上那份是接口层自己的对象，由接入方
//! 投影；provider 不依赖接口层的用量类型，供应商加一个字段时只有投影需要跟着
//! 决定线上要不要。
//!
//! 字段口径（各 provider 在解析时归一到这里，消费方不按 provider 区分）：
//! - input_tokens：本次请求的完整 prompt token 数——包含命中缓存与写入
//!   缓存的部分（Anthropic 的 usage.input_tokens 不含这两项，解析时相加）
//! - cached_input_tokens：其中命中缓存的部分（input_tokens 的子集）
//! - cache_creation_input_tokens：其中写入缓存的部分（Anthropic 系）

use serde::{Deserialize, Serialize};

/// 服务商对一次模型调用的回报（单次上报）：这次调用的输入输出，以及输入里命中
/// 和新建缓存的部分。各协议的原始分量在这里归一成这个口径（input 含命中与写入
/// 缓存）。与内核那份采样历史（wem_agent 的 UsageSamples）区分：这里只描述一次调用
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct Usage {
    pub input_tokens: u32,
    pub output_tokens: u32,
    pub cached_input_tokens: u32,
    pub cache_creation_input_tokens: u32,
}

/// Some compatible proxies return an empty usage object. Treating that as a
/// real zero would replace a valid local context estimate with 0%.
pub fn has_any(usage: &Usage) -> bool {
    usage.input_tokens > 0
        || usage.output_tokens > 0
        || usage.cached_input_tokens > 0
        || usage.cache_creation_input_tokens > 0
}

/// 从 Anthropic 口径的原始分量构造：Anthropic 的 input_tokens 不含命中与
/// 写入缓存的部分，这里归一成「完整 prompt 数」——这是 Usage 的唯一
/// 口径，解析器一律经这里构造，别在外面各自相加
pub fn from_anthropic_parts(
    raw_input_tokens: u32,
    cached_input_tokens: u32,
    cache_creation_input_tokens: u32,
    output_tokens: u32,
) -> Usage {
    Usage {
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
            Usage {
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
        assert!(!has_any(&Usage {
            input_tokens: 0,
            output_tokens: 0,
            cached_input_tokens: 0,
            cache_creation_input_tokens: 0,
        }));
        assert!(has_any(&from_anthropic_parts(0, 0, 0, 1)));
    }
}
