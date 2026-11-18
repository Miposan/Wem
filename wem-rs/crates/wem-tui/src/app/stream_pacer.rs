//! 流式匀速显形——provider 的突发 delta 与「上屏」之间的匀速泵。
//!
//! 为什么需要：模型一次 SSE 可能甩几百字，立即上屏就是阶梯感（啪、啪、
//! 啪地成块跳出）。三家实物（Codex 的 Smooth/CatchUp、jcode 的 StreamBuffer、
//! CodeWhale 的 commit-tick 双档排空）都把「到港」与「显形」解耦。
//!
//! 这里取 jcode 的比例控制器（连续调速，没有模式切换的突跳），加 Codex 的
//! severe 旁路（特大积压一次放光——大段代码块再匀速就成了故意拖时间）：
//! - 基速 180 cps：无积压时是打字机感
//! - 每积压 1 字 +3 cps：显形跟不上到达时自动加速
//! - 上限 960 cps：长输出不被泵拖太久
//! - 单步最多补 50ms 预算：掉帧后突然连画，也不会一次放出半屏
//! - 每帧至少放 1 字（Codex「从不 hold 首字符」）：泵启动那一帧就有反馈

use std::time::Instant;

use crate::app::App;

/// 基速（字符/秒），学 jcode stream_buffer 的常量
const BASE_CPS: f64 = 180.0;
/// 每积压一字符追加的速率
const PER_BACKLOG_CHAR: f64 = 3.0;
/// 速率上限：积压再大也不超过
const MAX_CPS: f64 = 960.0;
/// 单步预算的时间上限：帧间隔的真实值超过它时按它算（掉帧不补大步）
const MAX_STEP_SECS: f64 = 0.05;
/// 特大积压阈值：一次放光（大段输出匀速没有意义）
const SEVERE_BACKLOG: usize = 2000;
/// 放字节拍：两拍之间至少隔这么久。30fps 对打字机效果完全够——更快的节拍
/// 意味着整条消息期间持续全屏重绘（每帧都是一次 ConPTY IPC），按键回显
/// 会被挤在后面，反而更卡
pub const PACE_MIN_INTERVAL: std::time::Duration = std::time::Duration::from_millis(33);

/// 每个会话视图一个（主对话与各子 agent 观察视图各泵各的）
#[derive(Default)]
pub struct StreamPacer {
    /// 已到港、未显形的字符
    inbox: String,
    /// 上次放出时刻（预算按间隔累计；从未放出过则首帧即结算）
    last_release: Option<Instant>,
}

impl StreamPacer {
    pub fn push(&mut self, text: &str) {
        self.inbox.push_str(text);
    }

    pub fn is_empty(&self) -> bool {
        self.inbox.is_empty()
    }

    pub fn clear(&mut self) {
        self.inbox.clear();
        self.last_release = None;
    }

    /// 放光全部（收尾/重建用——定稿时不能再留字符在泵里）
    pub fn take_all(&mut self) -> String {
        self.last_release = None;
        std::mem::take(&mut self.inbox)
    }

    /// 按节奏把本帧应显形的字符附到 out，返回放出字节数。
    /// now 由调用方注入（渲染帧的时钟），便于测试
    pub fn release_into(&mut self, now: Instant, out: &mut String) -> usize {
        if self.inbox.is_empty() {
            return 0;
        }
        // 没到放字节拍：本帧不放（last_release 不动，预算累积到下一拍）
        if let Some(last) = self.last_release
            && now.duration_since(last) < PACE_MIN_INTERVAL
        {
            return 0;
        }
        if self.inbox.chars().count() >= SEVERE_BACKLOG {
            let all = self.take_all();
            let n = all.len();
            out.push_str(&all);
            self.last_release = Some(now);
            return n;
        }
        let last = self.last_release.unwrap_or(now);
        let dt = now.duration_since(last).as_secs_f64().min(MAX_STEP_SECS);
        let backlog = self.inbox.chars().count();
        let cps = (BASE_CPS + PER_BACKLOG_CHAR * backlog as f64).min(MAX_CPS);
        let budget = ((cps * dt).floor() as usize).clamp(1, backlog);
        // 按字符边界切前 budget 个字符（多字节字符不能劈开）
        let cut = self
            .inbox
            .char_indices()
            .nth(budget)
            .map_or(self.inbox.len(), |(idx, _)| idx);
        out.push_str(&self.inbox[..cut]);
        self.inbox.drain(..cut);
        self.last_release = Some(now);
        cut
    }
}

