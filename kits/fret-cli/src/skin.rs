use std::ffi::OsString;

use crate::{CliResult, preview};

pub(super) const USAGE: &str = "Usage: fret skin check <source.fret> [preview options]";

pub(super) fn run(mut args: impl Iterator<Item = OsString>) -> CliResult<bool> {
    match args.next().as_deref().and_then(|command| command.to_str()) {
        Some("check") => preview::run_with_defaults(args, true),
        Some("-h" | "--help") => {
            println!("{USAGE}");
            Ok(true)
        }
        _ => Err(USAGE.into()),
    }
}
