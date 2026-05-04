//! Procedural cat sprite — half-block pixel art
//!
//! Draws a cute cat into a 20×12 pixel buffer using geometric shapes.
//! With half-block rendering: 20 chars wide × 6 lines tall.
//! Animation is fully parameterized.

use super::pixel::{PixelBuffer, Rgb};

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PetMood {
    Happy,
    Curious,
    Focused,
    Alert,
    Scared,
    Sleepy,
    Idle,
}

#[derive(Clone, Copy)]
pub struct CatParams {
    eye_open: f32,
    tail_phase: f32,
    head_tilt: f32,
    ear_alert: f32,
    mouth_open: f32,
    puff: f32,
}

impl Default for CatParams {
    fn default() -> Self {
        Self {
            eye_open: 1.0, tail_phase: 0.0, head_tilt: 0.0,
            ear_alert: 0.3, mouth_open: 0.0, puff: 0.0,
        }
    }
}

pub fn animated_params(mood: PetMood, tick: u32) -> CatParams {
    let base = match mood {
        PetMood::Idle => CatParams { ..Default::default() },
        PetMood::Happy => CatParams {
            eye_open: 0.0, mouth_open: 0.5, ear_alert: 0.4, ..Default::default()
        },
        PetMood::Curious => CatParams {
            head_tilt: 0.4, ear_alert: 0.9, ..Default::default()
        },
        PetMood::Focused => CatParams {
            ear_alert: 0.7, ..Default::default()
        },
        PetMood::Alert => CatParams {
            ear_alert: 1.0, ..Default::default()
        },
        PetMood::Scared => CatParams {
            ear_alert: 0.0, puff: 1.0, mouth_open: 0.8, ..Default::default()
        },
        PetMood::Sleepy => CatParams {
            eye_open: 0.0, ear_alert: 0.1, ..Default::default()
        },
    };

    let t = tick as f32;
    let eye = if mood != PetMood::Sleepy && mood != PetMood::Happy {
        let blink = t % 90.0;
        if blink < 5.0 { 0.0 } else { base.eye_open }
    } else {
        base.eye_open
    };
    let tail = (t * 0.1).sin() * 0.5;

    CatParams { eye_open: eye, tail_phase: tail, ..base }
}

/// Sprite size: 20 wide × 12 tall → 20 chars × 6 half-block lines
pub const SPRITE_W: usize = 20;
pub const SPRITE_H: usize = 12;

pub fn draw_cat(buf: &mut PixelBuffer, p: &CatParams) {
    let cx = 10;
    let hx = cx + (p.head_tilt * 1.5) as i32;
    let hy = 5;
    let body_rx = 5 + p.puff as i32;
    let body_ry = 2 + (p.puff * 0.5) as i32;
    let by = 10;

    // Tail
    let tbx = cx + body_rx - 1;
    let tex = tbx + 2 + (p.tail_phase * 2.0) as i32;
    let tey = by - 4;
    buf.line(tbx, by - 1, tex, tey, Rgb::ORANGE);
    buf.line(tbx, by, tex, tey + 1, Rgb::ORANGE_DARK);

    // Body
    buf.fill_ellipse(cx, by, body_rx, body_ry, Rgb::ORANGE);
    buf.line(cx - 2, by - 1, cx + 2, by - 1, Rgb::ORANGE_DARK);
    buf.fill_ellipse(cx, by - 1, 3, 2, Rgb::ORANGE_LIGHT);

    // Paws
    buf.fill_rect(cx - 4, by + body_ry, 3, 1, Rgb::ORANGE_LIGHT);
    buf.fill_rect(cx + 2, by + body_ry, 3, 1, Rgb::ORANGE_LIGHT);

    // Head
    buf.fill_circle(hx, hy, 4, Rgb::ORANGE);
    buf.line(hx - 1, hy - 4, hx - 1, hy - 2, Rgb::ORANGE_DARK);
    buf.line(hx + 1, hy - 4, hx + 1, hy - 2, Rgb::ORANGE_DARK);

    // Ears
    let ear_h = 2 + p.ear_alert as i32;
    let ear_splay = ((1.0 - p.ear_alert) * 1.5) as i32;
    fill_tri(buf, hx - 3, hy - 3, hx - 4 - ear_splay, hy - 3 - ear_h, hx - 1, hy - 3, Rgb::ORANGE);
    fill_tri(buf, hx - 2, hy - 3, hx - 3 - ear_splay, hy - 2 - ear_h, hx - 1, hy - 3, Rgb::PINK);
    fill_tri(buf, hx + 3, hy - 3, hx + 4 + ear_splay, hy - 3 - ear_h, hx + 1, hy - 3, Rgb::ORANGE);
    fill_tri(buf, hx + 2, hy - 3, hx + 3 + ear_splay, hy - 2 - ear_h, hx + 1, hy - 3, Rgb::PINK);

    // Eyes
    let le = hx - 2;
    let re = hx + 2;
    let ey = hy - 1;

    if p.eye_open > 0.5 {
        // White sclera
        buf.fill_rect(le - 1, ey - 1, 3, 2, Rgb::WHITE);
        buf.fill_rect(re - 1, ey - 1, 3, 2, Rgb::WHITE);
        // Iris + pupil
        buf.set(le, ey, Rgb::BLACK);
        buf.set(re, ey, Rgb::BLACK);
    } else {
        // Closed: horizontal line
        buf.line(le - 1, ey, le + 1, ey, Rgb::BLACK);
        buf.line(re - 1, ey, re + 1, ey, Rgb::BLACK);
    }

    // Nose
    buf.set(hx, hy + 1, Rgb::PINK);

    // Mouth
    if p.mouth_open > 0.5 {
        buf.fill_rect(hx - 1, hy + 2, 3, 1, Rgb::PINK);
    } else {
        buf.line(hx, hy + 2, hx - 1, hy + 3, Rgb::GRAY);
        buf.line(hx, hy + 2, hx + 1, hy + 3, Rgb::GRAY);
    }

    // Whiskers
    buf.line(hx - 4, hy, hx - 8, hy - 1, Rgb::GRAY);
    buf.line(hx - 4, hy + 1, hx - 8, hy + 1, Rgb::GRAY);
    buf.line(hx + 4, hy, hx + 8, hy - 1, Rgb::GRAY);
    buf.line(hx + 4, hy + 1, hx + 8, hy + 1, Rgb::GRAY);
}

fn fill_tri(buf: &mut PixelBuffer, x1: i32, y1: i32, x2: i32, y2: i32, x3: i32, y3: i32, c: Rgb) {
    let min_x = x1.min(x2).min(x3);
    let max_x = x1.max(x2).max(x3);
    let min_y = y1.min(y2).min(y3);
    let max_y = y1.max(y2).max(y3);
    for y in min_y..=max_y {
        for x in min_x..=max_x {
            if pt_in_tri(x, y, x1, y1, x2, y2, x3, y3) {
                buf.set(x, y, c);
            }
        }
    }
}

fn pt_in_tri(px: i32, py: i32, x1: i32, y1: i32, x2: i32, y2: i32, x3: i32, y3: i32) -> bool {
    let d1 = (px - x2) * (y1 - y2) - (x1 - x2) * (py - y2);
    let d2 = (px - x3) * (y2 - y3) - (x2 - x3) * (py - y3);
    let d3 = (px - x1) * (y3 - y1) - (x3 - x1) * (py - y1);
    !((d1 < 0 || d2 < 0 || d3 < 0) && (d1 > 0 || d2 > 0 || d3 > 0))
}
