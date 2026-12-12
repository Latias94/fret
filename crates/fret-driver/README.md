# fret-driver

`fret-driver` provides normalized input routing, frame scheduling, and presentation surface lifecycle management for caller-owned Fret windows and embedded surfaces.

`WindowGpu::new_with_policy` selects presentation color and a latency hint of one to
three frames. `DisplayColor::WideSdr` prefers a linear extended-sRGB attachment
with SDR white at `1.0`, preserving the primaries of ordinary UI colors, and
falls back to standard sRGB. Use `SurfaceRuntime::attach_gpu_surface_async` or
`WindowGpu::new_with_policy_async` to await WebGPU validation before acquisition.
Same-pass slots run only in the main pass unless registered with
`RenderSlots::bind_replayable_same_pass`. Replayable callbacks receive
`RenderSlotContext::backdrop_prefix` and the effective target for each invocation.

Event-loop integrations can feed normalized acquire outcomes to `SurfaceBackoff` and
caller-supplied monotonic timestamps to `PollPace`. Neither policy reads the clock or
owns platform timers. A missing compositor frame callback switches pacing to the
VSync-aligned timer until callbacks resume. A suboptimal acquisition still
presents its texture; only reconfiguration is subject to backoff.

Licensed under either MIT or Apache-2.0, at your option.
