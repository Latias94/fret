use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    fs,
    io::{self, Read},
    path::{Component, Path, PathBuf},
};

use fret_data::{
    SandboxLimits, UiBlueprint,
    asset::{AssetProvider, AssetStatus, AssetUri, LoadOutcome, load_blueprint},
};
use fret_tooling::{
    Source, SourceOverlay,
    catalog::TagScope,
    patch::{
        PatchBatch, PatchImport, PatchPlan, PatchSnapshot, patch_approval,
        preview_patch_impact_with,
    },
    plan_patch,
    project::ProjectCompilation,
    semantic::DocumentIndex,
    sha256,
};
use serde_json::{Value, json};

use crate::{
    CliResult,
    files::{Files, Sources},
    next,
    preview::{self, PreviewOptions},
    set_once, source_option,
    transaction::{Write, publish_checked, workspace_path},
    utf8,
};

pub(super) const USAGE: &str = "Usage: fret patch <entry.fret> [--ops <protocol-2-batch.json|->] [--sandbox|--commit] [--baseline <version>] [--approval <digest>] \\
[--writable <file>]... [--data mock.json] [--preview-out|-o|--output|--out <out.png>] [--format human|json] \\
[--entry <component>] [--root <dir>] [--package @org/pkg=<dir>]... [--builtin] [--catalog <path>]";

#[derive(Debug)]
pub(super) struct Options<'a> {
    pub input: &'a Path,
    pub sources: &'a Sources,
    pub batch: Option<&'a PatchBatch>,
    pub baseline: Option<&'a str>,
    pub approval: Option<&'a str>,
    pub writable: &'a [PathBuf],
    pub commit: bool,
    pub draft: Option<&'a BTreeMap<String, Source>>,
    pub preview: PreviewOptions,
    pub preview_output: Option<&'a Path>,
}

#[derive(Debug)]
pub(super) struct ResultReport {
    pub report: Value,
    pub baseline: String,
    pub success: bool,
    pub sources: BTreeMap<String, Source>,
}

pub(super) fn run(mut args: impl Iterator<Item = OsString>) -> CliResult<bool> {
    let mut input = None;
    let mut ops = None;
    let mut data = None;
    let mut mode = None;
    let mut baseline = None;
    let mut approval = None;
    let mut writable = Vec::new();
    let mut output = None;
    let mut json_format = false;
    let mut sources = Sources {
        builtin: true,
        ..Sources::default()
    };
    let mut preview = PreviewOptions::default();
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("-h" | "--help") => {
                println!("{USAGE}");
                return Ok(true);
            }
            Some("--ops") => set_once(&mut ops, PathBuf::from(next(&mut args, &arg)?), "--ops")?,
            Some("--data") => set_once(&mut data, PathBuf::from(next(&mut args, &arg)?), "--data")?,
            Some("--baseline") => {
                set_once(&mut baseline, utf8(next(&mut args, &arg)?)?, "--baseline")?
            }
            Some("--approval") => {
                set_once(&mut approval, utf8(next(&mut args, &arg)?)?, "--approval")?
            }
            Some("--writable") => writable.push(PathBuf::from(next(&mut args, &arg)?)),
            Some("--sandbox" | "--commit") => set_once(&mut mode, arg == "--commit", "patch mode")?,
            Some("--entry") => {
                set_once(&mut preview.entry, utf8(next(&mut args, &arg)?)?, "--entry")?
            }
            Some("-o" | "--output" | "--out" | "--preview-out") => set_once(
                &mut output,
                PathBuf::from(next(&mut args, &arg)?),
                "--output",
            )?,
            Some("--format") => {
                json_format = match utf8(next(&mut args, &arg)?)?.as_str() {
                    "human" => false,
                    "json" => true,
                    _ => return Err("expected --format human or json".into()),
                }
            }
            Some("--root" | "--package" | "--builtin" | "--catalog") => {
                source_option(&mut sources, &arg, &mut args)?
            }
            Some(flag) if flag.starts_with('-') => {
                return Err(format!("unknown option {flag:?}").into());
            }
            _ => set_once(&mut input, PathBuf::from(arg), "input")?,
        }
    }
    let input = input.ok_or(USAGE)?;
    let batch = ops.as_deref().map(read_ops).transpose()?;
    preview.data = data
        .as_deref()
        .map(|path| -> CliResult<_> {
            Ok(serde_json::from_slice(&read_json(fs::File::open(path)?)?)?)
        })
        .transpose()?;
    preview.png = output.is_some();
    let output = output
        .map(|path| -> CliResult<_> {
            let path = std::path::absolute(path)?;
            if path.extension().is_some_and(|ext| ext == "png")
                && !path
                    .symlink_metadata()
                    .is_ok_and(|metadata| metadata.is_symlink())
            {
                Ok(path)
            } else {
                Err("preview output must be a .png file, with a regular destination".into())
            }
        })
        .transpose()?;
    let result = execute(Options {
        input: &input,
        sources: &sources,
        batch: batch.as_ref(),
        baseline: baseline.as_deref(),
        approval: approval.as_deref(),
        writable: &writable,
        commit: mode.unwrap_or(false),
        draft: None,
        preview,
        preview_output: output.as_deref(),
    })?;
    if json_format {
        println!("{}", serde_json::to_string_pretty(&result.report)?);
    } else {
        println!(
            "{} (baseline {})",
            result.report["status"].as_str().unwrap_or_default(),
            result.baseline
        );
        println!("{}", serde_json::to_string_pretty(&result.report["diff"])?);
        if !result.report["impact"].is_null() {
            println!(
                "{}",
                serde_json::to_string_pretty(&result.report["impact"])?
            );
        }
        if !result.success {
            println!(
                "{}",
                serde_json::to_string_pretty(&result.report["preview"])?
            );
        }
    }
    Ok(result.success)
}

