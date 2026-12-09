# fret-compiler

Hostless Route Ω `@fret(1)` package manifest parser, Cargo-grade `[lints]` engine, canonical pure-Rust `BLAKE3` hasher, semantic linker, two-level `Secret` verifier, ABI evolution checker (`fret semver-check`), and deterministic `.fretb` / `.fretpak` emitter.

`fret-compiler` carries `#![forbid(unsafe_code)]`, zero ambient filesystem or clock calls (all file I/O enters through the injected `PackageFs` trait), and targets both native hosts and `wasm32-unknown-unknown`. Every emitted `.fretb` and `.fretpak` container is verifiable round-trip by `fret-loader`.
