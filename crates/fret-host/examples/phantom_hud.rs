//! Phantom // Rift, a procedural 3D arena with a retained Fret HUD.

#[cfg(not(target_arch = "wasm32"))]
#[path = "phantom_hud/mod.rs"]
mod native;

#[cfg(not(target_arch = "wasm32"))]
fn main() -> native::Result<()> {
    let mut args = std::env::args().skip(1);
    if let Some(flag) = args.next() {
        if flag == "--capture-reel" {
            let dir = args
                .next()
                .ok_or("usage: phantom_hud [--capture-reel <dir>]")?;
            return native::capture_reel(std::path::Path::new(&dir));
        }
        return Err("usage: phantom_hud [--capture-reel <dir>]".into());
    }
    native::run()
}

#[cfg(target_arch = "wasm32")]
fn main() {}