pub(super) fn execute(options: Options<'_>) -> CliResult<ResultReport> {
    if options.commit
        && (options.batch.is_none()
            || options.approval.is_none()
            || options.writable.is_empty()
            || options.draft.is_some())
    {
        return Err("--commit requires --ops, --approval and at least one --writable file".into());
    }
    if options
        .batch
        .is_some_and(|batch| batch.ops.len() > SandboxLimits::default().max_patch_ops_per_batch)
    {
        return Err("patch batch exceeds the maximum operation count".into());
    }
    let (files, input) = if options.commit {
        options.sources.resolve_for_write(options.input)?
    } else {
        options.sources.resolve(options.input)?
    };
    let root = files.root();
    let uri = files.project_uri(&input)?;
    let mut provider = files.provider()?;
    let mut provider = crate::ai::ReadSet::new(&mut *provider);
    let disk = LoadedPatch::read(&files, &mut provider, &uri, &BTreeMap::new())?;
    let backing = disk.backing(&files);
    let disk_snapshot = snapshot(&files, &provider, &uri, &disk, &backing)?;
    let baseline = disk_snapshot.baseline();
    if options
        .baseline
        .is_some_and(|expected| expected != baseline)
    {
        return Err("stale patch baseline: entry or imported source changed".into());
    }
    let mut current = options.draft.cloned().unwrap_or_default();
    let mut existing = SourceOverlay {
        provider: &mut provider,
        sources: &current,
    };
    let authored;
    let blueprint = if options.draft.is_some() {
        authored = LoadedPatch::read(&files, &mut existing, &uri, &current)?;
        &authored
    } else {
        &disk
    };
    let requested: BTreeSet<_> = options
        .writable
        .iter()
        .map(|path| {
            if path.components().any(|part| part == Component::ParentDir) {
                return Err(
                    format!("{}: parent path traversal is forbidden", path.display()).into(),
                );
            }
            let path = if path.is_relative() {
                let from_cwd = std::path::absolute(path)?;
                if from_cwd.starts_with(root) && from_cwd.is_file() {
                    from_cwd
                } else {
                    root.join(path)
                }
            } else {
                path.to_owned()
            };
            // Resolve aliases such as platform temporary-directory prefixes before scope checks.
            workspace_path(root, &path.canonicalize()?)
        })
        .collect::<CliResult<_>>()?;
    let sources: BTreeMap<_, _> = backing
        .iter()
        .filter_map(|(uri, path)| {
            let path = path.as_ref().filter(|path| path.starts_with(root))?;
            Some((uri.as_str(), path))
        })
        .collect();
    let mut permitted = BTreeSet::new();
    for (name, path) in &sources {
        if requested.contains(*path)
            || !options.commit && requested.is_empty() && *name == uri.as_str()
        {
            permitted.insert(*name);
        }
    }
    for path in requested {
        if !sources
            .iter()
            .any(|(uri, candidate)| **candidate == path && permitted.contains(uri))
        {
            return Err(format!(
                "{} is outside the loaded patch source scope",
                path.display()
            )
            .into());
        }
    }
    let candidate_snapshot;
    let snapshot = if options.draft.is_some() {
        candidate_snapshot = snapshot(&files, &existing, &uri, blueprint, &backing)?;
        &candidate_snapshot
    } else {
        &disk_snapshot
    };
    let empty_batch = PatchBatch {
        protocol: 2,
        baseline: snapshot.baseline(),
        ops: Vec::new(),
    };
    let batch = options.batch.unwrap_or(&empty_batch);
    let plan = plan_patch(snapshot, batch, None)?;
    for name in plan.drafts.keys() {
        let name = name.as_str();
        if !permitted.contains(name) {
            return Err(format!("read-only patch source {name}").into());
        }
        let path = sources[name];
        if let Some((&alias, _)) = sources
            .iter()
            .find(|(other, candidate)| **other != name && **candidate == path)
        {
            return Err(format!("aliased patch source {name}: {alias}").into());
        }
    }
    let mut before_options = options.preview.clone();
    before_options.catalog = files.catalog().clone();
    before_options.restricted = true;
    before_options.png = false;
    let (before, baseline_mount) = preview::preview_patch_baseline(
        &mut existing,
        &uri,
        &blueprint.blueprint,
        &before_options,
    )?;
    current.extend(
        plan.drafts
            .iter()
            .map(|(uri, source)| (uri.clone(), source.clone())),
    );
    let mut overlay = SourceOverlay {
        provider: &mut provider,
        sources: &current,
    };
    let mut verified = crate::ai::ReadSet::new(&mut overlay);
    let candidate = LoadedPatch::read(&files, &mut verified, &uri, &current)?;
    blueprint.verify_shared_inputs(&candidate, &current)?;
    let after_options = PreviewOptions {
        catalog: files.catalog().clone(),
        restricted: true,
        ..options.preview.clone()
    };
    let after = if let Some(project) = &candidate.project {
        preview::preview_project(&mut verified, &uri, project, &after_options)?
    } else {
        preview::preview_loaded(&mut verified, &uri, &candidate.blueprint, &after_options)?
    };
    let next_baseline = self::snapshot(
        &files,
        &verified,
        &uri,
        &candidate,
        &candidate.backing(&files),
    )?
    .baseline();
    let asset_digest = verified.digest(&files);
    let verify_assets = |files: &Files, provider: &mut dyn AssetProvider| -> CliResult<()> {
        let mut evidence = crate::ai::ReadSet::new(provider);
        evidence.replay(verified.assets.keys());
        if evidence.digest(files) != asset_digest {
            return Err("verified candidate assets changed during patch publication".into());
        }
        Ok(())
    };
    let success = !before.has_failures() && !after.report.has_failures();
    let approval =
        success.then(|| patch_approval(batch, &format!("{next_baseline}{asset_digest}")));
    if options.commit && options.approval != approval.as_deref() {
        return Err("patch approval does not match the verified candidate read-set".into());
    }
    let impact = baseline_mount
        .filter(|_| !plan.drafts.is_empty())
        .map(|mount| {
            let bindgen = fret_bindgen::Options::default();
            preview_patch_impact_with(
                snapshot,
                &plan,
                mount,
                |drafts| {
                    Ok(if drafts.is_some() {
                        &candidate.blueprint
                    } else {
                        &blueprint.blueprint
                    }
                    .clone())
                },
                |module| {
                    fret_bindgen::abi_signatures(module, &bindgen)
                        .map_err(|error| error.to_string())
                },
            )
            .map_or_else(
                |error| json!({"error": error.to_string()}),
                |report| json!(report),
            )
        });
    // Publish the requested preview first so an unwritable image cannot leave an applied patch.
    if let (Some(path), Some(png)) = (options.preview_output, after.png) {
        crate::transaction::replace(path, png)?;
    }
    if success && options.commit {
        let mut writes = Vec::with_capacity(plan.drafts.len());
        for (name, edited) in &plan.drafts {
            let path = sources
                .get(name.as_str())
                .ok_or("patch target is not a workspace file")?
                .to_path_buf();
            let old = snapshot
                .sources
                .get(name)
                .ok_or("missing patch source snapshot")?;
            writes.push(Write {
                path,
                before: Some(old.text().as_bytes().to_vec()),
                after: edited.text().as_bytes().to_vec(),
            });
        }
        let fresh_sources = || {
            options.sources.resolve(options.input).map_err(|error| {
                format!("stale patch baseline: source resolution changed: {error}")
            })
        };
        publish_checked(
            files.pinned_root(),
            writes,
            || {
                let (fresh_files, fresh_input) = fresh_sources()?;
                let fresh_uri = fresh_files.project_uri(&fresh_input)?;
                let mut fresh_provider = fresh_files.provider()?;
                let fresh = LoadedPatch::read(
                    &fresh_files,
                    &mut *fresh_provider,
                    &fresh_uri,
                    &BTreeMap::new(),
                )
                .map_err(|error| format!("stale patch baseline: {error}"))?;
                if self::snapshot(
                    &fresh_files,
                    &*fresh_provider,
                    &fresh_uri,
                    &fresh,
                    &fresh.backing(&fresh_files),
                )?
                .baseline()
                    != baseline
                {
                    return Err("stale patch baseline: entry or imported source changed".into());
                }
                let mut overlay = SourceOverlay {
                    provider: &mut *fresh_provider,
                    sources: &current,
                };
                let proposed = LoadedPatch::read(&fresh_files, &mut overlay, &fresh_uri, &current)?;
                if self::snapshot(
                    &fresh_files,
                    &overlay,
                    &fresh_uri,
                    &proposed,
                    &proposed.backing(&fresh_files),
                )?
                .baseline()
                    != next_baseline
                {
                    return Err("verified candidate inputs changed before patch publication".into());
                }
                verify_assets(&fresh_files, &mut overlay)
            },
            || {
                let (fresh_files, fresh_input) = fresh_sources()?;
                {
                    let fresh_uri = fresh_files.project_uri(&fresh_input)?;
                    let mut provider = fresh_files.provider()?;
                    let fresh = LoadedPatch::read(
                        &fresh_files,
                        &mut *provider,
                        &fresh_uri,
                        &BTreeMap::new(),
                    )?;
                    if self::snapshot(
                        &fresh_files,
                        &*provider,
                        &fresh_uri,
                        &fresh,
                        &fresh.backing(&fresh_files),
                    )?
                    .baseline()
                        != next_baseline
                    {
                        return Err("package inputs changed during patch publication".into());
                    }
                    verify_assets(&fresh_files, &mut *provider)?;
                }
                verify_read_only_sources(&fresh_files, &disk.blueprint, &backing, |uri| {
                    plan.drafts.contains_key(uri)
                })
            },
        )?;
    }
    let diff = preview::diff(&before, &after.report);
    let report = json!({
        "protocol": 2,
        "baseline": plan.baseline,
        "draft_baseline": next_baseline,
        "approval": approval,
        "status": if !success { "failed" } else if options.commit { "committed" } else { "sandboxed" },
        "sources": current.keys().collect::<Vec<_>>(),
        "diff": diff,
        "impact": impact,
        "preview": after.report,
    });
    Ok(ResultReport {
        report,
        baseline,
        success,
        sources: current,
    })
}