impl App {
    /// 渲染帧开头调：把各视图「已到港未显形」的字符按节奏放进 streaming_text。
    /// 返回是否放出了字符——**只在真的放出时请求重绘**：「还有剩余」就常置
    /// needs_redraw，会让整条消息期间每 16ms 全屏重绘一次（60fps 全是
    /// ConPTY IPC），按键回显被挤在后面，实测体感反而更卡
    pub fn pace_stream(&mut self, now: Instant) -> bool {
        let mut buf = String::new();
        let mut released = false;

        if self.main.chat.stream_pacer.release_into(now, &mut buf) > 0 {
            self.main.chat.streaming_text.push_str(&buf);
            buf.clear();
            released = true;
        }

        for view in self.units.views.values_mut() {
            if view.chat.stream_pacer.release_into(now, &mut buf) > 0 {
                view.chat.streaming_text.push_str(&buf);
                buf.clear();
                released = true;
            }
        }

        if released {
            self.needs_redraw = true;
        }
        released
    }

    /// 任何一个视图的泵里还有没显形的字符（帧调度据此维持到点唤醒，
    /// 不靠 needs_redraw 常置）
    pub fn stream_backlog(&self) -> bool {
        !self.main.chat.stream_pacer.is_empty()
            || self
                .units
                .views
                .values()
                .any(|v| !v.chat.stream_pacer.is_empty())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t0() -> Instant {
        Instant::now()
    }

    /// 基速与比例加速：无积压按 180cps；积压大时逼近 960cps 上限
    #[test]
    fn releases_at_base_rate_and_speeds_up_with_backlog() {
        let now = t0();
        let mut p = StreamPacer::default();

        // 首帧（dt=0）：至少放 1 字（不 hold 首字符）
        p.push("abc");
        let mut out = String::new();
        let n = p.release_into(now, &mut out);
        assert_eq!(n, 1, "首帧至少放 1 字");
        assert_eq!(out, "a");

        // 之后每一拍（≥33ms）：积压 2 字 → 186cps × 0.034 ≈ 6 → 钳到积压 2 字
        let mut out = String::new();
        let n = p.release_into(now + std::time::Duration::from_millis(34), &mut out);
        assert_eq!(n, 2, "剩余 2 字一次放完: {n}");
        assert_eq!(out, "bc");

        // 积压大（300 字）：180 + 3×300 → 钳到 960cps × 0.05s = 48 字
        let mut p = StreamPacer::default();
        p.push(&"x".repeat(300));
        let mut out = String::new();
        p.release_into(now, &mut out); // 预热：确立 last_release（首帧放 1 字）
        let n = p.release_into(now + std::time::Duration::from_millis(50), &mut out);
        assert_eq!(n, 48, "大积压按 960cps 上限放: {n}");
    }

    /// 掉帧不补大步：间隔再长，单步预算也只按 50ms 算
    #[test]
    fn long_gap_does_not_release_a_screenful() {
        let now = t0();
        let mut p = StreamPacer::default();
        p.push(&"x".repeat(900)); // 低于 severe 阈值，走匀速路径
        let mut out = String::new();
        p.release_into(now, &mut out); // 预热：确立 last_release
        let n = p.release_into(now + std::time::Duration::from_secs(3), &mut out);
        assert_eq!(n, 48, "单步至多 960cps × 50ms = 48 字: {n}");
    }

    /// 特大积压一次放光：大段输出匀速没有意义
    #[test]
    fn severe_backlog_releases_everything() {
        let mut p = StreamPacer::default();
        p.push(&"x".repeat(SEVERE_BACKLOG + 1));
        let mut out = String::new();
        let n = p.release_into(t0(), &mut out);
        assert_eq!(n, SEVERE_BACKLOG + 1);
        assert!(p.is_empty());
    }

    /// 多字节字符不被劈开
    #[test]
    fn multibyte_chars_stay_whole() {
        let mut p = StreamPacer::default();
        p.push("中文");
        let mut out = String::new();
        let n = p.release_into(t0(), &mut out);
        assert_eq!(&out, "中");
        assert_eq!(n, 3, "按字节计的返回值是完整汉字");
    }
}
