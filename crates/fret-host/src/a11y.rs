//! Incremental `accesskit` bridge (`P3-U3`, see `docs/adr/0005-incremental-layout-text-ime-and-a11y.md`).
//!
//! Consumes `DirtyFlags::A11Y` nodes from `fret-core::semantics` and routes `ActionRequest`s
//! into `UiAction` (`ChangeSource::Programmatic`).