type BackingPaths = BTreeMap<AssetUri, Option<PathBuf>>;

pub(super) fn plan_for_verification(
    files: &Files,
    provider: &mut dyn AssetProvider,
    uri: &AssetUri,
    batch: &PatchBatch,
) -> CliResult<(PatchSnapshot, PatchPlan)> {
    if batch.ops.len() > SandboxLimits::default().max_patch_ops_per_batch {
        return Err("patch batch exceeds the maximum operation count".into());
    }
    let snapshot = planning_snapshot(files, provider, uri)?;
    let plan = plan_patch(&snapshot, batch, None)?;
    Ok((snapshot, plan))
}

pub(super) fn planning_snapshot(
    files: &Files,
    provider: &mut dyn AssetProvider,
    uri: &AssetUri,
) -> CliResult<PatchSnapshot> {
    let loaded = LoadedPatch::read(files, provider, uri, &BTreeMap::new())?;
    snapshot(files, provider, uri, &loaded, &loaded.backing(files))
}

struct LoadedPatch {
    blueprint: UiBlueprint,
    sources: BTreeMap<AssetUri, Source>,
    project: Option<ProjectCompilation>,
}

impl LoadedPatch {
    fn verify_shared_inputs(
        &self,
        next: &Self,
        drafts: &BTreeMap<String, Source>,
    ) -> CliResult<()> {
        if let (Some(before), Some(after)) = (&self.project, &next.project) {
            let inputs: BTreeMap<_, _> = before.input_fingerprints().collect();
            for (path, digest) in after.input_fingerprints() {
                if let Some(expected) = inputs.get(&path)
                    && *expected != digest
                    && !after
                        .sources
                        .get(&path)
                        .is_some_and(|source| drafts.get(source.uri()) == Some(source))
                {
                    return Err(format!(
                        "package input changed during patch planning: {}",
                        path.display()
                    )
                    .into());
                }
            }
        }
        Ok(())
    }
    fn read(
        files: &Files,
        provider: &mut dyn AssetProvider,
        uri: &AssetUri,
        overlay: &BTreeMap<String, Source>,
    ) -> CliResult<Self> {
        if let Some((blueprint, project)) = compile_patch_project(files, provider, uri, overlay)? {
            let sources = project
                .sources
                .values()
                .filter_map(|source| Some((AssetUri::new(source.uri()).ok()?, source.clone())))
                .collect();
            return Ok(Self {
                blueprint,
                sources,
                project: Some(project),
            });
        }
        let blueprint = load(provider, uri)?;
        let sources = blueprint
            .dependencies
            .iter()
            .map(|dependency| {
                let uri = &dependency.uri;
                let snapshot = blueprint
                    .source_snapshot(dependency.file_id)
                    .ok_or("missing patch source snapshot")?;
                let source = Source::new(uri.as_str(), std::str::from_utf8(snapshot.bytes())?);
                Ok((uri.clone(), source))
            })
            .collect::<CliResult<_>>()?;
        Ok(Self {
            blueprint,
            sources,
            project: None,
        })
    }

