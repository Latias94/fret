# Settings starter

Copy this directory to an empty directory and run these commands from the copy. The
project uses Rust 1.92 or later and pins the published Fret crates to `0.2.0`.

```sh
cargo run
cargo run --no-default-features --features backend-cpu
```

The first command uses WGPU. The second presents through the software backend.
The native `fret-host` dependency links WGPU in both builds.

Click **Show connection details** or focus the switch with Tab and press Space.
The authored `bind:value` produces a `UiAction::SetPath` for the writable
`settings.show_details` extern. The host accepts the commit, writes the boolean to
`DataStore`, and acknowledges the edit. The status line reads back the new value.

With the app running, change the heading `Settings` or a color in `ui/settings.fret`
and save. The file watcher wakes the host, which reloads the existing mount before
layout. The current switch value survives the edit. Invalid saves display a
diagnostic while the last valid UI stays live.

`cargo test --no-default-features --features backend-cpu` exercises the write-back
and filesystem reload in a headless surface.

Run these commands to check and render the authored asset offscreen with the Fret CLI.

```sh
fret check ui/settings.fret --deny-warnings
fret preview ui/settings.fret --check --backend cpu --size 420x260 --scale 1 --data ui/preview.json -o preview.png
```

## Test with a local Fret checkout

For testing against unreleased changes, append this block to the **copied**
`Cargo.toml`, replacing `/path/to/fret` with the checkout path. The local crates
must have version `0.2.0` to satisfy the pins. The path dependencies inside the
patched crates bring in the rest of the local Fret library graph.

```toml
[patch.crates-io]
fret-base = { path = "/path/to/fret/crates/fret-base" }
fret-core = { path = "/path/to/fret/crates/fret-core" }
fret-data = { path = "/path/to/fret/crates/fret-data" }
fret-host = { path = "/path/to/fret/crates/fret-host" }
```
