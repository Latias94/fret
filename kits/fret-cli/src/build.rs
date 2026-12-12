use std::{ffi::OsString, path::PathBuf};

use fret_data::asset::AssetProvider;
use fret_tooling::{Severity, check_error_with_file_uris};

use crate::{CliResult, files::Sources, next, set_once, source_option, transaction};

pub(super) const USAGE: &str = "Usage: fret build <entry.fret|dir> [-o|--output <ui.fretb>] [--root <dir>] [--package @org/pkg=<dir>]... [--builtin] [--catalog <path>]";

pub(super) fn run(mut args: impl Iterator<Item = OsString>) -> CliResult<bool> {
    let mut sources = Sources::default();
    let mut input = None;
    let mut output = None;
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("-h" | "--help") => {
                println!("{USAGE}");
                return Ok(true);
            }
            Some("-o" | "--out" | "--output") => {
                set_once(
                    &mut output,
                    PathBuf::from(next(&mut args, &arg)?),
                    "--output",
                )?;
            }
            Some("--root" | "--package" | "--builtin" | "--catalog") => {
                source_option(&mut sources, &arg, &mut args)?;
            }
            Some(flag) if flag.starts_with('-') => {
                return Err(format!("unknown option {flag:?}").into());
            }
            _ => set_once(&mut input, PathBuf::from(arg), "input")?,
        }
    }
    let (files, path) = sources.resolve(&input.ok_or(USAGE)?)?;
    let uri = if path.is_dir() {
        None
    } else {
        Some(files.project_uri(&path)?)
    };
    let project = files
        .compile_target(uri.as_slice(), &Default::default())?
        .ok_or("build requires a package with a fret.toml manifest")?;
    let catalog = files.catalog();
    let mut diagnostics =
        crate::check::project_diagnostics(&project, files.package_roots(), catalog);
    let has_errors = |items: &[fret_tooling::Diagnostic]| {
        items.iter().any(|item| item.severity == Severity::Error)
    };
    if !has_errors(&diagnostics)
        && let Err(error) = project.blueprint().and_then(|blueprint| {
            blueprint
                .map(|blueprint| blueprint.compile(catalog.tags()))
                .transpose()
        })
    {
        diagnostics.extend(check_error_with_file_uris(
            &error,
            "fret.toml",
            &project.source_uris(),
        ));
    }
    for diagnostic in &diagnostics {
        eprintln!("{diagnostic}");
    }
    if has_errors(&diagnostics) {
        return Ok(false);
    }
    if let Some(uri) = &uri
        && !project.matches_entry(uri)
    {
        return Err(
            format!("{uri}: build requires the package entry declared in fret.toml").into(),
        );
    }
    let bytes = project
        .fretb
        .ok_or("this package does not emit a .fretb bundle")?;
    transaction::replace(&output.unwrap_or_else(|| PathBuf::from("ui.fretb")), bytes)?;
    Ok(true)
}
