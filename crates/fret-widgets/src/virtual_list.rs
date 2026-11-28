//! Pooled virtualized list widget (`P3-U2`, see `docs/adr/0006-headless-behaviors-widgets-and-reflection.md`).
//!
//! Integrates `virtualizer` (or Fenwick prefix sums) over a fixed `visible + 2*overscan`
//! `NodeId` pool, keeping selection and expanded flags externally in `SelectionModel`.
