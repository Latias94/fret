mod verify;

use std::{
    collections::BTreeMap,
    ffi::OsString,
    io::{self, Write},
    path::{Path, PathBuf},
};

use fret_data::asset::{
    AssetBytes, AssetProvider, AssetRef, AssetStatus, AssetUri, LoadOutcome, PackageRoots,
    load_blueprint,
};
use fret_tooling::{
    DocumentIndex, SourceOverlay,
    catalog::TagScope,
    context_pack::{ContextPack, context_pack},
    machine_fix::{MACHINE_FIX_SCHEMA_VERSION, MachineFixDiagnostic, machine_fix_diagnostics},
    semantic::Projection,
    stress::StressVariant,
};
use serde::Serialize;
use serde_json::{Value, json};

use crate::{
    CliResult,
    files::Sources,
    next,
    preview::{self, PreviewOptions, PreviewTheme},
    set_once, source_option, utf8,
};

pub(super) use verify::{USAGE as VERIFY_USAGE, VerifyArgs, execute as verify, run as verify_run};

pub(super) const CONTEXT_USAGE: &str = "Usage: fret context-pack [<tag|template|token> ...] \
[--source <entry.fret>] [--root <dir>] [--package @org/pkg=<dir>]... [--catalog <path>] [--format human|json]";
pub(super) const FIXES_USAGE: &str = "Usage: fret fixes <entry.fret> \
[--root <dir>] [--package @org/pkg=<dir>]... [--catalog <path>] [--format human|json]";
pub(super) const STRESS_USAGE: &str = "Usage: fret stress <entry.fret> [--entry <component>] \
[--size <width>x<height>] [--trace] [--root <dir>] [--package @org/pkg=<dir>]... [--catalog <path>] [--format human|json]";

pub(super) fn context_run(mut args: impl Iterator<Item = OsString>) -> CliResult<bool> {
    let mut targets = Vec::new();
    let mut sources = builtin_sources();
    let mut input = None;
    let mut json_format = false;
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("-h" | "--help") => {
                println!("{CONTEXT_USAGE}");
                return Ok(true);
            }
            Some("--source") => set_once(
                &mut input,
                PathBuf::from(next(&mut args, &arg)?),
                "--source",
            )?,
            Some("--format") => json_format = json_output(&mut args, &arg)?,
            Some("--root" | "--package" | "--builtin" | "--catalog") => {
                source_option(&mut sources, &arg, &mut args)?;
            }
            Some(flag) if flag.starts_with('-') => {
                return Err(format!("unknown option {arg:?}").into());
            }
            _ => targets.push(utf8(arg)?),
        }
    }
    let pack = context(&targets, input.as_deref(), &sources)?;
    if json_format {
        println!("{}", pack.to_json()?);
    } else {
        print!("{}", pack.to_text());
    }
    Ok(true)
}

pub(super) fn context(
    targets: &[String],
    input: Option<&Path>,
    sources: &Sources,
) -> CliResult<ContextPack> {
    let (files, path) = sources.resolve(input.unwrap_or_else(|| sources.project_root()))?;
    let catalog = files.catalog().descriptors();
    let targets: Vec<_> = targets.iter().map(String::as_str).collect();
    if input.is_none() {
        return Ok(context_pack(catalog, &targets, &[]));
    }
    if let Some(package) = files.compile_target(&[files.project_uri(&path)?], &BTreeMap::new())? {
        if let Some(issue) = package
            .diagnostics
            .iter()
            .find(|item| item.severity == fret_tooling::Severity::Error)
        {
            return Err(issue.to_string().into());
        }
        return Ok(context_pack(
            catalog,
            &targets,
            &package.blueprint()?.iter().collect::<Vec<_>>(),
        ));
    };
    let uri = files.project_uri(&path)?;
    let mut provider = files.provider()?;
    let LoadOutcome::Ready(blueprint) = load_blueprint(&mut *provider, &uri)? else {
        return Err("waiting for an imported asset".into());
    };
    Ok(context_pack(catalog, &targets, &[&blueprint]))
}

