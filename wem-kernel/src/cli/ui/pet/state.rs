//! 宠物状态系统
//!
//! 管理猫咪的情绪、饱食度、互动冷却等。
//! 根据 agent 状态 + 内部状态决定当前情绪和气泡文字。

use super::sprite::{CatColorMap, PetMood};
use crate::cli::app::AppPhase;

/// 宠物当前活动
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PetActivity {
    /// 正常待机
    Idle,
    /// 被撸猫中（持续几 tick 后恢复）
    BeingPet,
    /// 刚被喂食（持续几 tick 后恢复）
    JustFed,
    /// 受惊中
    Startled,
}

/// 宠物状态
pub struct PetState {
    /// 当前活动
    activity: PetActivity,
    /// 活动 tick 倒计时（到 0 恢复 Idle）
    activity_ttl: u32,
    /// 连续空闲 tick 数
    idle_ticks: u32,
    /// 饱食度 0-100
    satiety: u8,
    /// 猫咪颜色主题
    color_map: CatColorMap,
}

impl PetState {
    pub fn new() -> Self {
        Self {
            activity: PetActivity::Idle,
            activity_ttl: 0,
            idle_ticks: 0,
            satiety: 80,
            color_map: CatColorMap::DEFAULT,
        }
    }

    /// 每tick调用，更新内部计时
    pub fn tick(&mut self, phase: &AppPhase) {
        if self.activity_ttl > 0 {
            self.activity_ttl -= 1;
            if self.activity_ttl == 0 {
                self.activity = PetActivity::Idle;
            }
        }

        if *phase == AppPhase::Idle && self.activity == PetActivity::Idle {
            self.idle_ticks = self.idle_ticks.saturating_add(1);
        } else {
            self.idle_ticks = 0;
        }

        // 饱食度缓慢下降
        self.satiety = self.satiety.saturating_sub(0);
    }

    /// 撸猫
    pub fn pet(&mut self) {
        self.activity = PetActivity::BeingPet;
        self.activity_ttl = 30; // ~2.4s
        self.satiety = self.satiety.saturating_add(5).min(100);
    }

    /// 喂食
    pub fn feed(&mut self) {
        self.activity = PetActivity::JustFed;
        self.activity_ttl = 40; // ~3.2s
        self.satiety = self.satiety.saturating_add(30).min(100);
    }

    /// 触发受惊
    pub fn startle(&mut self) {
        self.activity = PetActivity::Startled;
        self.activity_ttl = 20; // ~1.6s
    }

    /// 计算当前情绪
    pub fn current_mood(&self, phase: &AppPhase) -> PetMood {
        // 互动活动优先
        match self.activity {
            PetActivity::BeingPet | PetActivity::JustFed => return PetMood::Happy,
            PetActivity::Startled => return PetMood::Scared,
            PetActivity::Idle => {}
        }

        // 长时间空闲 → 困
        if *phase == AppPhase::Idle && self.idle_ticks > 150 {
            return PetMood::Sleepy;
        }

        // 跟随 agent 状态
        match phase {
            AppPhase::Idle => PetMood::Idle,
            AppPhase::Thinking => PetMood::Curious,
            AppPhase::Streaming => PetMood::Focused,
            AppPhase::ExecutingTools => PetMood::Alert,
            AppPhase::WaitingPermission => PetMood::Curious,
        }
    }

    /// 获取气泡文字
    pub fn bubble_text(&self, phase: &AppPhase, tick: u32) -> Option<String> {
        // 互动活动时的固定气泡
        match self.activity {
            PetActivity::BeingPet => return Some(" purr~ ".into()),
            PetActivity::JustFed => return Some(" yummy! ".into()),
            PetActivity::Startled => return Some(" meow?! ".into()),
            PetActivity::Idle => {}
        }

        // 随机气泡（低概率出现）
        let hash = tick.wrapping_mul(2654435761) >> 16;
        if hash % 60 != 0 {
            return None;
        }

        match phase {
            AppPhase::Idle => {
                if self.idle_ticks > 150 {
                    Some(" zzz... ".into())
                } else {
                    let phrases = [" meow?", " ... ", " grooming... "];
                    Some(phrases[(hash as usize) % phrases.len()].into())
                }
            }
            AppPhase::Thinking => {
                let phrases = [" hmm...", " what's this?", " interesting... "];
                Some(phrases[(hash as usize) % phrases.len()].into())
            }
            AppPhase::Streaming => Some(" reading... ".into()),
            AppPhase::ExecutingTools => Some(" watching... ".into()),
            AppPhase::WaitingPermission => Some(" meow? ".into()),
        }
    }

    pub fn satiety(&self) -> u8 {
        self.satiety
    }

    pub fn color_map(&self) -> &CatColorMap {
        &self.color_map
    }

    pub fn set_color_map(&mut self, cm: CatColorMap) {
        self.color_map = cm;
    }
}
