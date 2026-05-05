//! Pixel buffer and half-block renderer
//!
//! Provides a pixel-level drawing surface with geometric primitives,
//! then converts to colored half-block characters (▀) for terminal display.
//! Each ▀ character = 2 vertical pixels with independent fg/bg colors.

use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Rgb(pub u8, pub u8, pub u8);

impl Rgb {
    pub const WHITE: Rgb = Rgb(240, 240, 240);
    pub const BLACK: Rgb = Rgb(30, 30, 30);
    pub const GRAY: Rgb = Rgb(130, 130, 130);
}

pub struct PixelBuffer {
    pub width: usize,
    pub height: usize,
    pixels: Vec<Option<Rgb>>,
}

impl PixelBuffer {
    pub fn new(width: usize, height: usize) -> Self {
        Self { width, height, pixels: vec![None; width * height] }
    }

    #[inline]
    pub fn set(&mut self, x: i32, y: i32, color: Rgb) {
        if x >= 0 && y >= 0 {
            let (ux, uy) = (x as usize, y as usize);
            if ux < self.width && uy < self.height {
                self.pixels[uy * self.width + ux] = Some(color);
            }
        }
    }

    #[inline]
    pub fn get(&self, x: usize, y: usize) -> Option<Rgb> {
        if x < self.width && y < self.height {
            self.pixels[y * self.width + x]
        } else {
            None
        }
    }

    pub fn fill_circle(&mut self, cx: i32, cy: i32, r: i32, color: Rgb) {
        let r2 = r * r;
        for dy in -r..=r {
            for dx in -r..=r {
                if dx * dx + dy * dy <= r2 {
                    self.set(cx + dx, cy + dy, color);
                }
            }
        }
    }

    pub fn fill_ellipse(&mut self, cx: i32, cy: i32, rx: i32, ry: i32, color: Rgb) {
        if rx <= 0 || ry <= 0 { return; }
        let rx2 = (rx * rx) as f64;
        let ry2 = (ry * ry) as f64;
        for dy in -ry..=ry {
            for dx in -rx..=rx {
                if (dx * dx) as f64 / rx2 + (dy * dy) as f64 / ry2 <= 1.0 {
                    self.set(cx + dx, cy + dy, color);
                }
            }
        }
    }

    pub fn fill_rect(&mut self, x: i32, y: i32, w: i32, h: i32, color: Rgb) {
        for dy in 0..h {
            for dx in 0..w {
                self.set(x + dx, y + dy, color);
            }
        }
    }

    pub fn line(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, color: Rgb) {
        let dx = (x1 - x0).abs();
        let dy = -(y1 - y0).abs();
        let sx = if x0 < x1 { 1 } else { -1 };
        let sy = if y0 < y1 { 1 } else { -1 };
        let mut err = dx + dy;
        let (mut x, mut y) = (x0, y0);
        loop {
            self.set(x, y, color);
            if x == x1 && y == y1 { break; }
            let e2 = 2 * err;
            if e2 >= dy { err += dy; x += sx; }
            if e2 <= dx { err += dx; y += sy; }
        }
    }

    /// Convert to `image::DynamicImage` (RGBA).
    /// Transparent pixels (None) become fully transparent.
    pub fn to_dynamic_image(&self) -> image::DynamicImage {
        let mut img = image::RgbaImage::new(self.width as u32, self.height as u32);
        for y in 0..self.height {
            for x in 0..self.width {
                let pixel = match self.get(x, y) {
                    Some(Rgb(r, g, b)) => image::Rgba([r, g, b, 255]),
                    None => image::Rgba([0, 0, 0, 0]),
                };
                img.put_pixel(x as u32, y as u32, pixel);
            }
        }
        image::DynamicImage::ImageRgba8(img)
    }
}

/// Render pixel buffer as colored half-block characters.
/// Each ▀ character encodes 2 vertical pixels: fg = upper, bg = lower.
/// Output: width chars × (height/2) lines.
pub fn render_pixels(buf: &PixelBuffer) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    for y in (0..buf.height).step_by(2) {
        let mut spans: Vec<Span<'static>> = Vec::new();
        for x in 0..buf.width {
            let top = buf.get(x, y);
            let bot = buf.get(x, y + 1);

            match (top, bot) {
                (None, None) => spans.push(Span::raw(" ")),
                (Some(t), None) => {
                    spans.push(Span::styled(
                        "▀",
                        Style::default().fg(Color::Rgb(t.0, t.1, t.2)),
                    ));
                }
                (None, Some(b)) => {
                    spans.push(Span::styled(
                        "▄",
                        Style::default().fg(Color::Rgb(b.0, b.1, b.2)),
                    ));
                }
                (Some(t), Some(b)) => {
                    spans.push(Span::styled(
                        "▀",
                        Style::default()
                            .fg(Color::Rgb(t.0, t.1, t.2))
                            .bg(Color::Rgb(b.0, b.1, b.2)),
                    ));
                }
            }
        }
        lines.push(Line::from(spans));
    }
    lines
}
