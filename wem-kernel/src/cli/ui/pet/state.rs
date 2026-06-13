//! 宠物状态系统

use super::sprite::{CatColorMap, PetMood};
use crate::cli::app::AppPhase;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PetActivity {
    Idle,
    BeingPet,
    JustFed,
    Startled,
}

pub struct PetState {
    activity: PetActivity,
    activity_ttl: u32,
    idle_ticks: u32,
    color_map: CatColorMap,
}

impl PetState {
    pub fn new() -> Self {
        Self {
            activity: PetActivity::Idle,
            activity_ttl: 0,
            idle_ticks: 0,
            color_map: CatColorMap::DEFAULT,
        }
    }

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
    }

    pub fn pet(&mut self) {
        self.activity = PetActivity::BeingPet;
        self.activity_ttl = 30;
    }

    pub fn feed(&mut self) {
        self.activity = PetActivity::JustFed;
        self.activity_ttl = 40;
    }

    pub fn startle(&mut self) {
        self.activity = PetActivity::Startled;
        self.activity_ttl = 20;
    }

    pub fn current_mood(&self, phase: &AppPhase) -> PetMood {
        match self.activity {
            PetActivity::BeingPet | PetActivity::JustFed => return PetMood::Happy,
            PetActivity::Startled => return PetMood::Scared,
            PetActivity::Idle => {}
        }
        if *phase == AppPhase::Idle && self.idle_ticks > 150 {
            return PetMood::Sleepy;
        }
        match phase {
            AppPhase::Idle => PetMood::Idle,
            AppPhase::Thinking => PetMood::Curious,
            AppPhase::Streaming => PetMood::Focused,
            AppPhase::ExecutingTools => PetMood::Alert,
            AppPhase::WaitingPermission => PetMood::Curious,
            AppPhase::PickingSession => PetMood::Curious,
        }
    }

    pub fn activity_text(&self) -> Option<&'static str> {
        match self.activity {
            PetActivity::BeingPet => Some(" purr~ "),
            PetActivity::JustFed => Some(" yummy! "),
            PetActivity::Startled => Some(" meow?! "),
            PetActivity::Idle => None,
        }
    }

    pub fn color_map(&self) -> &CatColorMap { &self.color_map }
    pub fn set_color_map(&mut self, cm: CatColorMap) { self.color_map = cm; }
}
