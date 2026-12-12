use std::{
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
};

use fret_tooling::{
    Diagnostic, Severity,
    catalog::ProjectCatalogError,
    project::{AbiSnapshot, MANIFEST_FILENAME, ProjectCompilation},
};

use crate::{
    CliResult,
    check::{Format, write_diagnostics},
    files::Sources,
    next, set_once, source_option, transaction, utf8, write_output,
};

pub(super) const USAGE: &str = "Usage: fret semver-check <new> --baseline <old> [--format compact|json]
       fret semver-check <old> <new> [--format compact|json]
       fret semver-check <app> (--write-baseline <path> | --emit-snapshot)

App inputs accept package directories, fret.toml, or entry .fret files. A baseline also accepts snapshot JSON.
Relative input and snapshot paths are resolved from --root when supplied.
Package sources accept --root <dir>, --package @org/pkg=<dir>, --builtin, and --catalog <path>.";

struct Options {
    baseline: Option<PathBuf>,
    candidate: PathBuf,
    output: Option<PathBuf>,
    emit: bool,
    format: Format,
    sources: Sources,
}

fn parse_args(mut args: impl Iterator<Item = OsString>) -> CliResult<Option<Options>> {
    let mut inputs = Vec::new();
    let mut baseline = None;
    let mut output = None;
    let mut emit = None;
    let mut format = None;
    let mut sources = Sources::default();
    while let Some(arg) = args.next() {
        let mut values = args.by_ref().take_while(|value| {
            !value.is_empty() && !value.as_encoded_bytes().starts_with(b"--") && value != "-h"
        });
        match arg.to_str() {
            Some("-h" | "--help") => return Ok(None),
            Some("--baseline") => set_once(
                &mut baseline,
                PathBuf::from(next(&mut values, &arg)?),
                "--baseline",
            )?,
            Some("--write-baseline") => set_once(
                &mut output,
                PathBuf::from(next(&mut values, &arg)?),
                "--write-baseline",
            )?,
            Some("--emit-snapshot") => set_once(&mut emit, (), "--emit-snapshot")?,
            Some("--format") => {
                let value = utf8(next(&mut values, &arg)?)?;
                let selected = match value.as_str() {
                    "compact" => Format::Compact,
                    "json" => Format::Json,
                    _ => return Err(format!("unknown format {value:?}").into()),
                };
                set_once(&mut format, selected, "--format")?;
            }
            Some("--builtin") if sources.builtin => return Err("duplicate --builtin".into()),
            Some("--root" | "--package" | "--builtin" | "--catalog") => {
                source_option(&mut sources, &arg, &mut values)?
            }
            Some(flag) if flag.starts_with('-') => {
                return Err(format!("unknown option {flag:?}").into());
            }
            _ => inputs.push(PathBuf::from(arg)),
        }
    }
    let (baseline, candidate) = match (inputs.as_slice(), baseline.as_deref()) {
        ([old, new], None) => (Some(old.as_path()), new),
        ([new], old) if old.is_some() || emit.is_some() || output.is_some() => (old, new),
        _ => return Err(format!("invalid input combination\n{USAGE}").into()),
    };
    let root = sources.project_root();
    Ok(Some(Options {
        baseline: baseline.map(|path| root.join(path)),
        candidate: root.join(candidate),
        output: output.map(|path| root.join(path)),
        emit: emit.is_some(),
        format: format.unwrap_or(Format::Compact),
        sources,
    }))
}

pub(super) fn run(args: impl Iterator<Item = OsString>) -> CliResult<bool> {
    let args: Vec<_> = args.collect();
    let error_format = if args
        .windows(2)
        .any(|pair| pair[0] == "--format" && pair[1] == "json")
    {
        Format::Json
    } else {
        Format::Compact
    };
    let Options {
        baseline,
        candidate,
        output,
        emit,
        format,
        sources,
    } = match parse_args(args.into_iter()) {
        Ok(Some(options)) => options,
        Ok(None) => {
            println!("{USAGE}");
            return Ok(true);
        }
        Err(error) => {
            let diagnostic = operation_error(
                Path::new("<arguments>"),
                "cli.invalid-arguments",
                error.to_string(),
            );
            write_diagnostics(error_format, &[diagnostic], false)?;
            return Ok(false);
        }
    };
    let mut diagnostics = Vec::new();
    let old = baseline
        .as_deref()
        .and_then(|path| read_baseline(&sources, path, &mut diagnostics));
    let candidate = compile_app(&sources, &candidate, &mut diagnostics);
    if let (Some(old), Some(project)) = (&old, &candidate) {
        diagnostics.extend(project.diff_abi(old).into_iter().flatten());
    }
    let mut payload = None;
    if !has_errors(&diagnostics)
        && (emit || output.is_some())
        && let Some(snapshot) = candidate.and_then(|project| project.abi)
    {
        match write_snapshot(&snapshot, output.as_deref()) {
            Ok(json) if emit => payload = Some(json),
            Ok(_) => {}
            Err(error) => diagnostics.push(operation_error(
                output.as_deref().unwrap_or_else(|| Path::new("<stdout>")),
                "E608",
                format!("could not write ABI snapshot: {error}"),
            )),
        }
    }
    write_diagnostics(format, &diagnostics, payload.is_some())?;
    if let Some(json) = payload {
        write_output(None, &json)?;
    }
    Ok(!has_errors(&diagnostics))
}

