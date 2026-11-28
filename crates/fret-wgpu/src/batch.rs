//! Overlap-aware non-adjacent batching (`P1-U4`, see `docs/adr/0004-drawlist-and-lean-wgpu-pipeline.md`).
//!
//! Compact R-tree (`BoundsTree`, `MAX_CHILDREN = 12`, capacity-preserving `clear()`) +
//! permutation sort coalescing compatible quads, sprites, and glyphs across non-overlapping regions.
