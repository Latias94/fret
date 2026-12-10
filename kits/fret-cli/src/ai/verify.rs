use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    io,
    path::{Path, PathBuf},
};

use fret_data::{
    SandboxLimits,
    asset::{AssetStatus, AssetUri},
};
use fret_tooling::{
    Source, SourceOverlay,
    edit_batch::{SourceEditBatch, plan_source_edits},
    patch::PatchBatch,
    registry_lock::FRET_LOCK_FILE,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    CliResult,
    files::{Files, Sources, read_source},
    next, patch,
    preview::{self, PreviewOptions, PreviewReport},
    set_once, source_option,
    transaction::{Write, publish_checked, workspace_path},
    utf8,
};

use super::{ReadSet, builtin_sources, json_output, print_json};

pub(crate) const USAGE: &str = "Usage: fret apply-and-verify <entry.fret> \
(--edits <batch.json|-> | --ops <protocol-2-batch.json|->) [--verify <entry.fret>]... \
[--entry <component>] [--size <width>x<height>] [--data <mock.json>] [--root <dir>] \
[--package @org/pkg=<dir>]... [--catalog <path>] [--format human|json]";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct VerifyArgs {
    pub entry: PathBuf,
    pub template: Option<String>,
    pub data: Option<Value>,
    #[serde(default)]
    pub additional_entries: Vec<PathBuf>,
    pub edits: Option<SourceEditBatch>,
    pub ops: Option<PatchBatch>,
}

#[derive(Serialize)]
pub(crate) struct VerifyReport {
    schema_version: u32,
    status: &'static str,
    files: Vec<String>,
    diagnostics: Vec<VerifyDiagnostic>,
    verification: Vec<PreviewReport>,
}

#[derive(Serialize)]
struct VerifyDiagnostic {
    stage: &'static str,
    message: String,
}

impl VerifyReport {
    pub(crate) fn successful(&self) -> bool {
        matches!(self.status, "applied" | "no_op")
    }

    fn prepared() -> Self {
        Self {
            schema_version: 1,
            status: "rejected",
            files: Vec::new(),
            diagnostics: Vec::new(),
            verification: Vec::new(),
        }
    }
}

pub(crate) fn run(mut args: impl Iterator<Item = OsString>) -> CliResult<bool> {
    let mut sources = builtin_sources();
    let mut input = None;
    let mut extra = Vec::new();
    let mut template = None;
    let mut proposal = None;
    let mut data = None;
    let mut json_format = false;
    let mut size = PreviewOptions::default().size;
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("-h" | "--help") => {
                println!("{USAGE}");
                return Ok(true);
            }
            Some("--format") => json_format = json_output(&mut args, &arg)?,
            Some("--entry") => set_once(&mut template, utf8(next(&mut args, &arg)?)?, "--entry")?,
            Some("--size") => size = preview::logical_size(&utf8(next(&mut args, &arg)?)?)?,
            Some("--verify") => extra.push(PathBuf::from(next(&mut args, &arg)?)),
            Some("--data") => set_once(&mut data, PathBuf::from(next(&mut args, &arg)?), "--data")?,
            Some("--edits" | "--ops") => {
                let exact = arg == "--edits";
                set_once(
                    &mut proposal,
                    (exact, PathBuf::from(next(&mut args, &arg)?)),
                    "edit proposal",
                )?;
            }
            Some("--root" | "--package" | "--builtin" | "--catalog") => {
                source_option(&mut sources, &arg, &mut args)?
            }
            Some(flag) if flag.starts_with('-') => {
                return Err(format!("unknown option {arg:?}").into());
            }
            _ => set_once(&mut input, PathBuf::from(arg), "input")?,
        }
    }
    let result = (|| -> CliResult<_> {
        let entry = input.ok_or(USAGE)?;
        let (exact, path) = proposal.ok_or("expected --edits or --ops")?;
        let bytes = patch::read_edit_input(&path)?;
        Ok(VerifyArgs {
            entry,
            template,
            data: data.as_deref().map(preview::read_mock).transpose()?,
            additional_entries: extra,
            edits: if exact {
                Some(serde_json::from_slice(&bytes)?)
            } else {
                None
            },
            ops: if exact {
                None
            } else {
                Some(serde_json::from_slice(&bytes)?)
            },
        })
    })();
    let mut report = match result {
        Ok(args) => execute(args, &sources, size),
        Err(error) => {
            let mut report = VerifyReport::prepared();
            report.diagnostics.push(VerifyDiagnostic {
                stage: "input",
                message: error.to_string(),
            });
            report
        }
    };
    if json_format {
        print_json(&report)?;
    } else {
        println!("{} ({:?})", report.status, report.files);
        for item in &report.diagnostics {
            eprintln!("{} — {}", item.stage, item.message);
        }
        if !report.successful() {
            let mut stdout = io::stdout().lock();
            for preview in &mut report.verification {
                preview.write_text(&mut stdout)?;
            }
        }
    }
    Ok(report.successful())
}

