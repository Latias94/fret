# Testing `.fret` contracts

Use physical source packages and pinned host inputs for integration tests. Syntax acceptance, successful linking and correct mounted behavior have different observables. The frozen specification defines the conformance cases and budgets. [Conformance gates](fret-language-spec.md#6-conformance-and-implementation-gates) | [Workspace verification](../AGENTS.md#verification)

| Change | Run | What to check |
| --- | --- | --- |
| Grammar and recovery | `cargo test -p fret-syntax` | Reconstruct original bytes, including malformed input. Unknown revisions permit indexing only. Check diagnostic byte ranges and compare cold and incremental edits. |
| Composition and cascade | `cargo test -p fret-data --test native_composition_audit --test native_selectors --test native_cascade_admission` | Check a forwarded override across a wrapper, an explicitly empty slot, the effective layer of a bare style and the winner on a public endpoint. |
| Restricted mount and portal admission | `cargo test -p fret-data --test native_phase_a_gpu --test native_portal_admission` | Exercise `GpuAdmissionLimits` at the ceiling and above it. Include exits and other mounts on the surface. On rejection, check the old tree, store, focus and reservations. |
| Portable assets | `cargo test -p fret-data --lib patch::portable` | Round-trip span-free `CompiledIr` through `.fretb`. Try a forged route table with a recomputed digest. The loader must reject it under current host grants. |
| Windowed rows and cells | `cargo test -p fret-data --test native_virtual_audit --test native_consensus` | Reorder business keys, recycle a slot and reject its stale receipts. Check a mixed selection separately from uniform null. |
| Input diagnostics | `cargo test -p fret-devtools --test why_not` | On the same hit path, exercise a `contain` viewport at a scrollable edge, then shrink the content until the axis has zero overflow. Check the blocker and per-axis decision in `RoutingTrace` and the Why-Not Inspector. |
| Registry delivery | `cargo test --manifest-path kits/Cargo.toml -p fret-ui-assets --test parity` | Check embedded App, Studio and icon assets against the corresponding physical sources. Keep story fixtures outside production dependencies. |

For controller behavior, exercise one interaction through independent skins. Inspect incremental AccessKit updates for all live labels and descriptions, including removal of an attached tooltip. Test focus and active descendants after a virtual slot changes occupant. A CPU preview covers hostless semantics and paint. Real-adapter goldens cover GPU output and upload budgets. [Verification layers](architecture.md#retained-state-interaction-and-verification) | [CI](../.github/workflows/ci.yml)

Organize new integration tests as submodules inside each crate's existing suite binary (`tests/suite/main.rs`, `tests/skins/main.rs`, `tests/controls/main.rs`, or `tests/waves/main.rs`) and share harness helpers through `common.rs`. Reserve top-level `tests/*.rs` binaries for CI- or doc-pinned `--test <name>` targets, feature-gated suites, and tests that install a global `allocation_counter` allocator so workspace link times stay bounded.
