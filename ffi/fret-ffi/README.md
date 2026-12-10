# fret-ffi

`fret-ffi` is the standalone C99 ABI for hosting a retained Fret surface in an
engine that owns its input, clock, assets, and GPU command submission. It builds
as `libfret_ffi` without a dependency on `wgpu` or `winit`. The root Fret
workspace uses safe Rust. This crate implements the C pointer and allocator
boundary outside that workspace.

```sh
cargo build --locked --release --manifest-path ffi/fret-ffi/Cargo.toml
cc -std=c99 -fsyntax-only -Wall -Wextra -Werror ffi/fret-ffi/include/fret.h
c++ -std=c++20 -fsyntax-only -Wall -Wextra -Werror -I ffi/fret-ffi/include ffi/fret-ffi/tests/cpp_smoke.cpp
```

Set `CARGO_TARGET_DIR` to the host build directory before building. Link the
static or shared library produced for the host's target and keep both C headers
on the include path. [`fret.h`](include/fret.h) defines ABI version 1 and
[`fret.hpp`](include/fret.hpp) provides C++20 RAII and views using `std::span`.

## Session ownership

Keep a zero-initialized `FretContextPool` at a stable address for its full
lifetime. A pool owns one context, with room for 64 sessions. Each session owns
its retained tree, input and edit state, queue, and output buffers. The 64-bit
context, session, and node handles are local to the original pool. Handle `0`
is null. Within the pool, handles from destroyed contexts or sessions and nodes
from unloaded mounts return `FRET_ERR_STALE_HANDLE`.

Pass zeroed context and session descriptors, or null pointers to select
defaults. A default frame uses the current viewport, initially 640 × 480
logical pixels at scale 1.
The session defaults to left-to-right layout. Set `FretSessionDesc.direction`
to `FRET_DIRECTION_RTL` to use right-to-left layout.
Set `FretFrameDesc.monotonic_ns` and `delta_seconds` from the host clock when
animations or timers should advance. Known extensions start with
`FretChainedStruct` and the advertised `s_type`. The session limits extension
tightens asset bytes and row-window size. Calls on a pool must be serialized.
Independent pools can run on different UI threads.

```c
#include "fret.h"

/* asset holds the App .fretb bytes and the engine's pinned HostSchemaHash. */
FretStatus record_ui(const FretAssetDesc *asset) {
    FretContextPool pool = {0};
    FretContextHandle context = {0};
    FretSessionHandle session = {0};
    FretRenderPacket packet = {0};
    FretStatus state = fret_context_create(&pool, NULL, &context);
    if (state != FRET_OK) return state;
    state = fret_session_create(&pool, context, NULL, &session);
    if (state == FRET_OK) state = fret_session_load_fretb(&pool, context, session, asset);
    if (state == FRET_OK) state = fret_session_frame(&pool, context, session, NULL, &packet);
    /* Record the packet on success, while its CPU slices are live. */
    FretStatus destroyed = fret_context_destroy(&pool, context);
    return state == FRET_OK ? destroyed : state;
}
```