    fn backing(&self, files: &Files) -> BackingPaths {
        self.sources
            .keys()
            .map(|uri| {
                (
                    uri.clone(),
                    backing_path(files, uri).or_else(|| {
                        self.project
                            .as_ref()?
                            .sources
                            .iter()
                            .find_map(|(path, source)| {
                                (source.uri() == uri.as_str() && path.is_absolute())
                                    .then(|| path.clone())
                            })
                    }),
                )
            })
            .collect()
    }
}

fn compile_patch_project(
    files: &Files,
    provider: &dyn AssetProvider,
    uri: &AssetUri,
    overlay: &BTreeMap<String, Source>,
) -> CliResult<Option<(UiBlueprint, ProjectCompilation)>> {
    let Some(project) = files.compile_target(std::slice::from_ref(uri), overlay)? else {
        return Ok(None);
    };
    let (blueprint, diagnostics) =
        preview::project_blueprint(provider, &project, uri, files.catalog());
    let blueprint = blueprint.ok_or_else(|| {
        diagnostics
            .iter()
            .filter(|issue| issue.severity == fret_tooling::Severity::Error)
            .map(fret_tooling::Diagnostic::compact)
            .collect::<Vec<_>>()
            .join("\n")
    })?;
    Ok(Some((blueprint, project)))
}