pub(super) fn fixes_run(mut args: impl Iterator<Item = OsString>) -> CliResult<bool> {
    let mut sources = builtin_sources();
    let mut input = None;
    let mut json_format = false;
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("-h" | "--help") => {
                println!("{FIXES_USAGE}");
                return Ok(true);
            }
            Some("--format") => json_format = json_output(&mut args, &arg)?,
            Some("--root" | "--package" | "--builtin" | "--catalog") => {
                source_option(&mut sources, &arg, &mut args)?;
            }
            Some(flag) if flag.starts_with('-') => {
                return Err(format!("unknown option {arg:?}").into());
            }
            _ => set_once(&mut input, PathBuf::from(arg), "input")?,
        }
    }
    let result = fixes(&input.ok_or(FIXES_USAGE)?, &sources)?;
    if json_format {
        print_json(&result)?;
    } else {
        for record in result["diagnostics"].as_array().into_iter().flatten() {
            println!(
                "{} [{}] {} — {}",
                record["uri"].as_str().unwrap_or_default(),
                record["code"].as_str().unwrap_or_default(),
                record["message"].as_str().unwrap_or_default(),
                record["fix"].as_str().unwrap_or_default()
            );
        }
    }
    Ok(true)
}

pub(super) fn fixes(input: &Path, sources: &Sources) -> CliResult<Value> {
    let (files, path) = sources.resolve(input)?;
    let uri = files.project_uri(&path)?;
    let mut provider = files.provider()?;
    let mut evidence = ReadSet::new(&mut *provider);
    let package = files.compile_target(std::slice::from_ref(&uri), &BTreeMap::new())?;
    let indexes: Vec<_> = if let Some(package) = &package {
        package
            .sources
            .values()
            .map(|source| DocumentIndex::new(source.uri(), source.text()))
            .collect()
    } else {
        let original = load_blueprint(&mut evidence, &uri);
        if let Some(status) = evidence.assets.get(uri.as_str())
            && !matches!(status, AssetStatus::Ready { .. })
            && let Err(error) = original
        {
            return Err(error.into());
        }
        evidence
            .assets
            .iter()
            .filter_map(|(name, status)| match status {
                AssetStatus::Ready { bytes, .. } if name.ends_with(".fret") => Some(
                    DocumentIndex::new(name, std::str::from_utf8(bytes.as_ref()).ok()?),
                ),
                _ => None,
            })
            .collect()
    };
    let catalog = files.catalog().descriptors();
    let projections: Vec<_> = indexes
        .iter()
        .map(|index| Projection {
            index,
            imports: index
                .imports()
                .iter()
                .filter_map(|import| {
                    let from = AssetUri::new(index.uri()).ok()?;
                    let target = evidence
                        .package_roots()
                        .resolve_ref(&from, &AssetRef::new(&import.path).ok()?)
                        .ok()?;
                    Some((import.path.clone(), target.to_string()))
                })
                .collect(),
        })
        .collect();
    let mut diagnostics = Vec::<MachineFixDiagnostic>::new();
    for projection in &projections {
        let scope = TagScope::for_document(projection.index, catalog, |path| {
            AssetUri::new(projection.imports.get(path)?).ok()
        });
        diagnostics.extend(machine_fix_diagnostics(
            projection,
            &projections,
            catalog,
            &scope,
            |candidate| {
                let drafts = BTreeMap::from([(candidate.uri().to_owned(), candidate.clone())]);
                match files.compile_target(std::slice::from_ref(&uri), &drafts) {
                    Ok(Some(proposed)) => {
                        return proposed
                            .diagnostics
                            .iter()
                            .all(|item| item.severity != fret_tooling::Severity::Error);
                    }
                    Ok(None) => {}
                    Err(_) => return false,
                }
                let mut overlay = SourceOverlay {
                    provider: &mut evidence,
                    sources: &drafts,
                };
                let Ok(LoadOutcome::Ready(blueprint)) = load_blueprint(&mut overlay, &uri) else {
                    return false;
                };
                let (_, diagnostics) =
                    crate::check::inspect_blueprint(&blueprint, &mut overlay, files.catalog());
                diagnostics
                    .iter()
                    .all(|item| item.severity != fret_tooling::Severity::Error)
            },
        ));
    }
    Ok(json!({"schema_version": MACHINE_FIX_SCHEMA_VERSION, "diagnostics": diagnostics}))
}

