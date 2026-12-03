//! Phantom // Rift, a procedural 3D arena with a retained Fret HUD.

#[cfg(not(target_arch = "wasm32"))]
#[path = "phantom_hud/mod.rs"]
mod native;

#[cfg(not(target_arch = "wasm32"))]
fn main() -> native::Result<()> {
    native::run()
}

#[cfg(target_arch = "wasm32")]
fn main() {}
