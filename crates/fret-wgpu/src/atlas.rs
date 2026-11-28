//! Dynamic glyph atlas manager (`P1-U4`, see `docs/adr/0004-drawlist-and-lean-wgpu-pipeline.md`).
//!
//! Separate `R8Unorm` (monochrome) and `Rgba8Unorm` (color emoji) pages backed by
//! `etagere::BucketedAtlasAllocator`, 1px transparent padding, q4 subpixel binning,
//! coalesced `queue.write_texture` uploads, and frame-serial LRU eviction.
