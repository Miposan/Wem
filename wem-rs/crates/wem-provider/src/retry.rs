//! Retry — 通用重试策略
//!
//! 提供指数退避重试，供 Provider 调用和工具执行复用。
//! 调用方通过 Retryable trait 声明哪些错误可重试。

use std::time::Duration;

use tokio::time::sleep;

// ─── 重试策略配置 ──────────────────────────────────────────────

#[derive(Debug, Clone)]
pub struct RetryPolicy {
    /// 最大重试次数（不含首次调用）
    pub max_retries: u32,
    /// 首次重试的基础延迟
    pub base_delay: Duration,
    /// 最大延迟上限
    pub max_delay: Duration,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            // 过载通常持续几十秒：3 次约 7 秒扛不住，会冒成用户可见的失败。
            // 5 次最坏约 31 秒（1+2+4+8+16），仍在一次可接受的等待内；
            // 服务端给了 Retry-After 就以建议为准（钳到 max_delay）
            max_retries: 5,
            base_delay: Duration::from_secs(1),
            max_delay: Duration::from_secs(30),
        }
    }
}

impl RetryPolicy {
    fn delay_for_attempt(&self, attempt: u32) -> Duration {
        let exp_ms = self.base_delay.as_millis() as u64 * 2u64.pow(attempt);
        let capped = exp_ms.min(self.max_delay.as_millis() as u64);
        Duration::from_millis(capped)
    }

    /// 第 attempt 次重试的等待（指数退避 + ±20% 抖动）。retry() 与 loop 层
    /// 的流内重试共用同一退避口径——后者在 agent 侧，所以这个口子是对外的
    pub fn backoff(&self, attempt: u32) -> Duration {
        jitter(self.delay_for_attempt(attempt))
    }
}

// ─── Retryable trait ──────────────────────────────────────────

pub trait Retryable {
    fn is_retryable(&self) -> bool;

    /// 服务端建议的等待时长（如 429 的 retry-after）；无建议时 None
    fn retry_after(&self) -> Option<Duration> {
        None
    }
}

// ─── 重试执行 ────────────────────────────────────────────────

/// 带重试的异步操作。首次执行失败后按指数退避重试，直到成功或达到最大重试次数。
/// 等待时长：服务端有 retry_after 建议则采用（钳到上限），否则指数退避；
/// 两者都加 ±20% 抖动——防多会话同时重试的尖峰。
pub async fn retry<F, Fut, T, E>(policy: &RetryPolicy, f: F) -> Result<T, E>
where
    F: Fn() -> Fut,
    Fut: std::future::Future<Output = Result<T, E>>,
    E: Retryable + std::fmt::Debug,
{
    for attempt in 0..=policy.max_retries {
        match f().await {
            Ok(v) => return Ok(v),
            Err(e) => {
                if !e.is_retryable() || attempt == policy.max_retries {
                    return Err(e);
                }
                tracing::warn!(attempt, error = ?e, "Retryable error, backing off...");
                let wait = e
                    .retry_after()
                    .map(|d| d.min(policy.max_delay))
                    .unwrap_or_else(|| policy.delay_for_attempt(attempt));
                sleep(jitter(wait)).await;
            }
        }
    }
    // SAFETY: loop body always returns on last attempt, but compiler needs this
    unreachable!("retry loop must exhaust all attempts and return")
}

/// ±20% 抖动（种子取纳秒时钟低位——无需引入随机数依赖）
fn jitter(d: Duration) -> Duration {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    let pct = 80 + (nanos % 41) as u64; // 80..=120
    d * pct as u32 / 100
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 抖动落在 ±20% 区间内（多次取样）
    #[test]
    fn jitter_within_bounds() {
        let base = Duration::from_millis(1000);
        for _ in 0..50 {
            let j = jitter(base);
            assert!(j >= Duration::from_millis(800), "过小: {j:?}");
            assert!(j <= Duration::from_millis(1200), "过大: {j:?}");
        }
    }

    /// 退避序列翻倍、到上限封顶：1、2、4、8、16、30（第六次钳到上限）。
    /// 这条序列就是过载时用户要等的时长，改它等于改等待体验
    #[test]
    fn backoff_doubles_and_caps() {
        let policy = RetryPolicy::default();
        let secs = |attempt: u32| policy.delay_for_attempt(attempt).as_secs();
        assert_eq!(
            [secs(0), secs(1), secs(2), secs(3), secs(4), secs(5)],
            [1, 2, 4, 8, 16, 30]
        );
        assert_eq!(policy.max_retries, 5, "五次重试最坏约 31 秒");
    }
}
