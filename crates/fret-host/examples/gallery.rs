//! Interactive showcase of Fret's official App and Studio `.fret` component registries,
//! plus Dual-Registry same-window coexistence with live Dark/Light/High-Contrast and LTR/RTL switching.
//!
//! Run from the repository root:
//! `cargo run --release -p fret-host --example gallery`
//! Pass `--headless` to verify all three views offscreen without opening a window.
//! Press the platform primary modifier + Shift + P to open the command palette.
//! Search for “Open story” to open an individual catalog story.

#[cfg(not(target_arch = "wasm32"))]
#[path = "gallery/mod.rs"]
mod native;

#[cfg(not(target_arch = "wasm32"))]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    native::run()
}

#[cfg(target_arch = "wasm32")]
fn main() {}
