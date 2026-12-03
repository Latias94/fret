#![forbid(unsafe_code)]

mod check;
mod files;
mod l10n;

use std::{
    env,
    error::Error,
    ffi::OsString,
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    process::ExitCode,
};

use fret_bindgen::{Options, generate_with_provider};
use fret_cli::dtcg;
use fret_data::patch::CustomTagSpec;

use files::Sources;

type CliResult<T> = Result<T, Box<dyn Error>>;

const BINDGEN_USAGE: &str = "<source.fret> [-o <bindings.rs>] [--root <dir>] \
[--package @org/pkg=<dir>]... [--builtin] [--base-controls] [--entry <template>] [--module <identifier>] \
[--path-type <path=RustType>] [--path-name <path=identifier>] [--action-name <action=identifier>]";
const CHECK_USAGE: &str = "Usage: fret check <source.fret|dir> [--root <dir>] \
[--package @org/pkg=<dir>]... [--builtin] [--base-controls] [--entry <template>] [--deny-warnings] [--schema-json [out.json]]";
const TOKENS_USAGE: &str = "Usage: fret tokens dtcg-to-fret <input> [-o <output>] [--theme <name>]
       fret tokens fret-to-dtcg <input> [-o <output>] [--theme <name>] \
[--root <dir>] [--package @org/pkg=<dir>]... [--builtin]";

fn main() -> ExitCode {
    let mut args = env::args_os().skip(1);
    let result = match args.next().as_deref().and_then(|arg| arg.to_str()) {
        Some("bindgen") => source_command(args, false),
        Some("check") => source_command(args, true),
        Some("tokens") => tokens_command(args),
        Some("l10n") => l10n::run(args),
        Some("-h" | "--help") => {
            print_help();
            Ok(true)
        }
        None => {
            print_help();
            Ok(false)
        }
        Some(command) => Err(format!("unknown command {command:?}").into()),
    };
    match result {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(error) => {
            eprintln!("fret: {error}");
            ExitCode::FAILURE
        }
    }
}

fn print_help() {
    println!(
        "Usage: fret <bindgen|check|tokens|l10n> ...\n\nUsage: fret bindgen {BINDGEN_USAGE}\n{CHECK_USAGE}\n{TOKENS_USAGE}\n{}",
        l10n::USAGE
    );
}

fn source_command(args: impl Iterator<Item = OsString>, check: bool) -> CliResult<bool> {
    let usage = if check {
        CHECK_USAGE.to_owned()
    } else {
        format!("Usage: fret bindgen {BINDGEN_USAGE}")
    };
    let mut args = args.peekable();
    let mut input = None;
    let mut output = None;
    let mut sources = Sources::default();
    let mut options = Options {
        custom_tags: standard_tags(),
        ..Options::default()
    };
    let mut deny_warnings = false;
    let mut schema = None;
    while let Some(arg) = args.next() {
        let flag = arg.to_str();
        match flag {
            Some("-h" | "--help") => {
                println!("{usage}");
                return Ok(true);
            }
            Some("-o" | "--output") if !check => set_once(
                &mut output,
                PathBuf::from(next(&mut args, &arg)?),
                "--output",
            )?,
            Some("--root" | "--package" | "--builtin") => {
                source_option(&mut sources, &arg, &mut args)?;
            }
            Some("--base-controls") => options.custom_tags = fret_base::CONTROL_TAGS.to_vec(),
            Some("--entry") => {
                set_once(&mut options.entry, utf8(next(&mut args, &arg)?)?, "--entry")?
            }
            Some("--module") if !check => set_once(
                &mut options.module,
                utf8(next(&mut args, &arg)?)?,
                "--module",
            )?,
            Some("--path-type" | "--path-name" | "--action-name") if !check => {
                let overrides = match flag {
                    Some("--path-type") => &mut options.path_types,
                    Some("--path-name") => &mut options.path_names,
                    _ => &mut options.action_names,
                };
                let pair = utf8(next(&mut args, &arg)?)?;
                let (name, value) = pair
                    .split_once('=')
                    .ok_or("expected a name=value override")?;
                if overrides
                    .insert(name.to_owned(), value.to_owned())
                    .is_some()
                {
                    return Err(format!("duplicate override for {name:?}").into());
                }
            }
            Some("--deny-warnings") if check => deny_warnings = true,
            Some("--schema-json") if check => {
                let file = if args.peek().is_some_and(|arg| {
                    !arg.to_str().is_some_and(|arg| arg.starts_with('-'))
                        && (input.is_some()
                            || Path::new(arg).extension().is_some_and(|ext| ext == "json"))
                }) {
                    args.next().map(PathBuf::from)
                } else {
                    None
                };
                set_once(&mut schema, file, "--schema-json")?;
            }
            Some(flag) if flag.starts_with('-') => {
                return Err(format!("unknown option {flag:?}").into());
            }
            _ => set_once(&mut input, PathBuf::from(arg), "input")?,
        }
    }
    let input = input.ok_or(usage)?;
    if check {
        check::run(&input, &sources, &options, deny_warnings, schema)
    } else {
        let (files, input) = sources.resolve(&input)?;
        let uri = files.project_uri(&input)?;
        let mut provider = files.into_provider()?;
        let generated = generate_with_provider(&mut *provider, &uri, &options)?
            .ok_or("waiting for an imported asset")?;
        write_output(output.as_deref(), &generated.code)?;
        Ok(true)
    }
}

