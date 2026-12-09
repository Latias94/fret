#![deny(unsafe_code)]

#[cfg(target_arch = "wasm32")]
#[path = "browser.rs"]
mod browser;

fn main() {}
