//! 帧率限制器 —— 对标 CodeWhale `frame_rate_limiter`
//!
//! 120 FPS 上限：`mark_emitted(t)` 后，`clamp_deadline(t')` 将下一次允许绘制的
//! 最早时间推到 `t + MIN_FRAME_INTERVAL`（~8.3ms）。事件循环用此动态缩短 poll
//! 超时，在恰好允许绘制时唤醒。
//!
//! 对标 CodeWhale/codex-rs 同模块，仅裁剪了 low_motion 模式（Wem 暂无需求）。

use std::time::{Duration, Instant};

/// 120 FPS 最小帧间隔（≈8.33ms）
pub const MIN_FRAME_INTERVAL: Duration = Duration::from_nanos(8_333_334);

/// 记录最近一次绘制时刻，将下一次绘制的 deadline 钳制在至少 MIN_FRAME_INTERVAL 之后。
#[derive(Debug, Default)]
pub struct FrameRateLimiter {
    last_emitted_at: Option<Instant>,
}

impl FrameRateLimiter {
    /// 返回 `requested`，若距离上次 emit 不满间隔则钳制到最早允许时刻。
    #[must_use]
    pub fn clamp_deadline(&self, requested: Instant) -> Instant {
        let Some(last_emitted_at) = self.last_emitted_at else {
            return requested;
        };
        let min_allowed = last_emitted_at
            .checked_add(MIN_FRAME_INTERVAL)
            .unwrap_or(last_emitted_at);
        requested.max(min_allowed)
    }

    /// 记录一次绘制发生在 `emitted_at`。
    pub fn mark_emitted(&mut self, emitted_at: Instant) {
        self.last_emitted_at = Some(emitted_at);
    }

    /// 返回距离下一次允许绘制还需等待的时长。`None` 表示现在就可以绘制。
    /// 事件循环用它缩短 poll 超时，避免忙等。
    #[must_use]
    pub fn time_until_next_draw(&self, now: Instant) -> Option<Duration> {
        let clamped = self.clamp_deadline(now);
        if clamped <= now {
            None
        } else {
            Some(clamped - now)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_no_clamp() {
        let t0 = Instant::now();
        let limiter = FrameRateLimiter::default();
        assert_eq!(limiter.clamp_deadline(t0), t0);
        assert!(limiter.time_until_next_draw(t0).is_none());
    }

    #[test]
    fn clamps_to_min_interval() {
        let t0 = Instant::now();
        let mut limiter = FrameRateLimiter::default();
        limiter.mark_emitted(t0);

        let too_soon = t0 + Duration::from_millis(1);
        assert_eq!(limiter.clamp_deadline(too_soon), t0 + MIN_FRAME_INTERVAL);
    }

    #[test]
    fn time_until_next_draw_after_interval_is_none() {
        let t0 = Instant::now();
        let mut limiter = FrameRateLimiter::default();
        limiter.mark_emitted(t0);

        let well_past = t0 + Duration::from_millis(50);
        assert!(limiter.time_until_next_draw(well_past).is_none());
    }
}
