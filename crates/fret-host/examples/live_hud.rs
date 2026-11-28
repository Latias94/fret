//! Live native HUD and offscreen acceptance runner.

#[cfg(not(target_arch = "wasm32"))]
#[path = "live_hud/mod.rs"]
mod native;

#[cfg(not(target_arch = "wasm32"))]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    native::run()
}

#[cfg(target_arch = "wasm32")]
fn main() {}