fn backing_path(files: &Files, uri: &AssetUri) -> Option<PathBuf> {
    files.disk_path(uri)?.canonicalize().ok()
}

#[cfg(test)]
fn backing_paths(files: &Files, blueprint: &UiBlueprint) -> BackingPaths {
    blueprint
        .dependencies
        .iter()
        .map(|dependency| (dependency.uri.clone(), backing_path(files, &dependency.uri)))
        .collect()
}

fn snapshot(
    files: &Files,
    provider: &dyn AssetProvider,
    entry: &AssetUri,
    loaded: &LoadedPatch,
    backing: &BackingPaths,
) -> CliResult<PatchSnapshot> {
    let mut snapshot = PatchSnapshot {
        entry: entry.to_string(),
        catalog: files.catalog().descriptors().clone(),
        ..PatchSnapshot::default()
    };
    snapshot.context.catalog_digest = files.resolution_digest();
    if let Some(project) = &loaded.project {
        snapshot
            .context
            .lock_digests
            .insert("package-inputs".into(), project.input_digest());
    }
    for (uri, source) in &loaded.sources {
        let text = source.text();
        snapshot.sources.insert(uri.to_string(), source.clone());
        if let Some(path) = backing[uri].as_deref() {
            snapshot
                .context
                .package_uris
                .insert(uri.to_string(), sha256(path.as_os_str().as_encoded_bytes()));
        }
        let mut scope = TagScope {
            package: uri.package_id().unwrap_or_default().to_owned(),
            ..Default::default()
        };
        for import in DocumentIndex::new(uri.as_str(), text).imports() {
            let target = if let Some(project) = &loaded.project {
                let Some(target) = project
                    .sources
                    .iter()
                    .find(|(_, source)| source.uri() == uri.as_str())
                    .and_then(|(path, _)| project.import_target(path, &import.path))
                else {
                    continue;
                };
                AssetUri::new(target.uri())?
            } else {
                provider
                    .package_roots()
                    .resolve_ref(uri, &fret_data::asset::AssetRef::new(&import.path)?)?
            };
            let package = target.package_id().unwrap_or_default();
            snapshot.context.ordered_imports.push(PatchImport {
                from: uri.to_string(),
                document: target.to_string(),
                package: package.to_owned(),
                alias: import.alias.clone(),
            });
            scope
                .import_packages
                .insert(import.path.clone(), package.to_owned());
            if let Some(alias) = &import.alias {
                scope.aliases.insert(alias.clone(), package.to_owned());
            } else if !package.is_empty() {
                scope.imports.push(package.to_owned());
            }
        }
        snapshot.tag_scopes.insert(uri.to_string(), scope);
    }
    Ok(snapshot)
}

