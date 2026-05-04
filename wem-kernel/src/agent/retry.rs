//! Retry — 通用重试策略
//!
//! 提供指数退避重试，供 Provider 调用和工具执行复用。
//! 调用方通过 `Retryable` trait 声明哪些错误可重试。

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
            max_retries: 3,
            base_delay: Duration::from_secs(1),
            max_delay: Duration::from_secs(30),
        }
    }
}

impl RetryPolicy {
    pub fn new(max_retries: u32) -> Self {
        Self {
            max_retries,
            ..Default::default()
        }
    }

        /// 不可重试的策略（用于跳过重试的场景）

    pub fn none() -> Self {
        Self {
            max_retries: 0,
            ..Default::default()
        }
    }

    fn delay_for_attempt(&self, attempt: u32) -> Duration {
        let exp_ms = self.base_delay.as_millis() as u64 * 2u64.pow(attempt);
        let capped = exp_ms.min(self.max_delay.as_millis() as u64);
        Duration::from_millis(capped)
    }
}

// ─── Retryable trait ──────────────────────────────────────────

pub trait Retryable {
    fn is_retryable(&self) -> bool;
}

// ─── 重试执行 ────────────────────────────────────────────────

/// 带重试的异步操作。首次执行失败后按指数退避重试，直到成功或达到最大重试次数。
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
                sleep(policy.delay_for_attempt(attempt)).await;
            }
        }
    }
    // SAFETY: loop body always returns on last attempt, but compiler needs this
    unreachable!("retry loop must exhaust all attempts and return")
}
