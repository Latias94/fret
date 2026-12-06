//! Hostless Gregorian civil-date calendar, date picker, and time picker controllers for Fret.
//!
//! Uses `jiff` with `default-features = false` (civil-date arithmetic only, zero ambient clocks,
//! zero OS timezone probing, and full `wasm32-unknown-unknown` compatibility).

#![forbid(unsafe_code)]

pub use jiff::civil::{Date, DateTime, Time, Weekday};
