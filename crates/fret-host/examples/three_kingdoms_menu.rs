//! 《三国志 · 军议》 Persona 5-style Stylized RPG Menu Showcase for Fret.
//!
//! Interactive window:
//!   cargo run -p fret-host --example three_kingdoms_menu
//!
//! Headless GPU visual verification capture (writes PNG frames to <dir>):
//!   cargo run -p fret-host --example three_kingdoms_menu -- --capture /tmp/tk-shots
//!
//! Headless GPU animation reel capture for README GIFs (writes numbered PNG frames to <dir>):
//!   cargo run -p fret-host --example three_kingdoms_menu -- --capture-reel /tmp/tk-reel

#[cfg(not(target_arch = "wasm32"))]
#[path = "three_kingdoms_menu/mod.rs"]
mod app;

#[cfg(not(target_arch = "wasm32"))]
fn main() -> app::Result<()> {
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--capture" {
            let dir = args
                .next()
                .ok_or("expected directory path after --capture")?;
            return app::capture_headless_suite(std::path::Path::new(&dir));
        }
        if arg == "--capture-reel" {
            let dir = args
                .next()
                .ok_or("expected directory path after --capture-reel")?;
            return app::capture_headless_reel(std::path::Path::new(&dir));
        }
    }
    app::run()
}

#[cfg(target_arch = "wasm32")]
fn main() {}
