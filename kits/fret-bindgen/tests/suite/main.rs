#![deny(warnings)]
#![forbid(unsafe_code)]

type Level = i64;

mod accessors;
mod contracts;
mod empty;
mod generate;
mod push_constants;
#[path = "../support/mod.rs"]
mod support;
mod symbol_index;
mod typed;
mod write_if_changed;
