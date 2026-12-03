mod catalog;

use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    path::{Path, PathBuf},
};

use fret_data::{
    PathId, PropExpr, SourceSpan, UiBlueprint,
    asset::{AssetUri, LoadOutcome, load_blueprint},
    expr::CompiledExpr,
};

use self::catalog::{Catalog, PatternKey};
use super::{CliResult, files::Sources, next, source_option, utf8};

pub(super) const USAGE: &str = "Usage: fret l10n <source.fret|dir> [<catalog.ftl|dir>...] \
[--domain <name>=<catalog.ftl|dir>]... [--root <dir>] [--package @org/pkg=<dir>]... [--builtin]";

#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct Call {
    location: String,
    key: PatternKey,
    parameters: BTreeSet<String>,
}

type CallsByDomain = BTreeMap<Option<String>, BTreeSet<Call>>;

pub(super) fn run(mut args: impl Iterator<Item = OsString>) -> CliResult<bool> {
    let mut input = None;
    let mut sources = Sources::default();
    let mut catalogs = BTreeMap::<Option<String>, Vec<PathBuf>>::new();
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("-h" | "--help") => {
                println!("{USAGE}");
                return Ok(true);
            }
            Some("--root" | "--package" | "--builtin") => {
                source_option(&mut sources, &arg, &mut args)?;
            }
            Some("--domain") => {
                let pair = utf8(next(&mut args, &arg)?)?;
                let (name, path) = pair
                    .split_once('=')
                    .filter(|(name, path)| !name.trim().is_empty() && !path.is_empty())
                    .ok_or("expected --domain <name>=<catalog.ftl|dir>")?;
                catalogs
                    .entry(Some(name.to_owned()))
                    .or_default()
                    .push(PathBuf::from(path));
            }
            Some(flag) if flag.starts_with('-') => {
                return Err(format!("unknown option {flag:?}").into());
            }
            _ if input.is_none() => input = Some(PathBuf::from(arg)),
            _ => catalogs.entry(None).or_default().push(PathBuf::from(arg)),
        }
    }
    let input = input.ok_or(USAGE)?;
    if catalogs.is_empty() {
        return Err(USAGE.into());
    }

    let mut calls = load_calls(&input, &sources)?;
    let mut errors = Vec::new();
    for (domain, paths) in catalogs {
        let domain_calls = calls.remove(&domain).unwrap_or_default();
        for path in paths {
            if let Err(error) = check_catalog(&path, &domain_calls, &mut errors) {
                errors.push(error.to_string());
            }
        }
    }
    for (domain, calls) in calls {
        let name = match domain {
            Some(domain) => format!("domain `{domain}`"),
            None => "the default domain".to_owned(),
        };
        for call in calls {
            errors.push(format!(
                "{}: missing catalog for {} (key `{}`)",
                call.location, name, call.key
            ));
        }
    }
    for error in &errors {
        eprintln!("error: {error}");
    }
    Ok(errors.is_empty())
}

fn load_calls(input: &Path, sources: &Sources) -> CliResult<CallsByDomain> {
    let (mut files, path) = sources.resolve(input)?;
    let (uris, _) = files.project_uris(&path)?;
    let mut provider = files.into_provider()?;
    let mut calls = CallsByDomain::new();
    for uri in uris {
        let LoadOutcome::Ready(blueprint) = load_blueprint(&mut *provider, &uri)? else {
            return Err(format!("{uri}: waiting for an imported asset").into());
        };
        collect_calls(&blueprint, &uri, &mut calls)?;
    }
    Ok(calls)
}

fn collect_calls(
    blueprint: &UiBlueprint,
    uri: &AssetUri,
    calls: &mut CallsByDomain,
) -> CliResult<()> {
    let mut nodes: Vec<_> = blueprint.declarations.iter().rev().collect();
    while let Some(node) = nodes.pop() {
        nodes.extend(node.children.iter().rev());
        for entry in node.entries.iter() {
            let expr = match &entry.value {
                PropExpr::Expression(_)
                    if entry
                        .name
                        .as_deref()
                        .is_some_and(|name| name.starts_with("bind:")) =>
                {
                    continue;
                }
                PropExpr::Expression(code) => {
                    CompiledExpr::compile_expr(code, |_| PathId::LOCALE_REV)
                }
                PropExpr::Binding(code) => {
                    CompiledExpr::compile_template(code, |_| PathId::LOCALE_REV)
                }
                PropExpr::Localize(key) => Ok(CompiledExpr::localize_literal(key.clone())),
                _ => continue,
            }
            .map_err(|error| format!("{}: {error}", source_location(blueprint, uri, entry.span)))?;
            expr.visit_localizations(|usage| {
                let mut parameters: BTreeSet<_> =
                    usage.names.iter().map(ToString::to_string).collect();
                parameters.extend(usage.has_context.then(|| "context".to_owned()));
                parameters.extend(usage.has_plural.then(|| "count".to_owned()));
                calls
                    .entry(usage.domain.map(str::to_owned))
                    .or_default()
                    .insert(Call {
                        location: source_location(blueprint, uri, entry.span),
                        key: PatternKey::new(usage.key, usage.attr),
                        parameters,
                    });
            });
        }
    }
    Ok(())
}

fn source_location(blueprint: &UiBlueprint, uri: &AssetUri, span: SourceSpan) -> String {
    let Some(source) = blueprint.source_snapshot(span.file_id) else {
        return uri.to_string();
    };
    let byte = span.start.min(source.bytes().len());
    let lines = source.line_offsets();
    let line = lines.partition_point(|&start| start <= byte);
    let text = &source.bytes()[lines[line - 1]..byte];
    let column = std::str::from_utf8(text).map_or(1, |text| text.chars().count() + 1);
    format!("{}:{line}:{column}", source.uri().unwrap_or(uri))
}

fn check_catalog(path: &Path, calls: &BTreeSet<Call>, errors: &mut Vec<String>) -> CliResult<()> {
    let catalog = Catalog::read(path)?;
    let mut used = BTreeSet::new();
    for call in calls {
        let Some(expected) = catalog.parameters(&call.key, &mut used) else {
            errors.push(format!(
                "{}: missing key `{}` in {}",
                call.location,
                call.key,
                path.display()
            ));
            continue;
        };
        let mut mismatch = Vec::new();
        for name in expected
            .iter()
            .filter(|name| !call.parameters.contains(**name))
        {
            mismatch.push(format!("missing ${name}"));
        }
        for name in call
            .parameters
            .iter()
            .filter(|name| !expected.contains(name.as_str()))
        {
            mismatch.push(format!("unexpected ${name}"));
        }
        if !mismatch.is_empty() {
            errors.push(format!(
                "{}: parameter mismatch for `{}` in {} ({})",
                call.location,
                call.key,
                path.display(),
                mismatch.join(", ")
            ));
        }
    }
    for (key, location) in catalog.unused(&used) {
        errors.push(format!("{location}: unused key `{key}`"));
    }
    for (location, key) in catalog.missing_references(&used) {
        errors.push(format!("{location}: missing Fluent reference `{key}`"));
    }
    catalog.check_reference_cycles(&used, errors);
    Ok(())
}