fn standard_tags() -> Vec<CustomTagSpec> {
    fret_base::CONTROL_TAGS
        .iter()
        .copied()
        .chain([
            fret_table::DATA_TABLE_TAG,
            fret_grid::DATA_GRID_TAG,
            fret_inspector::InspectorParts::TAG_SPEC,
            fret_inspector::color::ColorPickerParts::tag("hdr_color_picker"),
            fret_inspector::asset::ASSET_PICKER_TAG,
        ])
        .chain(fret_devtools::DevToolsParts::TAGS.iter().copied())
        .collect()
}

fn tokens_command(mut args: impl Iterator<Item = OsString>) -> CliResult<bool> {
    let command = args.next().ok_or(TOKENS_USAGE)?;
    let exporting = match command.to_str() {
        Some("dtcg-to-fret") => false,
        Some("fret-to-dtcg") => true,
        Some("-h" | "--help") => {
            println!("{TOKENS_USAGE}");
            return Ok(true);
        }
        _ => return Err(format!("unknown tokens conversion {command:?}\n{TOKENS_USAGE}").into()),
    };
    let mut input = None;
    let mut output = None;
    let mut theme = None;
    let mut sources = Sources::default();
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("-h" | "--help") => {
                println!("{TOKENS_USAGE}");
                return Ok(true);
            }
            Some("-o" | "--output") => set_once(
                &mut output,
                PathBuf::from(next(&mut args, &arg)?),
                "--output",
            )?,
            Some("--theme") => set_once(&mut theme, utf8(next(&mut args, &arg)?)?, "--theme")?,
            Some("--root" | "--package" | "--builtin") if exporting => {
                source_option(&mut sources, &arg, &mut args)?;
            }
            Some(flag) if flag.starts_with('-') => {
                return Err(format!("unknown option {flag:?}").into());
            }
            _ => set_once(&mut input, PathBuf::from(arg), "input")?,
        }
    }
    let path = input.ok_or(TOKENS_USAGE)?;
    let generation = if exporting {
        let (files, input) = sources.resolve(&path)?;
        let uri = files.project_uri(&input)?;
        let mut provider = files.into_provider()?;
        dtcg::fret_to_dtcg_with_provider(&mut *provider, &uri, theme.as_deref())
    } else {
        dtcg::dtcg_to_fret(&fs::read_to_string(&path)?, theme.as_deref())
    }
    .map_err(|error| format!("{}: {error}", path.display()))?;
    write_output(output.as_deref(), &generation)?;
    Ok(true)
}

fn source_option(
    sources: &mut Sources,
    arg: &OsString,
    args: &mut impl Iterator<Item = OsString>,
) -> CliResult<()> {
    match arg.to_str() {
        Some("--root") => set_once(&mut sources.root, PathBuf::from(next(args, arg)?), "--root")?,
        Some("--package") => {
            let pair = utf8(next(args, arg)?)?;
            let (name, dir) = pair
                .split_once('=')
                .filter(|(_, dir)| !dir.is_empty())
                .ok_or("expected --package @org/pkg=<dir> or @kit=<dir>")?;
            if sources
                .packages
                .insert(name.to_owned(), PathBuf::from(dir))
                .is_some()
            {
                return Err(format!("duplicate package {name:?}").into());
            }
        }
        Some("--builtin") => sources.builtin = true,
        _ => unreachable!("source options are dispatched by the caller"),
    }
    Ok(())
}

fn write_output(path: Option<&Path>, content: &str) -> CliResult<()> {
    match path {
        Some(path) => fs::write(path, content)?,
        None => io::stdout().lock().write_all(content.as_bytes())?,
    }
    Ok(())
}

fn next(args: &mut impl Iterator<Item = OsString>, flag: &OsString) -> CliResult<OsString> {
    args.next()
        .ok_or_else(|| format!("expected a value after {flag:?}").into())
}

fn set_once<T>(slot: &mut Option<T>, value: T, flag: &str) -> CliResult<()> {
    if slot.is_some() {
        return Err(format!("duplicate {flag}").into());
    }
    *slot = Some(value);
    Ok(())
}

fn utf8(value: OsString) -> CliResult<String> {
    value
        .into_string()
        .map_err(|_| "expected a UTF-8 argument".into())
}
