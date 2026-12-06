use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    fs,
    io::{self, Read},
    path::{Component, Path, PathBuf},
};

use fret_data::{
    BlueprintDraft, SandboxLimits, SandboxPolicy, UiBlueprint,
    asset::{AssetProvider, AssetStatus, AssetUri, LoadOutcome, load_blueprint},
};
use fret_tooling::{
    Source, SourceOverlay,
    catalog::{TagScope, standard_descriptor_catalog},
    patch::{
        PatchBatch, PatchImport, PatchPlan, PatchSnapshot, plan_patch_checked, preview_patch_impact,
    },
    plan_patch,
    semantic::DocumentIndex,
    sha256, standard_tags,
};
use serde_json::{Value, json};

use crate::{
    CliResult,
    files::{Files, Sources, read_source},
    next,
    preview::{self, PreviewOptions},
    set_once, source_option,
    transaction::{Write, publish, publish_checked, workspace_path},
    utf8,
};

pub(super) const USAGE: &str = "Usage: fret patch <entry.fret> [--ops <protocol-2-batch.json|->] [--sandbox|--commit] [--baseline <version>] [--approval <digest>] \\
[--writable <file>]... [--data mock.json] [--preview-out|-o|--output|--out <out.png>] [--format human|json] \\
[--entry <template>] [--root <dir>] [--package @org/pkg=<dir>]... [--builtin]";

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
            Some("--root" | "--package" | "--builtin") => {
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
    let (files, input) = options.sources.resolve(options.input)?;
    let root = files.root();
    let uri = files.project_uri(&input)?;
    let mut provider = files.provider()?;
    let disk = load(&mut *provider, &uri)?;
    let backing = backing_paths(&files, &disk);
    let disk_snapshot = snapshot(&files, &*provider, &uri, &disk, &backing)?;
    let baseline = disk_snapshot.baseline();
    if options
        .baseline
        .is_some_and(|expected| expected != baseline)
    {
        return Err("stale patch baseline: entry or imported source changed".into());
    }
    let mut current = options.draft.cloned().unwrap_or_default();
    let mut existing = SourceOverlay {
        provider: &mut *provider,
        sources: &current,
    };
    let authored;
    let blueprint = if options.draft.is_some() {
        authored = load(&mut existing, &uri)?;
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
    let plan = plan_patch_checked(
        snapshot,
        options.batch.unwrap_or(&empty_batch),
        &standard_tags(),
    )?;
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
    if options.commit && options.approval != plan.approval.as_deref() {
        return Err("patch approval does not match the baseline and operation batch".into());
    }
    let mut before_options = options.preview.clone();
    before_options.png = false;
    let (before, baseline_mount) =
        preview::preview_patch_baseline(&mut existing, &uri, blueprint, &before_options)?;
    let impact = baseline_mount
        .filter(|_| !plan.drafts.is_empty())
        .map(|mount| {
            let bindgen = fret_bindgen::Options::default();
            preview_patch_impact(snapshot, &plan, mount, |module| {
                fret_bindgen::abi_signatures(module, &bindgen).map_err(|error| error.to_string())
            })
            .map_or_else(
                |error| json!({"error": error.to_string()}),
                |report| json!(report),
            )
        });
    current.extend(
        plan.drafts
            .iter()
            .map(|(uri, source)| (uri.clone(), source.clone())),
    );
    let mut overlay = SourceOverlay {
        provider: &mut *provider,
        sources: &current,
    };
    // The preview uses isolated tree and store instances with no host action handlers.
    let candidate = BlueprintDraft::new(load(&mut overlay, &uri)?);
    let after = preview::preview_draft(
        &mut overlay,
        &uri,
        &candidate,
        &options.preview,
        &SandboxPolicy::trusted(),
        None,
    )?;
    let success = !after.report.has_failures();
    // Publish the requested preview first so an unwritable image cannot leave an applied patch.
    if let (Some(path), Some(png)) = (options.preview_output, after.png) {
        publish_preview(path, png)?;
    }
    if success && options.commit {
        let mut writes = Vec::with_capacity(plan.drafts.len());
        for (name, edited) in &plan.drafts {
            let path = sources
                .get(name.as_str())
                .ok_or("patch target is not a workspace file")?
                .to_path_buf();
            let old = blueprint
                .source_snapshots
                .iter()
                .find(|source| source.uri().is_some_and(|uri| uri.as_str() == name))
                .ok_or("missing patch source snapshot")?;
            writes.push(Write {
                path,
                before: Some(old.bytes().to_vec()),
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
                let fresh = load(&mut *fresh_provider, &fresh_uri)
                    .map_err(|error| format!("stale patch baseline: {error}"))?;
                if self::snapshot(
                    &fresh_files,
                    &*fresh_provider,
                    &fresh_uri,
                    &fresh,
                    &backing_paths(&fresh_files, &fresh),
                )?
                .baseline()
                    != baseline
                {
                    return Err("stale patch baseline: entry or imported source changed".into());
                }
                Ok(())
            },
            || {
                let (fresh_files, _) = fresh_sources()?;
                verify_read_only_sources(&fresh_files, &disk, &backing, |uri| {
                    plan.drafts.contains_key(uri)
                })
            },
        )?;
    }
    let diff = preview::diff(&before, &after.report);
    let next_baseline = self::snapshot(
        &files,
        &overlay,
        &uri,
        candidate.source(),
        &backing_paths(&files, candidate.source()),
    )?
    .baseline();
    let report = json!({
        "protocol": 2,
        "baseline": plan.baseline,
        "draft_baseline": next_baseline,
        "approval": plan.approval,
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
    let blueprint = load(provider, uri)?;
    let snapshot = snapshot(
        files,
        provider,
        uri,
        &blueprint,
        &backing_paths(files, &blueprint),
    )?;
    let plan = plan_patch(&snapshot, batch, None)?;
    Ok((snapshot, plan))
}

fn backing_path(files: &Files, uri: &AssetUri) -> Option<PathBuf> {
    files.disk_path(uri)?.canonicalize().ok()
}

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
    blueprint: &UiBlueprint,
    backing: &BackingPaths,
) -> CliResult<PatchSnapshot> {
    let mut snapshot = PatchSnapshot {
        entry: entry.to_string(),
        catalog: standard_descriptor_catalog(),
        ..PatchSnapshot::default()
    };
    let lock = files
        .root()
        .join(fret_tooling::registry_lock::FRET_LOCK_FILE);
    match read_source(files.root(), &lock) {
        Ok(bytes) => {
            snapshot.context.lock_digests.insert(
                fret_tooling::registry_lock::FRET_LOCK_FILE.into(),
                sha256(&bytes),
            );
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    for dependency in &blueprint.dependencies {
        let uri = &dependency.uri;
        if snapshot.sources.contains_key(uri.as_str()) {
            continue;
        }
        let text = std::str::from_utf8(
            blueprint
                .source_snapshot(dependency.file_id)
                .ok_or("missing patch source snapshot")?
                .bytes(),
        )?;
        snapshot
            .sources
            .insert(uri.to_string(), Source::new(uri.as_str(), text));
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
            let target = provider
                .package_roots()
                .resolve_ref(uri, &fret_data::asset::AssetRef::new(&import.path)?)?;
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

fn publish_preview(path: &Path, png: Vec<u8>) -> CliResult<()> {
    let parent = path
        .parent()
        .ok_or("expected a preview directory")?
        .canonicalize()?;
    let path = parent.join(path.file_name().ok_or("expected a preview filename")?);
    let before = match read_source(&parent, &path) {
        Ok(bytes) => Some(bytes),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(error.into()),
    };
    if before.as_deref() != Some(&png) {
        publish(
            &parent,
            vec![Write {
                path,
                before,
                after: png,
            }],
        )?;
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
        for remap in [false, true] {
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path().canonicalize().unwrap();
            let entry = root.join("entry.fret");
            let editable = root.join("editable.fret");
            let entry_bytes = b"@fret(1)\nimport \"editable.fret\"\nimport \"@test/read-only/label.fret\"\ntemplate Main { text(\"A\"); }\n";
            let editable_bytes = b"@fret(1)\nstate editable: Int = 1\n";
            let label = b"@fret(1)\nexport template Label { text(\"read only\"); }\n";
            fs::write(&entry, entry_bytes).unwrap();
            fs::write(&editable, editable_bytes).unwrap();
            for name in ["original", "alternate"] {
                let directory = root.join(name);
                fs::create_dir(&directory).unwrap();
                fs::write(directory.join("label.fret"), label).unwrap();
            }
            let source = |name| Sources {
                root: Some(root.clone()),
                packages: BTreeMap::from([("@test/read-only".into(), root.join(name))]),
                ..Sources::default()
            };
            let (files, _) = source("original").resolve(&entry).unwrap();
            let uri = files.project_uri(&entry).unwrap();
            let before = load(&mut *files.provider().unwrap(), &uri).unwrap();
            let backing = backing_paths(&files, &before);
            let entry_after = b"@fret(1)\ntemplate Main { text(\"B\"); }\n";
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
                    if !remap {
                        fs::write(root.join("original/label.fret"), b"// external edit\n")?;
                    }
                    let (fresh, _) =
                        source(if remap { "alternate" } else { "original" }).resolve(&entry)?;
                    verify_read_only_sources(&fresh, &before, &backing, |uri| {
                        matches!(uri, "entry.fret" | "editable.fret")
                    })
                },
            )
            .unwrap_err()
            .to_string();
            assert!(
                error.contains("stale patch baseline: unwritten source @test/read-only/label.fret"),
                "{error}"
            );
            assert!(error.contains("transaction rolled back"), "{error}");
            assert_eq!(fs::read(entry).unwrap(), entry_bytes);
            assert_eq!(fs::read(editable).unwrap(), editable_bytes);
        }
    }
}
