# Fret and egui in one render pass

Run the standalone example from the repository root with Rust 1.100 and a
headless-capable wgpu graphics adapter.

```sh
cargo run --manifest-path examples/egui-coexistence/Cargo.toml
cargo test --manifest-path examples/egui-coexistence/Cargo.toml
```

The executable replays input against a retained Fret HUD and an egui inspector,
then submits both to one offscreen color attachment. The test runs the same
input replay without a GPU. Both renderers prepare before the pass and blend
in sRGB on the depthless, single-sample `Rgba8Unorm` attachment. Use
`forget_lifetime()` on the shared pass for egui and drop it before using the
encoder again.

| Fret pointer verdict | Host behavior |
| --- | --- |
| `PassThrough` | Send the gesture to egui and clear Fret hover. |
| `HoverPassive` | Send idle motion to both UIs. Presses on the passive HUD go to egui. |
| `CapturedInteractive` | Send the press and the rest of its gesture to the Fret field. |

The press owner survives crossings until release. A Fret press surrenders egui
focus, and a press sent to egui clears Fret focus. Committed text goes to the
focused editor. The replay checks both handoffs and drag crossings.

The three-state verdict belongs to this example. It uses Fret's public hit test,
which traverses the retained tree, and stores the owner's verdict during a
gesture. The fixture uses one primary mouse button, 1:1 coordinates, and
committed text. Native hosts also need to adapt keys, cancellation, scaling,
and IME.