pub(crate) fn execute(args: VerifyArgs, sources: &Sources, size: [u32; 2]) -> VerifyReport {
    let mut report = VerifyReport::prepared();
    let mut stage = "prepare";
    if let Err(error) = verify_and_publish(args, sources, size, &mut stage, &mut report) {
        report.diagnostics.push(VerifyDiagnostic {
            stage,
            message: error.to_string(),
        });
    }
    report
}

fn verify_and_publish(
    args: VerifyArgs,
    sources: &Sources,
    size: [u32; 2],
    stage: &mut &'static str,
    report: &mut VerifyReport,
) -> CliResult<()> {
    let (files, path) = sources.resolve(&args.entry)?;
    let main = files.project_uri(&path)?;
    let lock = lock_bytes(&files)?;
    let mut provider = files.provider()?;
    let mut baseline = ReadSet::new(&mut *provider);
    let (drafts, originals) = match (args.edits, args.ops) {
        (Some(batch), None) => {
            let limit = SandboxLimits::default().max_patch_ops_per_batch;
            if batch.files.len() > limit
                || batch
                    .files
                    .iter()
                    .map(|file| file.edits.len())
                    .sum::<usize>()
                    > limit
            {
                return Err("source edit batch exceeds the maximum file or operation count".into());
            }
            let mut originals = BTreeMap::new();
            for file in &batch.files {
                let uri = AssetUri::new(&file.uri)?;
                let target = writable_path(&files, &uri)?;
                let bytes = read_source(files.root(), &target)?;
                originals.insert(
                    file.uri.clone(),
                    Source::new(&file.uri, String::from_utf8(bytes)?),
                );
            }
            (plan_source_edits(&originals, &batch)?, originals)
        }
        (None, Some(batch)) => {
            let (snapshot, plan) =
                patch::plan_for_verification(&files, &mut baseline, &main, &batch)?;
            let mut drafts = plan.drafts;
            drafts.retain(|uri, draft| snapshot.sources[uri].version() != draft.version());
            (drafts, snapshot.sources)
        }
        _ => return Err("supply exactly one of edits or ops".into()),
    };
    let mut physical = BTreeSet::new();
    let paths: BTreeMap<_, _> = drafts
        .keys()
        .map(|uri| -> CliResult<_> {
            let path = writable_path(&files, &AssetUri::new(uri)?)?;
            if !physical.insert(path.clone()) {
                return Err(format!("aliased edit target {uri}").into());
            }
            Ok((uri.clone(), path))
        })
        .collect::<CliResult<_>>()?;
    report.files.extend(drafts.keys().cloned());
    report.status = "rolled_back";
    *stage = "verification";
    let mut entries = vec![(main, args.template, None)];
    for entry in args.additional_entries {
        let entry = workspace_path(files.root(), &entry)?;
        let uri = files.project_uri(&entry)?;
        if !entries.iter().any(|(entry, _, _)| *entry == uri) {
            entries.push((uri, None, Some(sources.resolve(&entry)?.0)));
        }
    }
    let mut project_inputs = BTreeMap::new();
    let mut verified_sources = BTreeSet::new();
    let assets = {
        let mut overlay = SourceOverlay {
            provider: &mut baseline,
            sources: &drafts,
        };
        let mut proposed = ReadSet::new(&mut overlay);
        for (uri, template, extra_files) in &entries {
            let entry_files = extra_files.as_ref().unwrap_or(&files);
            let options = PreviewOptions {
                entry: template.clone(),
                data: args.data.clone(),
                size,
                audit: true,
                catalog: entry_files.catalog().clone(),
                ..PreviewOptions::default()
            };
            let project = entry_files.compile_project_with(|path| {
                let uri = files.project_uri(path).ok()?;
                drafts
                    .get(uri.as_str())
                    .map(|source| source.text().as_bytes().to_vec())
            });
            let preview = if let Some(project) = project {
                for (path, bytes) in project.input_files() {
                    let digest = fret_tooling::sha256(bytes);
                    if project_inputs
                        .insert(path, digest.clone())
                        .is_some_and(|before| before != digest)
                    {
                        return Err("a shared package input changed during verification".into());
                    }
                }
                verified_sources.extend(project.sources.keys().cloned());
                preview::preview_project(&mut proposed, uri, &project, &options)?
            } else {
                preview::preview_uri(&mut proposed, uri, &options)?
            }
            .report;
            if !preview.verified() {
                report.diagnostics.push(VerifyDiagnostic {
                    stage: "verification",
                    message: format!(
                        "{uri} has check, lint, preview, oracle, or fixture coverage failures"
                    ),
                });
            }
            report.verification.push(preview);
        }
        proposed.assets
    };
    if !report.diagnostics.is_empty() {
        return Ok(());
    }
    for uri in drafts.keys() {
        if !assets.contains_key(uri) && !verified_sources.contains(&paths[uri]) {
            return Err(format!("edited source {uri} was not loaded by a verified entry").into());
        }
    }
    if drafts.is_empty() {
        report.status = "no_op";
        return Ok(());
    }
    let writes = drafts
        .iter()
        .map(|(uri, draft)| Write {
            path: paths[uri].clone(),
            before: Some(originals[uri].text().as_bytes().to_vec()),
            after: draft.text().as_bytes().to_vec(),
        })
        .collect();
    let observed = baseline.assets;
    let verify_inputs = |before: bool| -> CliResult<()> {
        let (fresh, _) = sources.resolve(&args.entry)?;
        if fresh.root() != files.root() || lock_bytes(&fresh)? != lock {
            return Err("workspace or registry lock changed during verification".into());
        }
        for (path, digest) in &project_inputs {
            let original = before
                .then(|| paths.iter().find(|(_, target)| *target == path))
                .flatten()
                .map(|(uri, _)| originals[uri].text().as_bytes());
            let actual = read_source(path.parent().unwrap_or(Path::new(".")), path)?;
            let equal = original.map_or_else(
                || fret_tooling::sha256(&actual) == *digest,
                |bytes| actual == bytes,
            );
            if !equal {
                return Err(format!(
                    "package input changed during verification: {}",
                    path.display()
                )
                .into());
            }
        }
        let mut provider = fresh.provider()?;
        for (name, expected) in assets.iter().chain(
            observed
                .iter()
                .filter(|(name, _)| !assets.contains_key(*name)),
        ) {
            let uri = AssetUri::new(name)?;
            if fresh.disk_path(&uri) != files.disk_path(&uri) {
                return Err(format!("asset mapping changed during verification: {uri}").into());
            }
            let actual = provider.fetch(name);
            let equal = if before && drafts.contains_key(name) {
                matches!(&actual, AssetStatus::Ready { bytes, .. } if bytes.as_ref() == originals[name].text().as_bytes())
            } else {
                equal_asset(expected, &actual)
            };
            if !equal {
                return Err(format!("asset changed during verification: {uri}").into());
            }
        }
        Ok(())
    };
    *stage = "publication";
    report.status = "publication_failed";
    publish_checked(
        files.pinned_root(),
        writes,
        || verify_inputs(true),
        || verify_inputs(false),
    )?;
    report.status = "applied";
    Ok(())
}

fn writable_path(files: &Files, uri: &AssetUri) -> CliResult<PathBuf> {
    let invalid = || format!("edit target {uri} must be an unaliased workspace .fret file");
    let path = files.disk_path(uri).ok_or_else(invalid)?;
    if path.extension().is_none_or(|ext| ext != "fret")
        || workspace_path(files.root(), &path)? != path
        || files.project_uri(&path)? != *uri
    {
        return Err(invalid().into());
    }
    Ok(path)
}

fn lock_bytes(files: &Files) -> CliResult<Option<Vec<u8>>> {
    match read_source(files.root(), &files.root().join(FRET_LOCK_FILE)) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn equal_asset(before: &AssetStatus, after: &AssetStatus) -> bool {
    match (before, after) {
        (AssetStatus::Ready { bytes: before, .. }, AssetStatus::Ready { bytes: after, .. }) => {
            before.as_ref() == after.as_ref()
        }
        (AssetStatus::NotFound, AssetStatus::NotFound)
        | (AssetStatus::Pending, AssetStatus::Pending) => true,
        (AssetStatus::Error(before), AssetStatus::Error(after)) => before == after,
        _ => false,
    }
}
