//! Dirty-aware `UiTree -> DrawList` extraction (`P1-U3`, see `docs/adr/0004-drawlist-and-lean-wgpu-pipeline.md`).
//!
//! Must reuse `DrawList` capacities for zero steady-frame heap allocations.
