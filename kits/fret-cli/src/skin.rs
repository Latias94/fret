use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    fmt::Write as _,
    io::{self, Write as _},
};

use fret_data::{
    BlueprintEntry, BlueprintNode, UiBlueprint, UiValue,
    asset::{AssetProvider, AssetUri, LoadOutcome, load_blueprint},
    patch::CompiledModule,
};
use fret_tooling::{Diagnostic, Severity, Source, SourceOverlay, standard_tags};
use serde::Serialize;

use crate::{
    CliResult, check,
    preview::{self, PreviewOptions, PreviewReport},
};

pub(super) const USAGE: &str =
    "Usage: fret skin check <source.fret> [--suite l1-l2] [--json] [preview options]";

pub(super) fn run(mut args: impl Iterator<Item = OsString>) -> CliResult<bool> {
    match args.next().as_deref().and_then(|command| command.to_str()) {
        Some("check") => preview::run_with_defaults(args, true),
        Some("-h" | "--help") => {
            println!("{USAGE}");
            Ok(true)
        }
        _ => Err(USAGE.into()),
    }
}

#[derive(Serialize)]
struct Suite<'a> {
    uri: &'a str,
    suite: &'static str,
    status: &'static str,
    l1: StaticCheck,
    l2: RuntimeCheck,
}

#[derive(Serialize)]
struct StaticCheck {
    status: &'static str,
    diagnostics: Vec<Diagnostic>,
}

#[derive(Serialize)]
struct RuntimeCheck {
    status: &'static str,
    entries: BTreeMap<String, PreviewReport>,
}

pub(super) fn check_suite(
    provider: &mut dyn AssetProvider,
    uri: &AssetUri,
    options: &PreviewOptions,
    json: bool,
) -> CliResult<bool> {
    let mut suite = Suite {
        uri: uri.as_str(),
        suite: "l1-l2",
        status: "failed",
        l1: StaticCheck {
            status: "failed",
            diagnostics: Vec::new(),
        },
        l2: RuntimeCheck {
            status: "skipped",
            entries: BTreeMap::new(),
        },
    };
    let tags = standard_tags();
    match load_blueprint(provider, uri) {
        Ok(LoadOutcome::Ready(blueprint)) => {
            let (compiled, diagnostics) = check::inspect_blueprint(&blueprint, provider, &tags);
            suite.l1.diagnostics = diagnostics;
            if let Some(compiled) = &compiled {
                check_write_paths(compiled, uri, &mut suite.l1.diagnostics)?;
            }
            if let Some(compiled) = compiled
                && !suite
                    .l1
                    .diagnostics
                    .iter()
                    .any(|item| item.severity == Severity::Error)
            {
                let entries = exported_entries(&blueprint, &compiled, options.entry.as_deref());
                if entries.is_empty() {
                    let message = options.entry.as_ref().map_or_else(
                        || "no exported control templates in the skin".into(),
                        |entry| format!("unknown entry template `{entry}`"),
                    );
                    suite
                        .l1
                        .diagnostics
                        .push(Diagnostic::unresolved(uri.as_str(), message));
                } else {
                    suite.l1.status = "passed";
                    suite.l2.entries = mount_entries(provider, uri, &compiled, options, entries)?;
                    suite.l2.status = if suite.l2.entries.values().any(PreviewReport::has_failures)
                    {
                        "failed"
                    } else if suite
                        .l2
                        .entries
                        .values()
                        .any(PreviewReport::has_runtime_limits)
                    {
                        "limited"
                    } else {
                        "passed"
                    };
                    suite.status = suite.l2.status;
                }
            }
        }
        Ok(LoadOutcome::Pending { uris, .. }) => suite.l1.diagnostics.extend(
            uris.iter()
                .map(|uri| Diagnostic::unresolved(uri.as_str(), "waiting for skin source")),
        ),
        Err(error) => suite.l1.diagnostics = check::load_diagnostics(&error, uri, &tags),
    }
    let success = suite.status != "failed";
    let mut stdout = io::stdout().lock();
    if json {
        serde_json::to_writer_pretty(&mut stdout, &suite)?;
        writeln!(stdout)?;
    } else {
        writeln!(stdout, "L1 static {}", suite.l1.status)?;
        for diagnostic in &suite.l1.diagnostics {
            writeln!(stdout, "{diagnostic}")?;
        }
        writeln!(stdout, "L2 runtime {}", suite.l2.status)?;
        for (name, entry) in &mut suite.l2.entries {
            writeln!(stdout, "\n{name}")?;
            entry.write_text(&mut stdout)?;
        }
    }
    Ok(success)
}

