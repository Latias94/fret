//! Run with `cargo run --release -p fret-host --example editor`.
//! Use `--headless` for offscreen interaction and frame timing or `--smoke` for native docking.

#[cfg(not(target_arch = "wasm32"))]
#[path = "editor/mod.rs"]
mod native;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    #[cfg(not(target_arch = "wasm32"))]
    native::run()?;
    Ok(())
}
