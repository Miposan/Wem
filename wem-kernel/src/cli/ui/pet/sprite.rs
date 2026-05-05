//! Cat sprite system — ColorMap + procedural/PNG sprites
//!
//! Color tag system (inspired by rebels-in-the-sky):
//! - Pure Red    (255,0,0)   → primary   (main fur color)
//! - Pure Green  (0,255,0)   → secondary (lighter fur, belly)
//! - Pure Blue   (0,0,255)   → accent    (nose, inner ear)
//! - Pure Cyan   (0,255,255) → shadow    (dark variant of primary)
//!
//! All other colors are preserved as-is (whites, blacks, grays).
//! At runtime, CatColorMap replaces tag pixels with themed colors.

use image::Rgba;
use super::pixel::{PixelBuffer, Rgb};

// ─── Sprite dimensions ────────────────────────────────────

/// Sprite size: 20 wide × 12 tall → 20 chars × 6 half-block lines
pub const SPRITE_W: usize = 20;
pub const SPRITE_H: usize = 12;

// ─── Tag colors (placeholder values for ColorMap) ──────────

pub mod tag {
    use super::Rgb;
    pub const PRIMARY: Rgb   = Rgb(255, 0, 0);
    pub const SECONDARY: Rgb = Rgb(0, 255, 0);
    pub const ACCENT: Rgb    = Rgb(0, 0, 255);
    pub const SHADOW: Rgb    = Rgb(0, 255, 255);
}

// ─── CatColorMap ───────────────────────────────────────────

/// 3-color palette for runtime color tag replacement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CatColorMap {
    pub primary: Rgb,
    pub secondary: Rgb,
    pub accent: Rgb,
}

impl CatColorMap {
    pub const ORANGE: CatColorMap = CatColorMap {
        primary: Rgb(230, 150, 50),
        secondary: Rgb(248, 205, 130),
        accent: Rgb(240, 150, 150),
    };
    pub const BLACK: CatColorMap = CatColorMap {
        primary: Rgb(45, 45, 50),
        secondary: Rgb(85, 85, 90),
        accent: Rgb(180, 90, 100),
    };
    pub const WHITE: CatColorMap = CatColorMap {
        primary: Rgb(235, 232, 228),
        secondary: Rgb(248, 246, 244),
        accent: Rgb(230, 160, 165),
    };
    pub const GRAY: CatColorMap = CatColorMap {
        primary: Rgb(135, 135, 140),
        secondary: Rgb(178, 178, 182),
        accent: Rgb(190, 125, 130),
    };
    pub const TUXEDO: CatColorMap = CatColorMap {
        primary: Rgb(35, 35, 40),
        secondary: Rgb(238, 238, 235),
        accent: Rgb(200, 120, 125),
    };

    pub const DEFAULT: CatColorMap = Self::ORANGE;

    /// All built-in presets in order.
    pub const ALL: [CatColorMap; 5] = [
        Self::ORANGE,
        Self::BLACK,
        Self::WHITE,
        Self::GRAY,
        Self::TUXEDO,
    ];

    /// Preset display names (same order as ALL).
    pub const NAMES: [&'static str; 5] = ["orange", "black", "white", "gray", "tuxedo"];

    /// Apply this color map to a PixelBuffer, replacing tag colors in-place.
    pub fn apply(&self, buf: &mut PixelBuffer) {
        for y in 0..buf.height {
            for x in 0..buf.width {
                if let Some(c) = buf.get(x, y) {
                    buf.set(x as i32, y as i32, self.map_pixel(c));
                }
            }
        }
    }

    fn map_pixel(&self, c: Rgb) -> Rgb {
        match c {
            Rgb(255, 0, 0) => self.primary,
            Rgb(0, 255, 0) => self.secondary,
            Rgb(0, 0, 255) => self.accent,
            Rgb(0, 255, 255) => Rgb(
                (self.primary.0 as f32 * 0.6) as u8,
                (self.primary.1 as f32 * 0.6) as u8,
                (self.primary.2 as f32 * 0.6) as u8,
            ),
            other => other,
        }
    }
}

// ─── PetMood ───────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PetMood {
    Happy,
    Curious,
    Focused,
    Alert,
    Scared,
    Sleepy,
    Idle,
}

// ─── Animation parameters ──────────────────────────────────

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