fn verify_read_only_sources(
    files: &Files,
    baseline: &UiBlueprint,
    backing: &BackingPaths,
    written: impl Fn(&str) -> bool,
) -> CliResult<()> {
    let mut provider = files.provider()?;
    let mut checked = BTreeSet::new();
    for dependency in &baseline.dependencies {
        let uri = &dependency.uri;
        if written(uri.as_str()) || !checked.insert(uri) {
            continue;
        }
        let stale =
            || format!("stale patch baseline: unwritten source {uri} changed during publication");
        let original = baseline
            .source_snapshot(dependency.file_id)
            .ok_or_else(stale)?;
        if backing_path(files, uri) != backing[uri] {
            return Err(stale().into());
        }
        let AssetStatus::Ready { bytes, .. } = provider.fetch(uri.as_str()) else {
            return Err(stale().into());
        };
        if bytes.as_ref() != original.bytes() || backing_path(files, uri) != backing[uri] {
            return Err(stale().into());
        }
    }
    Ok(())
}

fn load(provider: &mut dyn AssetProvider, uri: &AssetUri) -> CliResult<UiBlueprint> {
    match load_blueprint(provider, uri)? {
        LoadOutcome::Ready(blueprint) => Ok(blueprint),
        LoadOutcome::Pending { .. } => Err("waiting for imported sources".into()),
    }
}

