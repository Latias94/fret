use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    io,
    path::{Path, PathBuf},
};

use fret_data::{SandboxLimits, asset::AssetUri};
use fret_tooling::{
    Source, SourceOverlay,
    edit_batch::{SourceEditBatch, plan_source_edits},
    patch::PatchBatch,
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
    let (files, path) = sources.resolve_for_write(&args.entry)?;
    let main = files.project_uri(&path)?;
    let mut provider = files.provider()?;
    let mut baseline = ReadSet::new(&mut *provider);
    let (drafts, originals, planning) = match (args.edits, args.ops) {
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
            (plan_source_edits(&originals, &batch)?, originals, None)
        }
        (None, Some(batch)) => {
            let (snapshot, plan) =
                patch::plan_for_verification(&files, &mut baseline, &main, &batch)?;
            let mut drafts = plan.drafts;
            drafts.retain(|uri, draft| snapshot.sources[uri].version() != draft.version());
            let planning = (snapshot.baseline(), baseline.digest(&files));
            (drafts, snapshot.sources, Some(planning))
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
    let mut entries = vec![(args.entry, main.clone(), args.template, None)];
    for entry in args.additional_entries {
        let entry = if entry.to_str().is_some_and(|path| path.starts_with('@')) {
            entry
        } else {
            workspace_path(files.root(), &entry)?
        };
        let (entry_files, path) = sources.resolve(&entry)?;
        let uri = entry_files.project_uri(&path)?;
        if !entries.iter().any(|(_, entry, _, _)| *entry == uri) {
            entries.push((entry, uri, None, Some(entry_files)));
        }
    }
    let mut verified_sources = BTreeSet::new();
    let mut verified_inputs = Vec::new();
    for (path, uri, template, extra_files) in &entries {
        let entry_files = extra_files.as_ref().unwrap_or(&files);
        let options = PreviewOptions {
            entry: template.clone(),
            data: args.data.clone(),
            size,
            audit: true,
            restricted: true,
            catalog: entry_files.catalog().clone(),
            ..PreviewOptions::default()
        };
        let project = entry_files.compile_target(std::slice::from_ref(uri), &drafts)?;
        let mut provider = entry_files.provider()?;
        let mut overlay = SourceOverlay {
            provider: &mut *provider,
            sources: &drafts,
        };
        let mut proposed = ReadSet::new(&mut overlay);
        let preview = if let Some(project) = &project {
            verified_sources.extend(
                project
                    .sources
                    .values()
                    .map(|source| source.uri().to_owned()),
            );
            preview::preview_project(&mut proposed, uri, project, &options)?
        } else {
            preview::preview_uri(&mut proposed, uri, &options)?
        }
        .report;
        verified_sources.extend(proposed.assets.keys().cloned());
        verified_inputs.push(EntryInputs {
            path,
            uri,
            resolution: entry_files.resolution_digest(),
            package: project.as_ref().map(|project| project.input_digest()),
            assets: proposed.digest(entry_files),
            reads: proposed.assets.into_keys().collect(),
        });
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
    if !report.diagnostics.is_empty() {
        return Ok(());
    }
    for uri in drafts.keys() {
        if !verified_sources.contains(uri) {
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
    let verify_planning = || -> CliResult<()> {
        if let Some((expected, reads)) = &planning {
            let (fresh, path) = sources.resolve(&entries[0].0)?;
            let uri = fresh.project_uri(&path)?;
            let mut provider = fresh.provider()?;
            let mut evidence = ReadSet::new(&mut *provider);
            let snapshot = patch::planning_snapshot(&fresh, &mut evidence, &uri)?;
            if snapshot.baseline() != *expected || evidence.digest(&fresh) != *reads {
                return Err("patch planning inputs changed during verification".into());
            }
        }
        Ok(())
    };
    let verify_inputs = |drafts: &BTreeMap<String, Source>| -> CliResult<()> {
        for observed in &verified_inputs {
            observed.verify(sources, drafts)?;
        }
        Ok(())
    };
    *stage = "publication";
    report.status = "publication_failed";
    publish_checked(
        files.pinned_root(),
        writes,
        || {
            verify_planning()?;
            verify_inputs(&drafts)
        },
        || verify_inputs(&BTreeMap::new()),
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

struct EntryInputs<'a> {
    path: &'a Path,
    uri: &'a AssetUri,
    resolution: String,
    package: Option<String>,
    assets: String,
    reads: Vec<String>,
}

impl EntryInputs<'_> {
    fn verify(&self, sources: &Sources, drafts: &BTreeMap<String, Source>) -> CliResult<()> {
        let (files, path) = sources.resolve(self.path)?;
        let uri = files.project_uri(&path)?;
        if uri != *self.uri || files.resolution_digest() != self.resolution {
            return Err(format!(
                "workspace, catalog, or lock changed during verification of {uri}"
            )
            .into());
        }
        let package = files.compile_target(std::slice::from_ref(&uri), drafts)?;
        if package.as_ref().map(|project| project.input_digest()) != self.package {
            return Err(format!("package inputs changed during verification of {uri}").into());
        }
        let mut provider = files.provider()?;
        let mut overlay = SourceOverlay {
            provider: &mut *provider,
            sources: drafts,
        };
        let mut current = ReadSet::new(&mut overlay);
        current.replay(&self.reads);
        if current.digest(&files) != self.assets {
            return Err(format!("asset inputs changed during verification of {uri}").into());
        }
        Ok(())
    }
}
