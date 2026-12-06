//! Hostless game UI mechanics and HUD telemetry controllers for Fret.
//!
//! Default features stay strictly free of `fret-canvas` (gated behind the optional `graph`
//! feature) and compile cleanly for `wasm32-unknown-unknown`.

#![forbid(unsafe_code)]
