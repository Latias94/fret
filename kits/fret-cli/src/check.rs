use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

use fret_data::{
    asset::{AssetProvider, AssetUri, LoadOutcome, load_blueprint},
    patch::CustomTagSpec,
};
use fret_tooling::{
    Diagnostic, ProjectSchema, Severity, Source, SourceOverlay, apply_fixes, check_blueprint,
    check_error,
};

use crate::{
    CliResult,
    files::{Files, Sources, read_source},
    transaction::{Write, publish, workspace_path},
    write_output,
};

#[derive(Debug, Default, Clone, Copy)]
pub(super) enum Format {
    #[default]
    Human,
    Compact,
    Json,
}

impl Format {
    pub fn parse(value: &str) -> CliResult<Self> {
        match value {
            "human" => Ok(Self::Human),
            "compact" => Ok(Self::Compact),
            "json" => Ok(Self::Json),
            _ => Err(format!("unknown format {value:?}").into()),
        }
    }
}

#[derive(Debug, Default)]
pub(super) struct Options {
    pub format: Format,
    pub deny_warnings: bool,
    pub schema_output: Option<Option<PathBuf>>,
    pub fix: bool,
}

#[derive(Debug)]
pub(super) struct Report {
    pub diagnostics: Vec<Diagnostic>,
    pub schema: Option<ProjectSchema>,
}

impl Report {
    pub fn successful(&self, deny_warnings: bool) -> bool {
        !self
            .diagnostics
            .iter()
            .any(|diagnostic| deny_warnings || diagnostic.severity == Severity::Error)
    }
}

pub(super) fn run(
    input: &Path,
    sources: &Sources,
    tags: &[CustomTagSpec],
    entry: Option<&str>,
    options: Options,
) -> CliResult<bool> {
    let (mut files, path) = sources.resolve(input)?;
    let (uris, project) = files.project_uris(&path)?;
    let mut provider = files.provider()?;
    let report = if options.fix {
        fix(
            &files,
            &mut *provider,
            &uris,
            project,
            tags,
            entry,
            &options,
        )?
    } else {
        inspect(
            &mut *provider,
            &uris,
            project,
            tags,
            entry,
            options.schema_output.is_some(),
        )?
    };
    let success = report.successful(options.deny_warnings);
    let schema_stdout = success && matches!(options.schema_output, Some(None));
    match options.format {
        Format::Human => {
            for item in &report.diagnostics {
                eprintln!("{item}");
            }
        }
        Format::Compact => {
            for item in &report.diagnostics {
                if schema_stdout {
                    eprintln!("{}", item.compact());
                } else {
                    println!("{}", item.compact());
                }
            }
        }
        Format::Json => {
            let output = Diagnostic::render_json(&report.diagnostics)?;
            if !schema_stdout {
                println!("{output}");
            } else if !report.diagnostics.is_empty() {
                eprintln!("{output}");
            }
        }
    }
    if success && let (Some(file), Some(schema)) = (options.schema_output, report.schema) {
        write_output(file.as_deref(), &schema.to_json()?)?;
    }
    Ok(success)
}