// ─── Procedural cat drawing (tag colors) ───────────────────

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
    buf.line(tbx, by - 1, tex, tey, tag::PRIMARY);
    buf.line(tbx, by, tex, tey + 1, tag::SHADOW);

    // Body
    buf.fill_ellipse(cx, by, body_rx, body_ry, tag::PRIMARY);
    buf.line(cx - 2, by - 1, cx + 2, by - 1, tag::SHADOW);
    buf.fill_ellipse(cx, by - 1, 3, 2, tag::SECONDARY);

    // Paws
    buf.fill_rect(cx - 4, by + body_ry, 3, 1, tag::SECONDARY);
    buf.fill_rect(cx + 2, by + body_ry, 3, 1, tag::SECONDARY);

    // Head
    buf.fill_circle(hx, hy, 4, tag::PRIMARY);
    buf.line(hx - 1, hy - 4, hx - 1, hy - 2, tag::SHADOW);
    buf.line(hx + 1, hy - 4, hx + 1, hy - 2, tag::SHADOW);

    // Ears
    let ear_h = 2 + p.ear_alert as i32;
    let ear_splay = ((1.0 - p.ear_alert) * 1.5) as i32;
    fill_tri(buf, hx - 3, hy - 3, hx - 4 - ear_splay, hy - 3 - ear_h, hx - 1, hy - 3, tag::PRIMARY);
    fill_tri(buf, hx - 2, hy - 3, hx - 3 - ear_splay, hy - 2 - ear_h, hx - 1, hy - 3, tag::ACCENT);
    fill_tri(buf, hx + 3, hy - 3, hx + 4 + ear_splay, hy - 3 - ear_h, hx + 1, hy - 3, tag::PRIMARY);
    fill_tri(buf, hx + 2, hy - 3, hx + 3 + ear_splay, hy - 2 - ear_h, hx + 1, hy - 3, tag::ACCENT);

    // Eyes
    let le = hx - 2;
    let re = hx + 2;
    let ey = hy - 1;

    if p.eye_open > 0.5 {
        buf.fill_rect(le - 1, ey - 1, 3, 2, Rgb::WHITE);
        buf.fill_rect(re - 1, ey - 1, 3, 2, Rgb::WHITE);
        buf.set(le, ey, Rgb::BLACK);
        buf.set(re, ey, Rgb::BLACK);
    } else {
        buf.line(le - 1, ey, le + 1, ey, Rgb::BLACK);
        buf.line(re - 1, ey, re + 1, ey, Rgb::BLACK);
    }

    // Nose
    buf.set(hx, hy + 1, tag::ACCENT);

    // Mouth
    if p.mouth_open > 0.5 {
        buf.fill_rect(hx - 1, hy + 2, 3, 1, tag::ACCENT);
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

// ─── PNG I/O ───────────────────────────────────────────────

/// Load a sprite from PNG bytes.
/// Tag-colored pixels are extracted as-is (ColorMap applied later).
/// Transparent pixels become `None` in the PixelBuffer.
pub fn load_sprite_png(bytes: &[u8]) -> Option<PixelBuffer> {
    let img = image::load_from_memory(bytes).ok()?.into_rgba8();
    if img.width() as usize != SPRITE_W || img.height() as usize != SPRITE_H {
        return None;
    }
    let mut buf = PixelBuffer::new(SPRITE_W, SPRITE_H);
    for y in 0..SPRITE_H {
        for x in 0..SPRITE_W {
            let Rgba([r, g, b, a]) = img.get_pixel(x as u32, y as u32);
            if *a > 0 {
                buf.set(x as i32, y as i32, Rgb(*r, *g, *b));
            }
        }
    }
    Some(buf)
}

/// Export a PixelBuffer as PNG bytes (for sprite generator/export).
/// Tag values are written directly; users edit these as placeholder colors.
pub fn export_sprite_png(buf: &PixelBuffer) -> Vec<u8> {
    let mut img = image::RgbaImage::new(buf.width as u32, buf.height as u32);
    for y in 0..buf.height {
        for x in 0..buf.width {
            let rgba = match buf.get(x, y) {
                Some(Rgb(r, g, b)) => Rgba([r, g, b, 255]),
                None => Rgba([0, 0, 0, 0]),
            };
            img.put_pixel(x as u32, y as u32, rgba);
        }
    }
    let mut cursor = std::io::Cursor::new(Vec::new());
    img.write_to(&mut cursor, image::ImageFormat::Png).unwrap();
    cursor.into_inner()
}
