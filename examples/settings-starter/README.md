# Settings starter

Run these commands from this directory with Rust 1.100 or later. The project pins
Fret to `0.2.0` and uses the local checkout so changes to the native host can be
tested before publication.

```sh
cargo run
cargo run --no-default-features --features backend-cpu
cargo run --no-default-features --features backend-wgpu
```

The first two commands use software presentation with system fonts, bundled
fonts, and hot reload. The third selects WGPU with the same application features.
The CPU-only dependency closure excludes `wgpu`, `naga`, and `fret-wgpu`.

Click **Show connection details** or focus the switch with Tab and press Space.
The `value <=> settings_show_details` binding publishes a `UiAction::SetPath` for
the writable `settings.show_details` extern. The host accepts the commit, writes
the boolean to `DataStore`, and acknowledges the edit. The status line reads back
the new value.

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

## Copy to a standalone project

Copy this directory and adjust the relative `path` entries to point to your
Fret checkout. After these host features become available in a published release,
update the version pins to that release and remove the `path` entries.