pub(super) fn read_edit_input(path: &Path) -> CliResult<Vec<u8>> {
    let bytes = if path == Path::new("-") {
        read_json(io::stdin().lock())?
    } else {
        read_json(fs::File::open(path)?)?
    };
    Ok(bytes)
}

fn read_ops(path: &Path) -> CliResult<PatchBatch> {
    Ok(serde_json::from_slice(&read_edit_input(path)?)?)
}

fn read_json(reader: impl Read) -> CliResult<Vec<u8>> {
    const LIMIT: u64 = 4 * 1024 * 1024;
    let mut bytes = Vec::new();
    reader.take(LIMIT + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > LIMIT {
        return Err("JSON input exceeds 4 MiB".into());
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn post_publish_import_drift_restores_all_written_sources() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let entry = root.join("entry.fret");
        let editable = root.join("editable.fret");
        let label = root.join("label.fret");
        let entry_bytes = b"@fret(1)\nimport \"./editable.fret\"\nimport \"./label.fret\"\nexport component Main() { text(\"A\"); }\n";
        let editable_bytes = b"@fret(1)\nstate editable: Int = 1\n";
        fs::write(&entry, entry_bytes).unwrap();
        fs::write(&editable, editable_bytes).unwrap();
        fs::write(
            &label,
            b"@fret(1)\nexport component Label() { text(\"Read only\") }\n",
        )
        .unwrap();
        let (files, _) = Sources::default().resolve(&entry).unwrap();
        let uri = files.project_uri(&entry).unwrap();
        let before = load(&mut *files.provider().unwrap(), &uri).unwrap();
        let backing = backing_paths(&files, &before);
        let entry_after = b"@fret(1)\nexport component Main() { text(\"B\"); }\n";
        let editable_after = b"@fret(1)\nstate editable: Int = 2\n";
        let writes = vec![
            Write {
                path: entry.clone(),
                before: Some(entry_bytes.to_vec()),
                after: entry_after.to_vec(),
            },
            Write {
                path: editable.clone(),
                before: Some(editable_bytes.to_vec()),
                after: editable_after.to_vec(),
            },
        ];
        let error = publish_checked(
            files.pinned_root(),
            writes,
            || Ok(()),
            || {
                assert_eq!(fs::read(&entry)?, entry_after);
                assert_eq!(fs::read(&editable)?, editable_after);
                fs::write(&label, b"@fret(1)\n// external edit\n")?;
                verify_read_only_sources(&files, &before, &backing, |uri| {
                    matches!(uri, "entry.fret" | "editable.fret")
                })
            },
        )
        .unwrap_err()
        .to_string();
        assert!(
            error.contains("stale patch baseline: unwritten source label.fret"),
            "{error}"
        );
        assert!(error.contains("transaction rolled back"), "{error}");
        assert_eq!(fs::read(entry).unwrap(), entry_bytes);
        assert_eq!(fs::read(editable).unwrap(), editable_bytes);
    }
}
