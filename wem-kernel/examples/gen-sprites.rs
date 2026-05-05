//! Sprite PNG generator
//!
//! Generates tag-colored sprite PNGs for all moods/frames.
//! Run with: cargo run --example gen-sprites
//!
//! The generated PNGs use pure color tags that get replaced at runtime:
//!   Red   (255,0,0)   → primary fur
//!   Green (0,255,0)   → secondary (belly)
//!   Blue  (0,0,255)   → accent (nose, inner ear)
//!   Cyan  (0,255,255) → shadow (dark fur variant)
//!
//! Edit these PNGs in any image editor, then load them via the sprite system.

use std::fs;
use wem_kernel::cli::ui::pet::pixel::PixelBuffer;
use wem_kernel::cli::ui::pet::sprite::{
    CatColorMap, PetMood, SPRITE_H, SPRITE_W, animated_params, draw_cat, export_sprite_png,
};

fn main() {
    let dir = "assets/pet";
    fs::create_dir_all(dir).unwrap();

    let moods = [
        (PetMood::Idle, "idle"),
        (PetMood::Happy, "happy"),
        (PetMood::Curious, "curious"),
        (PetMood::Focused, "focused"),
        (PetMood::Alert, "alert"),
        (PetMood::Scared, "scared"),
        (PetMood::Sleepy, "sleepy"),
    ];

    let mut count = 0;
    for (mood, name) in &moods {
        for tick in 0..4u32 {
            let params = animated_params(*mood, tick * 8);
            let mut buf = PixelBuffer::new(SPRITE_W, SPRITE_H);
            draw_cat(&mut buf, &params);
            let png = export_sprite_png(&buf);
            let path = format!("{dir}/{name}_{tick}.png");
            fs::write(&path, &png).unwrap();
            println!("  {path}");
            count += 1;
        }
    }

    // Also export a color chart showing all theme presets applied to idle
    let params = animated_params(PetMood::Idle, 0);
    println!("\nColor themes:");
    for (i, name) in CatColorMap::NAMES.iter().enumerate() {
        let mut buf = PixelBuffer::new(SPRITE_W, SPRITE_H);
        draw_cat(&mut buf, &params);
        let cm = CatColorMap::ALL[i];
        cm.apply(&mut buf);
        let png = export_sprite_png(&buf);
        let path = format!("{dir}/preview_{name}.png");
        fs::write(&path, &png).unwrap();
        println!("  {path}: {:?}", cm.primary);
    }

    println!("\nGenerated {count} sprite frames + {} previews in {dir}/", CatColorMap::ALL.len());
}