A retained host keeps the session across frames. Build an `@fret(1)` App and
pass its ABI v1 `.fretb` bytes in `FretAssetDesc.bytes`. Copy the 16-byte
`HostSchemaHash` from the engine's trusted build into `host_schema_hash`. The
bridge checks the pin against both the bundle header and all five tables of
`0x0A HostBusBindings`, including entry ports. An empty `entry_name` selects
`Main`. Supply the host's allowed public extern keys and action names in
`externs` and `actions`. The descriptor and name arrays are borrowed for the
load call. [Package and binary ABI specification](../../docs/fret-pkg-abi-spec.md#35-hostbusbindings-0x0a-app-only-5-lexicographically-sorted-32-b-tables)

Use the name of an entry component's `&handle` with `fret_session_find_node`,
or pass a retained host slot key. Register host font bytes before measuring or
painting text. `fret_session_unload_fretb` retires the mounted nodes and
suspends input. Call `fret_session_resume` when the host is ready to accept
input again. Loading an App with `wraps` descriptors currently returns
`FRET_ERR_UNSUPPORTED` pending controller attachment for `MountedBundle`.

The optional `FretAllocator` vtable owns ABI allocations, including session
slots, telemetry queues, packet buffers and action storage. The empty vtable
uses the Rust global allocator. Arena callbacks must supply the requested
alignment and preserve live storage if reallocation fails. Fret's underlying
Rust tree, data store, text libraries, and asset verifier use the Rust global
allocator, as do the retained virtual snapshots. A target that requires zero
OS `malloc` must also supply an arena for those allocations at the Rust link
boundary.

## Render packets

Every frame projects the canonical `DrawList`. Upload the atlas shelves with
their supplied 256-byte row pitches first. Allocate transient attachments with
the listed usage and alias them only across disjoint inclusive pass lifetimes.
Execute `COPY_RECT` passes outside graphics and record a host render slot
between its surrounding Fret draws inside the active pass. Bind instances and
auxiliary words from the same `instance_ssbo`. The packet owns the byte ranges
through the current session borrow. Transfer bytes needed by deferred recording
to engine-owned staging before the next mutating session call.

The generated shaders, binding layout, compositing rules, and engine replay
examples live with the render packet sources. [Render packet and shaders](shaders/README.md)

## Host synchronization

- **Channel A · telemetry.** Bind one of eight translation lanes to a live node
  handle. One DSP or audio writer borrows the session's opaque ingress, fills a
  64-byte slot, and publishes it with release ordering. Reserve, publish and
  discard take no lock and allocate no memory. A full ring immediately returns
  `FRET_ERR_CAPACITY`. The UI thread acquires the latest complete slot, compares
  its words, and applies translations at least 0.05 logical pixels away from
  the last applied position. The geometry update invalidates paint and hit
  testing together. `fret_session_tick_telemetry` can run without a layout or
  paint pass. Assign translation ownership to the lane while it is bound.
  Quiesce the producer before destroying the session or context.
- **Channel B · rows.** `fret_session_pull_virtual_rows` clamps the desired
  window to the source's logical row count and the session's window limit.
  The provider supplies a borrowed slice of stable row keys and UTF-8 labels.
  Use the returned rows to populate the host's visible window, then release
  the borrow before invoking the provider again. For a retained `.fretb`
  `@virtual` loop over a `VirtualAdapter<String>` extern, call
  `fret_session_set_virtual_window` with the extern name, generation, revision,
  visible band, overscan, and row height. Stage the window before loading the
  App. The bridge copies only the bounded labels into Fret's retained snapshot.
  Host key queries can resolve off-window rows without fetching their values.
  Supply both lookup callbacks, or use global row indices as stable keys.
  Window updates on a mounted App currently return `FRET_ERR_UNSUPPORTED`
  pending retained adapter publication for `MountedBundle`.
- **Channel C · patches and actions.** Intern path names and repeated strings
  once and reuse their `FretSymbolId` values. Use the patch tape to write
  public host paths. Read back typed actions and per-record write results from
  `fret_session_take_actions`. The action PODs and their byte tape reuse session
  capacity between drains. Set `action_capacity` and `action_str_capacity` for
  the expected burst size. Larger bursts may grow storage on the UI thread.

Patch records are packed little-endian bytes with no inter-record padding.
Each record starts with `tag: u16`, `flags: u16` (zero), and `size: u32` (bytes
after the header). The body starts with the `u32` path symbol ID. The tag sets
the encoding for the rest of the body.

| Tag | Value after the path |
| --- | --- |
| `FRET_PATCH_NULL` | Empty |
| `FRET_PATCH_BOOL` | One byte, `0` or `1` |
| `FRET_PATCH_I64`, `U64`, `F64` | Eight bytes. Floats must be finite. |
| `FRET_PATCH_SYMBOL` | A `u32` string symbol ID |
| `FRET_PATCH_FORMAT_SCALAR` | Scalar tag (`I64`, `U64`, or `F64`), fractional precision (`0`–`12`), two zero bytes, then eight scalar bytes. Precision applies to floats. |
| `FRET_PATCH_UTF8` | UTF-8 bytes validated by `simdutf8`. Equality checks length and a 64-bit hash before comparing bytes. |

The bridge checks framing and encoding before applying any record. Each
well-formed write produces one `FRET_ACTION_PATCH_RESULT`. Its `tx` is the
zero-based record index and its `revision` is the current store revision on
success. The result can reject an undeclared path, a nonpublic path, or a type
mismatch.

Read `FretTapeRange` as an offset and byte count into `action_str_tape`. Trigger
names, paths, UTF-8 values, and explicit settlement messages are length-delimited.
`FRET_VALUE_ABSENT` and `FRET_VALUE_NULL` represent distinct action values.
Scalar payloads carry bit patterns in `FretValuePod.bits`. A compound payload
starts with a one-byte value kind. Lists and objects then carry a `u32` count
and recursively encoded entries, with length-prefixed UTF-8 object keys.
Vec and color components are little-endian `f32`. A packed length has one byte
for the unit, one for the safe-inset edge, and an `f32` amount. The Rust
encoder and C header define the field order and numeric tags. [Wire encoder](src/sync.rs) · [C ABI](include/fret.h)

Apply `Begin`, `Live`, `Commit`, and `Cancel` by transaction and source. Relative
edits carry deltas and ratio edits carry multipliers. For a pending controller
commit, patch accepted canonical readback into the store before acknowledging
it with `fret_session_settle_edit`. A rejected receipt carries the public
message. Keep output views only until the next mutating session call.

## Console and Android hosts

Call `fret_session_cancel_all` on controller disconnect, OS overlay preemption,
or host shutdown. It terminates published active leases in Begin order, retires
pending acknowledgments and suspends input. Drain actions and call
`fret_session_resume` when the platform returns input. `fret_session_pull_a11y`
exposes current public focus text and new polite or assertive announcements
from the same semantics used by the native accessibility adapter. Route these
length-delimited events to the host's offline TTS and platform accessibility
services.

For Android NDK builds, pass `-Wl,-z,max-page-size=16384` at the final ELF shared
library link. For a Rust `cdylib`, pass it as
`-C link-arg=-Wl,-z,max-page-size=16384` through the target's Rust flags. For a
static archive, set it on the consuming native library link. Check the shipped
ELF `PT_LOAD` alignment and the APK's native-library alignment on a 16 KB device.
This checkout verifies the host ABI and packet format. Platform SDK, TRC and
CVAA acceptance require testing in the consuming application.
