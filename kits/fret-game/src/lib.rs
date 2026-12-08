//! Hostless game UI mechanics and HUD telemetry controllers for Fret.
//!
//! The host supplies input, world data, and elapsed time in seconds. Controllers return
//! semantic state and paint geometry that can be used with independently authored skins.
//! Enable `graph` for skill graph navigation and canvas edge projection.

#![forbid(unsafe_code)]

pub mod chat;
pub mod combat;
pub mod compass;
pub mod hotbar;
pub mod hud_root;
pub mod inventory;
pub mod materials;
pub mod minimap;
pub mod mount;
pub mod narrative;
pub mod particles;
pub mod resource_bar;
#[cfg(feature = "graph")]
pub mod skill_graph;
pub mod spatial;
pub mod stack;
pub mod strategy;
pub mod telemetry;
pub mod touch;

fn seconds(value: f32) -> f32 {
    if value.is_finite() {
        value.max(0.0)
    } else {
        0.0
    }
}

fn unit(value: f32) -> f32 {
    if value.is_nan() {
        0.0
    } else {
        value.clamp(0.0, 1.0)
    }
}

fn unit_direction(direction: [f32; 2]) -> Option<[f32; 2]> {
    let [x, y] = direction;
    let scale = x.abs().max(y.abs());
    if !x.is_finite() || !y.is_finite() || scale == 0.0 {
        return None;
    }
    let [x, y] = [x / scale, y / scale];
    let length = x.hypot(y);
    Some([x / length, y / length])
}

fn valid_rect(rect: fret_render::Rect) -> bool {
    let fret_render::Rect {
        x,
        y,
        width,
        height,
    } = rect;
    width >= 0.0
        && height >= 0.0
        && [x, y, width, height, x + width, y + height]
            .into_iter()
            .all(f32::is_finite)
}