pub(super) fn inspect(
    provider: &mut dyn AssetProvider,
    uris: &[AssetUri],
    project: bool,
    tags: &[CustomTagSpec],
    entry: Option<&str>,
    schema: bool,
) -> CliResult<Report> {
    let mut candidates = BTreeMap::new();
    let mut imported = BTreeSet::new();
    let mut diagnostics = Vec::new();
    for uri in uris {
        if project && imported.contains(uri.as_str()) {
            continue;
        }
        match load_blueprint(provider, uri) {
            Ok(LoadOutcome::Ready(blueprint)) => {
                let files: BTreeSet<_> = blueprint
                    .declarations
                    .iter()
                    .map(|node| node.span.file_id)
                    .collect();
                for dep in blueprint
                    .dependencies
                    .iter()
                    .filter(|dep| dep.file_id != 0 && files.contains(&dep.file_id))
                {
                    imported.insert(dep.uri.as_str().to_owned());
                    candidates.remove(dep.uri.as_str());
                }
                candidates.insert(uri.as_str(), blueprint);
            }
            Ok(LoadOutcome::Pending { .. }) => diagnostics.push(Diagnostic::unresolved(
                uri.as_str(),
                "waiting for an imported asset",
            )),
            Err(error) => diagnostics.extend(check_error(&error, uri.as_str(), tags)),
        }
    }
    let mut schema = schema.then(|| ProjectSchema::new(tags));
    let mut entry_found = entry.is_none();
    for (uri, blueprint) in candidates {
        let (compiled, items) = check_blueprint(&blueprint, provider, tags);
        diagnostics.extend(items);
        let Some(compiled) = compiled else {
            continue;
        };
        if let Some(entry) = entry {
            match compiled.manifest(entry) {
                Ok(manifest) => {
                    entry_found = true;
                    if let Some(schema) = &mut schema {
                        schema.add(&blueprint, &manifest);
                    }
                    continue;
                }
                Err(error) if !project => diagnostics.extend(check_error(&error, uri, tags)),
                Err(_) => {}
            }
        }
        if let Some(schema) = &mut schema {
            schema.add(&blueprint, &compiled.manifest_all()?);
        }
    }
    if !entry_found
        && !diagnostics
            .iter()
            .any(|item| item.severity == Severity::Error)
        && let Some(entry) = entry
    {
        let uri = uris.first().map_or("<entry>", AssetUri::as_str);
        diagnostics.push(Diagnostic::unresolved(
            uri,
            format!("unknown template `{entry}`"),
        ));
    }
    diagnostics.sort_by(|a, b| {
        (&a.uri, a.span, a.severity, a.code, &a.message)
            .cmp(&(&b.uri, b.span, b.severity, b.code, &b.message))
    });
    diagnostics.dedup();
    Ok(Report {
        diagnostics,
        schema,
    })
}

fn fix(
    files: &Files,
    provider: &mut dyn AssetProvider,
    uris: &[AssetUri],
    project: bool,
    tags: &[CustomTagSpec],
    entry: Option<&str>,
    options: &Options,
) -> CliResult<Report> {
    let root = files.root();
    let mut originals = BTreeMap::new();
    let mut overlay = BTreeMap::<String, Source>::new();
    let mut applied = BTreeSet::new();
    let mut original_report = None;
    let report = loop {
        let mut provider = SourceOverlay {
            provider,
            sources: &overlay,
        };
        let report = inspect(
            &mut provider,
            uris,
            project,
            tags,
            entry,
            options.schema_output.is_some(),
        )?;
        let mut edits = BTreeMap::<_, Vec<_>>::new();
        for item in report
            .diagnostics
            .iter()
            .filter(|item| !item.edits.is_empty())
        {
            edits
                .entry(item.uri.clone())
                .or_default()
                .push(item.clone());
        }
        let mut changed = false;
        for (uri, edits) in edits {
            let Some(path) = files
                .disk_path(&AssetUri::new(&uri)?)
                .filter(|path| path.starts_with(root))
            else {
                continue;
            };
            let path = workspace_path(root, &path)?;
            let source = if let Some(source) = overlay.get(&uri) {
                source.clone()
            } else {
                let text = String::from_utf8(read_source(root, &path)?)?;
                let source = Source::new(&uri, text);
                originals.insert(uri.clone(), (path, source.clone()));
                source
            };
            if !applied.insert((uri.clone(), source.version().to_owned())) {
                return Err(
                    format!("{uri}: automatic fixes repeated for the same source version").into(),
                );
            }
            overlay.insert(uri, apply_fixes(&source, &edits)?);
            changed = true;
        }
        if !changed {
            if !report.successful(options.deny_warnings) {
                // Every returned span and version must describe the files still on disk.
                return Ok(original_report.unwrap_or(report));
            }
            break report;
        }
        if original_report.is_none() {
            original_report = Some(report);
        }
    };
    let writes = overlay
        .into_iter()
        .filter_map(|(uri, edited)| {
            let (path, original) = originals.remove(&uri)?;
            (original != edited).then(|| Write {
                path,
                before: Some(original.text().as_bytes().to_vec()),
                after: edited.text().as_bytes().to_vec(),
            })
        })
        .collect::<Vec<_>>();
    if !writes.is_empty() {
        publish(root, writes)?;
    }
    Ok(report)
}
