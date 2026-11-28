//! Incremental `taffy` layout bridge (`P1-U1`, see `docs/adr/0005-incremental-layout-text-ime-and-a11y.md`).
//!
//! Persistent 1:1 `TaffyTree<NodeId>` mirror, subtree dirty counters, and per-solve leaf measure cache.
