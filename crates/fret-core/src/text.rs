//! Native `parley` shaping/wrapping cache (`P1-U2`) and UTF-16 IME + grapheme navigation (`P3-U1`).
//!
//! See `docs/adr/0005-incremental-layout-text-ime-and-a11y.md`.
//! Never implement a custom line wrapper over `parley::Layout::break_all_lines`.