fn check_write_paths(
    compiled: &CompiledModule,
    uri: &AssetUri,
    diagnostics: &mut Vec<Diagnostic>,
) -> CliResult<()> {
    let blueprint = compiled.documents();
    let read_only: BTreeSet<_> = blueprint
        .declarations("extern")
        .filter(|node| {
            node.prop("read-only")
                .is_some_and(|prop| prop.value == fret_data::PropExpr::Literal(UiValue::Bool(true)))
        })
        .filter_map(|node| node.arg(0).and_then(BlueprintEntry::as_str))
        .collect();
    if read_only.is_empty() {
        return Ok(());
    }
    let mut reported = BTreeSet::new();
    for write in compiled.manifest_all()?.write_paths {
        let span = write.span;
        if write.instance_local
            || !read_only.contains(write.name.as_str())
            || !reported.insert((span.file_id, span.start, span.len))
        {
            continue;
        }
        let source = blueprint.source_snapshot(span.file_id);
        let uri = source.and_then(|source| source.uri()).unwrap_or(uri);
        let mut diagnostic = Diagnostic::unresolved(
            uri.as_str(),
            format!("write route targets read-only extern `{}`", write.name),
        );
        diagnostic.code = "E_SKIN_READ_ONLY";
        diagnostic.span = span.into();
        if let Some(source) = source {
            let offsets = source.line_offsets();
            let start = span.start.min(source.bytes().len());
            diagnostic.line = offsets.partition_point(|&offset| offset <= start);
            diagnostic.column =
                String::from_utf8_lossy(&source.bytes()[offsets[diagnostic.line - 1]..start])
                    .chars()
                    .count()
                    + 1;
        }
        diagnostics.push(diagnostic);
    }
    Ok(())
}

fn exported_entries<'a>(
    blueprint: &'a UiBlueprint,
    compiled: &CompiledModule,
    selected: Option<&str>,
) -> BTreeMap<String, &'a BlueprintNode> {
    let mut public = BTreeSet::new();
    let mut pending = vec![0];
    while let Some(file) = pending.pop() {
        if public.insert(file)
            && let Some(dependency) = blueprint.dependencies.get(file as usize)
        {
            pending.extend(
                dependency
                    .projection
                    .imports
                    .iter()
                    .filter(|edge| edge.exported)
                    .map(|edge| edge.target),
            );
        }
    }
    blueprint
        .declarations("template")
        .filter_map(|template| {
            let file = template.span.file_id;
            let name = blueprint.canonical_name(file, template.arg(0)?.as_str()?);
            let inspect = selected.map_or_else(
                || template.exported && public.contains(&file),
                |selected| name == selected,
            );
            (inspect && compiled.is_entry_template(&name)).then(|| (name.into_owned(), template))
        })
        .collect()
}

fn mount_entries(
    provider: &mut dyn AssetProvider,
    uri: &AssetUri,
    compiled: &std::sync::Arc<CompiledModule>,
    options: &PreviewOptions,
    entries: BTreeMap<String, &BlueprintNode>,
) -> CliResult<BTreeMap<String, PreviewReport>> {
    let blueprint = compiled.documents();
    let mut reports = BTreeMap::new();
    let mut wrappers = BTreeMap::new();
    let mut extra = String::new();
    let mut next_wrapper = 0;
    for (entry, template) in entries {
        let mut parameters = template
            .children
            .iter()
            .filter(|node| node.tag == "param")
            .peekable();
        if parameters.peek().is_none() {
            reports.insert(
                entry.clone(),
                preview::skin_entry(uri, compiled, &entry, &entry, options)?,
            );
            continue;
        }
        let required: Vec<_> = parameters
            .filter(|param| param.prop("required").is_some())
            .filter_map(|node| node.arg(0).and_then(BlueprintEntry::as_str))
            .collect();
        if !required.is_empty() {
            reports.insert(
                entry.clone(),
                PreviewReport::unprovided_parameters(uri, &entry, options, &required)?,
            );
            continue;
        }
        let default_call_entry = loop {
            let name = format!("FretSkinFixture{next_wrapper}");
            next_wrapper += 1;
            if !compiled.is_entry_template(&name) {
                break name;
            }
        };
        writeln!(extra, "\ntemplate {default_call_entry} {{ {entry}(); }}")?;
        wrappers.insert(entry, default_call_entry);
    }
    if wrappers.is_empty() {
        return Ok(reports);
    }
    let source = blueprint
        .source_snapshot(0)
        .ok_or("skin source snapshot is missing")?;
    let mut text = std::str::from_utf8(source.bytes())?.to_owned();
    text.push_str(&extra);
    let sources = BTreeMap::from([(uri.to_string(), Source::new(uri.as_str(), text))]);
    let mut overlay = SourceOverlay {
        provider,
        sources: &sources,
    };
    let LoadOutcome::Ready(fixture) = load_blueprint(&mut overlay, uri)? else {
        return Err("waiting for imports in the skin fixture".into());
    };
    let fixture = fixture.compile(compiled.custom_tags())?;
    for (entry, wrapper) in wrappers {
        reports.insert(
            entry.clone(),
            preview::skin_entry(uri, &fixture, &entry, &wrapper, options)?,
        );
    }
    Ok(reports)
}