fn write_snapshot(snapshot: &AbiSnapshot, output: Option<&Path>) -> CliResult<String> {
    let mut json = serde_json::to_string_pretty(snapshot)?;
    json.push('\n');
    if let Some(path) = output {
        transaction::replace(path, json.as_bytes().to_vec())?;
    }
    Ok(json)
}

fn read_baseline(
    sources: &Sources,
    path: &Path,
    diagnostics: &mut Vec<Diagnostic>,
) -> Option<AbiSnapshot> {
    if !path.is_dir()
        && (path.extension().is_some_and(|ext| ext == "json")
            || (path.is_file() && !is_package_file(path)))
    {
        let snapshot = fs::read(path)
            .map_err(|error| format!("could not read ABI snapshot: {error}"))
            .and_then(|bytes| {
                serde_json::from_slice(&bytes)
                    .map_err(|error| format!("invalid ABI snapshot: {error}"))
            });
        match snapshot {
            Ok(snapshot) => Some(snapshot),
            Err(message) => {
                diagnostics.push(operation_error(path, "E608", message));
                None
            }
        }
    } else {
        compile_app(sources, path, diagnostics).and_then(|project| project.abi)
    }
}

fn compile_app(
    sources: &Sources,
    input: &Path,
    diagnostics: &mut Vec<Diagnostic>,
) -> Option<ProjectCompilation> {
    match load_app(sources, input) {
        Ok(mut project) => {
            let succeeded = !has_errors(&project.diagnostics);
            diagnostics.append(&mut project.diagnostics);
            succeeded.then_some(project)
        }
        Err(error) => {
            diagnostics.push(match error.downcast::<ProjectCatalogError>() {
                Ok(error) => error.diagnostic(&error.path.to_string_lossy()),
                Err(error) => operation_error(input, "E601", error.to_string()),
            });
            None
        }
    }
}

fn load_app(sources: &Sources, input: &Path) -> CliResult<ProjectCompilation> {
    let path = std::path::absolute(input)?;
    let metadata =
        fs::metadata(&path).map_err(|error| format!("could not read App input: {error}"))?;
    let explicit_manifest = if metadata.is_dir() {
        let manifest = path.join(MANIFEST_FILENAME);
        if !manifest.is_file() {
            return Err("App directory must contain its own fret.toml".into());
        }
        Some(manifest)
    } else if metadata.is_file()
        && path
            .file_name()
            .is_some_and(|name| name == MANIFEST_FILENAME)
    {
        Some(path.clone())
    } else if metadata.is_file() && path.extension().is_some_and(|ext| ext == "fret") {
        None
    } else {
        return Err(
            "semver-check requires an App directory, fret.toml, or an entry .fret file".into(),
        );
    };
    let (files, _) = sources.resolve(&path)?;
    let manifest = files
        .manifest_path()
        .ok_or("no fret.toml found for App input")?;
    if let Some(explicit) = explicit_manifest
        && manifest.canonicalize()? != explicit.canonicalize()?
    {
        return Err("the resolved fret.toml does not match the explicit App input".into());
    }
    let project = files
        .compile_target(&[], &Default::default())?
        .ok_or("could not compile the specified App package")?;
    if !has_errors(&project.diagnostics)
        && (project.abi.is_none()
            || metadata.is_file()
                && path.extension().is_some_and(|ext| ext == "fret")
                && !project.matches_entry(&files.project_uri(&path)?))
    {
        return Err("semver-check requires an App package or its declared entry".into());
    }
    Ok(project)
}

fn operation_error(path: &Path, code: &'static str, message: String) -> Diagnostic {
    let mut diagnostic = Diagnostic::unresolved(&path.to_string_lossy(), message);
    diagnostic.code = code;
    diagnostic
}

fn is_package_file(path: &Path) -> bool {
    path.extension().is_some_and(|ext| ext == "fret")
        || path
            .file_name()
            .is_some_and(|name| name == MANIFEST_FILENAME)
}

fn has_errors(diagnostics: &[Diagnostic]) -> bool {
    diagnostics
        .iter()
        .any(|item| item.severity == Severity::Error)
}
