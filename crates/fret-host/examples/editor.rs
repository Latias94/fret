//! Run with `cargo run --release -p fret-host --example editor`.
//! Enable `--features vello` to show the curve overlay. Use `--headless` for offscreen interaction
//! and frame timing, `--smoke` for automatic docking, or `--smoke-drag` to verify docking with a mouse.

#[cfg(not(target_arch = "wasm32"))]
#[path = "editor/mod.rs"]
mod native;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    #[cfg(not(target_arch = "wasm32"))]
    native::run()?;
    Ok(())
}