pub(super) fn stress_run(mut args: impl Iterator<Item = OsString>) -> CliResult<bool> {
    let mut sources = builtin_sources();
    let mut input = None;
    let mut json_format = false;
    let mut options = PreviewOptions::default();
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("-h" | "--help") => {
                println!("{STRESS_USAGE}");
                return Ok(true);
            }
            Some("--format") => json_format = json_output(&mut args, &arg)?,
            Some("--trace") => options.trace = true,
            Some("--entry") => {
                set_once(&mut options.entry, utf8(next(&mut args, &arg)?)?, "--entry")?
            }
            Some("--size") => options.size = preview::logical_size(&utf8(next(&mut args, &arg)?)?)?,
            Some("--root" | "--package" | "--builtin" | "--catalog") => {
                source_option(&mut sources, &arg, &mut args)?;
            }
            Some(flag) if flag.starts_with('-') => {
                return Err(format!("unknown option {arg:?}").into());
            }
            _ => set_once(&mut input, PathBuf::from(arg), "input")?,
        }
    }
    let (success, mut results) = stress(&input.ok_or(STRESS_USAGE)?, &sources, &options)?;
    if json_format {
        print_json(&json!({"schema_version": 1, "success": success, "fixtures": results}))?;
    } else {
        let mut stdout = io::stdout().lock();
        for result in &mut results {
            writeln!(stdout, "\n{} ({})", result.variant.as_str(), result.status)?;
            result.preview.write_text(&mut stdout)?;
        }
    }
    Ok(success)
}

#[derive(Serialize)]
pub(super) struct StressResult {
    variant: StressVariant,
    status: &'static str,
    preview: preview::PreviewReport,
}

pub(super) fn stress(
    input: &Path,
    sources: &Sources,
    options: &PreviewOptions,
) -> CliResult<(bool, Vec<StressResult>)> {
    let (files, path) = sources.resolve(input)?;
    let uri = files.project_uri(&path)?;
    let mut provider = files.provider()?;
    let mut evidence = ReadSet::new(&mut *provider);
    let package = files.compile_entry(&uri)?;
    let prepared = package
        .as_ref()
        .map(|package| preview::prepare_project(&evidence, &uri, package, files.catalog()));
    let caller = prepared
        .as_ref()
        .and_then(|project| project.stress_fixture(options));
    let prepared_fixture = caller
        .as_ref()
        .map(|(_, _, package)| preview::prepare_project(&evidence, &uri, package, files.catalog()));
    let mut success = true;
    let mut results = Vec::new();
    for variant in StressVariant::ALL {
        let options = PreviewOptions {
            entry: caller
                .as_ref()
                .map(|(_, entry, _)| entry.clone())
                .or_else(|| options.entry.clone()),
            theme: if variant.high_contrast() {
                PreviewTheme::HighContrast
            } else {
                PreviewTheme::Dark
            },
            rtl: variant.rtl(),
            text_scale: variant.text_scale(),
            stress_variant: Some(variant),
            backend: preview::PreviewBackend::Cpu,
            png: false,
            audit: true,
            overlay: false,
            catalog: files.catalog().clone(),
            ..options.clone()
        };
        let mut preview = if let Some(package) = prepared_fixture.as_ref().or(prepared.as_ref()) {
            package.render(&options)?
        } else {
            preview::preview_uri(&mut evidence, &uri, &options)?
        }
        .report;
        if let Some((entry, _, _)) = &caller {
            preview.set_entry(entry);
        }
        let status = if preview.has_failures() {
            success = false;
            "failed"
        } else if preview.has_runtime_limits() || preview.pixels_limited() {
            "limited"
        } else {
            "passed"
        };
        results.push(StressResult {
            variant,
            status,
            preview,
        });
    }
    Ok((success, results))
}

