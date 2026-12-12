# fret-driver

`fret-driver` provides normalized input routing, frame scheduling, and presentation surface lifecycle management for caller-owned Fret windows and embedded surfaces.

`WindowGpu::new_with_policy` selects presentation color and a latency hint of one to
three frames. `DisplayColor::WideSdr` selects Display P3 where advertised, otherwise
standard sRGB. Supply output colors in the selected primaries. Use
`WindowGpu::new_with_policy_async` on backends with asynchronous error scopes.
Slot callbacks used by `WindowGpu::record` can run again for a backdrop capture.

Event-loop integrations can feed normalized acquire outcomes to `SurfaceBackoff` and
caller-supplied monotonic timestamps to `PollPace`. Neither policy reads the clock or
owns platform timers. A missing compositor frame callback switches pacing to the
VSync-aligned timer until callbacks resume.

Licensed under either MIT or Apache-2.0, at your option.
