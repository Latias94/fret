mod path;
mod svg;
mod xml;

use std::{
    collections::BTreeSet,
    ffi::OsString,
    fmt::Write as _,
    io,
    path::{Path, PathBuf},
};

use fret_data::parse_blueprint;
use fret_tooling::registry_lock::validate_relative_path;

use crate::{
    CliResult,
    files::{PinnedDirectory, read_source},
    next, set_once,
    transaction::{Write, publish},
    utf8, write_output,
};

pub(super) const USAGE: &str = "Usage: fret icons import <svg-dir> --select <names...> [-o <out>]
Select lowercase SVG file names (optional .svg suffix). Writes a typed Icons schema to stdout by default.
Uses the 0 0 24 24 grid and the centerlines of path, line, circle, rect, polyline, and polygon.
Stroke style and color come from the consuming icon. SVG transforms and stylesheets are unsupported.
Each icon must contain a visible centerline on the grid.";

pub(super) fn run(mut args: impl Iterator<Item = OsString>) -> CliResult<bool> {
    match args.next().as_deref().and_then(|arg| arg.to_str()) {
        Some("import") => {}
        Some("-h" | "--help") => {
            println!("{USAGE}");
            return Ok(true);
        }
        Some(command) => return Err(format!("unknown icons command {command:?}\n{USAGE}").into()),
        None => return Err(USAGE.into()),
    }

    let mut args = args.peekable();
    let mut directory = None;
    let mut selected = None;
    let mut output = None;
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("-h" | "--help") => {
                println!("{USAGE}");
                return Ok(true);
            }
            Some("--select") => {
                let mut names = BTreeSet::new();
                while args
                    .peek()
                    .is_some_and(|arg| !arg.as_encoded_bytes().starts_with(b"-"))
                {
                    let arg = utf8(next(&mut args, &arg)?)?;
                    names.insert(icon_name(&arg)?.to_owned());
                }
                if names.is_empty() {
                    return Err("expected at least one icon name after --select".into());
                }
                set_once(&mut selected, names, "--select")?;
            }
            Some("-o" | "--output" | "--out") => {
                let path = next(&mut args, &arg)?;
                if path.as_encoded_bytes().starts_with(b"-") {
                    return Err(format!("expected an output path after {arg:?}").into());
                }
                set_once(&mut output, PathBuf::from(path), "--output")?;
            }
            Some(flag) if flag.starts_with('-') => {
                return Err(format!("unknown option {flag:?}").into());
            }
            _ => set_once(&mut directory, PathBuf::from(arg), "SVG directory")?,
        }
    }

    let directory = directory.ok_or(USAGE)?;
    let selected = selected.ok_or(USAGE)?;
    let content = import(&PinnedDirectory::new(&directory)?, &selected)?;
    if let Some(output) = output {
        publish_output(&output, content.into_bytes())?;
    } else {
        write_output(None, &content)?;
    }
    Ok(true)
}

fn icon_name(arg: &str) -> CliResult<&str> {
    let name = arg.strip_suffix(".svg").unwrap_or(arg);
    let valid = name.split('-').all(|part| {
        !part.is_empty()
            && part
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
    });
    if !valid || validate_relative_path(&format!("{name}.svg")).is_err() {
        return Err(format!(
            "invalid icon name {arg:?}; expected a portable lowercase SVG file name"
        )
        .into());
    }
    Ok(name)
}

fn import(directory: &PinnedDirectory, names: &BTreeSet<String>) -> CliResult<String> {
    let mut module = String::from("@fret(1)\n\nexport tokens Icons {\n");
    for name in names {
        directory.verify()?;
        let path = directory.path().join(format!("{name}.svg"));
        let load = || -> CliResult<String> {
            if !path.symlink_metadata()?.is_file() {
                return Err("expected a regular file".into());
            }
            let text = String::from_utf8(read_source(directory.path(), &path)?)?;
            Ok(svg::centerline(&text)?)
        };
        let path = load().map_err(|error| format!("{}: {error}", path.display()))?;
        if fret_tooling::syntax::is_value_name(name) {
            writeln!(module, "    {name}: String = \"{path}\"")?;
        } else {
            writeln!(module, "    \"{name}\": String = \"{path}\"")?;
        }
    }
    directory.verify()?;
    module.push_str("}\n");
    parse_blueprint(&module)?.compile(&[])?;
    Ok(module)
}

fn publish_output(path: &Path, after: Vec<u8>) -> CliResult<()> {
    let filename = path.file_name().ok_or("expected an output filename")?;
    let parent = path
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let parent = parent.canonicalize()?;
    let path = parent.join(filename);
    let before = match read_source(&parent, &path) {
        Ok(bytes) => Some(bytes),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(format!("{}: {error}", path.display()).into()),
    };
    publish(
        &parent,
        vec![Write {
            path,
            before,
            after,
        }],
    )
}