fn builtin_sources() -> Sources {
    Sources {
        builtin: true,
        ..Sources::default()
    }
}

fn json_output(args: &mut impl Iterator<Item = OsString>, flag: &OsString) -> CliResult<bool> {
    match utf8(next(args, flag)?)?.as_str() {
        "human" => Ok(false),
        "json" => Ok(true),
        _ => Err("expected --format human or json".into()),
    }
}

fn print_json(output: &impl Serialize) -> CliResult<()> {
    let mut stdout = io::stdout().lock();
    serde_json::to_writer(&mut stdout, output)?;
    writeln!(stdout)?;
    Ok(())
}

pub(super) struct ReadSet<'a> {
    provider: &'a mut dyn AssetProvider,
    pub(super) assets: BTreeMap<String, AssetStatus>,
}

impl<'a> ReadSet<'a> {
    pub(super) fn new(provider: &'a mut dyn AssetProvider) -> Self {
        Self {
            provider,
            assets: BTreeMap::new(),
        }
    }

    pub(super) fn digest(&self, files: &crate::files::Files) -> String {
        let inputs = self
            .assets
            .iter()
            .map(|(name, status)| {
                let origin = match status {
                    AssetStatus::Ready {
                        bytes: AssetBytes::Static(_),
                        ..
                    } => Some("embedded".to_owned()),
                    AssetStatus::Ready { .. } => AssetUri::new(name)
                        .ok()
                        .and_then(|uri| files.disk_path(&uri))
                        .and_then(|path| path.canonicalize().ok())
                        .map(|path| fret_tooling::sha256(path.as_os_str().as_encoded_bytes())),
                    _ => None,
                };
                let (kind, detail) = match status {
                    AssetStatus::Ready { bytes, .. } => {
                        ("ready", fret_tooling::sha256(bytes.as_ref()))
                    }
                    AssetStatus::NotFound => ("missing", String::new()),
                    AssetStatus::Pending => ("pending", String::new()),
                    AssetStatus::Error(error) => ("error", error.to_string()),
                };
                (name, origin, kind, detail)
            })
            .collect::<Vec<_>>();
        fret_tooling::sha256(&serde_json::to_vec(&inputs).expect("inputs are JSON serializable"))
    }

    pub(super) fn replay(&mut self, names: impl IntoIterator<Item = impl AsRef<str>>) {
        for name in names {
            self.fetch(name.as_ref());
        }
    }
}

impl AssetProvider for ReadSet<'_> {
    fn package_roots(&self) -> &PackageRoots {
        self.provider.package_roots()
    }

    fn supports_scheme(&self, scheme: &str) -> bool {
        self.provider.supports_scheme(scheme)
    }

    fn companion_palette_candidates(&self, package: &str) -> Vec<AssetUri> {
        self.provider.companion_palette_candidates(package)
    }

    fn fetch(&mut self, uri: &str) -> AssetStatus {
        self.assets
            .entry(uri.to_owned())
            .or_insert_with(|| self.provider.fetch(uri))
            .clone()
    }

    fn revision(&self, uri: &str) -> Option<u64> {
        match self.assets.get(uri) {
            Some(AssetStatus::Ready { rev, .. }) => Some(*rev),
            Some(_) => None,
            None => self.provider.revision(uri),
        }
    }
}
