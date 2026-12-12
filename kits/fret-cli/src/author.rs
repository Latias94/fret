use std::{
    collections::BTreeSet,
    ffi::OsString,
    fmt::Write as _,
    path::{Path, PathBuf},
};

use fret_data::asset::{LoadOutcome, load_blueprint};
use fret_tooling::{
    ProjectSchema,
    diagnostics::SourceDiagnosticCode,
    docs::symbol_docs,
    format::{FormatError, format_source},
    project::EmbeddedPackages,
    project_symbol_docs,
    stories::{StoryCatalog, embedded_story_sources},
};
use fret_ui_assets::BuiltinAssetProvider;

use crate::{
    CliResult,
    files::{Sources, asset_files, read_source},
    next, set_once, source_option,
    transaction::{Write, publish},
    utf8,
};

pub(super) const DOCS_USAGE: &str = "Usage: fret docs <symbol> [--entry <file.fret>] [--component <name>] [--root <dir>] [--package @org/pkg=<dir>]... [--builtin] [--catalog <path>]";
pub(super) const FMT_USAGE: &str =
    "Usage: fret fmt <file.fret|dir>... [--check | -o|--output|--out <file.fret>]";

pub(super) fn docs_run(mut args: impl Iterator<Item = OsString>) -> CliResult<bool> {
    let mut symbol = None;
    let mut entry = None;
    let mut template = None;
    let mut sources = Sources::default();
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("-h" | "--help") => {
                println!("{DOCS_USAGE}");
                return Ok(true);
            }
            Some("--entry") => {
                set_once(&mut entry, PathBuf::from(next(&mut args, &arg)?), "--entry")?
            }
            Some("--component") => {
                set_once(&mut template, utf8(next(&mut args, &arg)?)?, "--component")?
            }
            Some("--root" | "--package" | "--builtin" | "--catalog") => {
                source_option(&mut sources, &arg, &mut args)?
            }
            Some(flag) if flag.starts_with('-') => {
                return Err(format!("unknown option {flag:?}").into());
            }
            _ => set_once(&mut symbol, utf8(arg)?, "symbol")?,
        }
    }
    let symbol = symbol.ok_or(DOCS_USAGE)?;
    print!(
        "{}",
        docs(&symbol, entry.as_deref(), template.as_deref(), &sources)?
    );
    Ok(true)
}

pub(super) fn docs(
    symbol: &str,
    entry: Option<&Path>,
    template: Option<&str>,
    sources: &Sources,
) -> CliResult<String> {
    let (files, input) = sources.resolve(entry.unwrap_or_else(|| sources.project_root()))?;
    let tags = files.catalog().tags();
    let catalog = files.catalog().descriptors();
    let mut schema = ProjectSchema::with_catalog(tags, catalog);
    if entry.is_some() {
        let uri = files.project_uri(&input)?;
        let package = files.compile_entry(&uri)?;
        let blueprint = if let Some(package) = &package {
            if let Some(issue) = package
                .diagnostics
                .iter()
                .find(|item| item.severity == fret_tooling::Severity::Error)
            {
                return Err(issue.to_string().into());
            }
            package.blueprint()?
        } else {
            let mut provider = files.provider()?;
            let LoadOutcome::Ready(blueprint) = load_blueprint(&mut *provider, &uri)? else {
                return Err("entry imports are pending".into());
            };
            Some(blueprint)
        };
        if let Some(blueprint) = blueprint {
            let compiled = blueprint.clone().compile(tags)?;
            let manifest = match template {
                Some(name) => compiled.manifest(name)?,
                None => compiled.manifest_all()?,
            };
            if let Some(package) = &package {
                schema.add_project(package, Some(&manifest))?;
            } else {
                schema.add(&blueprint, &manifest);
            }
        } else if let Some(package) = &package {
            schema.add_project(package, None)?;
        }
    } else if template.is_some() {
        return Err("--component requires --entry".into());
    }
    let mut text = catalog
        .iter()
        .find(|tag| tag.key == symbol || format!("{}::{}", tag.package, tag.key) == symbol)
        .map(symbol_docs)
        .or_else(|| project_symbol_docs(&schema, symbol, tags));
    let mut assets = BuiltinAssetProvider::new();
    let paths = assets
        .manifest()
        .packages
        .iter()
        .flat_map(|package| package.assets.iter().map(|asset| asset.uri.as_str()));
    let stories =
        StoryCatalog::discover_symbol(embedded_story_sources(&mut assets, paths.clone()), symbol)?;
    let mut examples = String::new();
    if stories.iter().next().is_some() {
        let packages = EmbeddedPackages::new(Path::new("registry"), &mut assets, paths)?;
        for story in stories.for_symbol(symbol) {
            let Some(project) = packages.compile_entry(&story.uri, |_| None)? else {
                continue;
            };
            let Some(snippet) = story.project_snippet_for_symbol(symbol, &project) else {
                continue;
            };
            writeln!(
                examples,
                "\n{} ({})\n\n```fret\n{}\n```",
                story.header.title, snippet.uri, snippet.text
            )?;
        }
    }
    if !examples.is_empty() {
        let text = text.get_or_insert_with(String::new);
        // Keep the minimal skin at the end for callers that copy it into a `.fret` file.
        let insert_at = text.find("\n## Minimal Skin\n").unwrap_or(text.len());
        text.insert_str(insert_at, &examples);
    }
    text.ok_or_else(|| format!("unknown symbol {symbol:?}").into())
}

pub(super) fn fmt_run(mut args: impl Iterator<Item = OsString>) -> CliResult<bool> {
    let mut paths = Vec::new();
    let mut check = false;
    let mut output = None;
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("-h" | "--help") => {
                println!("{FMT_USAGE}");
                return Ok(true);
            }
            Some("--check") => check = true,
            Some("-o" | "--output" | "--out") => set_once(
                &mut output,
                PathBuf::from(next(&mut args, &arg)?),
                "--output",
            )?,
            Some(flag) if flag.starts_with('-') => {
                return Err(format!("unknown option {flag:?}").into());
            }
            _ => paths.push(PathBuf::from(arg)),
        }
    }
    if paths.is_empty() || check && output.is_some() {
        return Err(FMT_USAGE.into());
    }
    let mut files = BTreeSet::new();
    for path in paths {
        if path.is_dir() {
            files.extend(asset_files(&path.canonicalize()?, "fret")?);
        } else {
            files.insert(path.canonicalize()?);
        }
    }
    if output.is_some() && files.len() != 1 {
        return Err("--output requires one input file".into());
    }
    let mut candidates = Vec::new();
    let mut unchanged = true;
    for path in files {
        let parent = path.parent().ok_or("expected a source path")?;
        if !check
            && output
                .as_ref()
                .is_none_or(|out| out.canonicalize().as_ref().is_ok_and(|out| out == &path))
        {
            crate::transaction::recover(&crate::transaction::output_root(parent)?)?;
        }
        let original = String::from_utf8(read_source(parent, &path)?)?;
        let formatted = format_source(&original).map_err(|error| {
            let path = path.display();
            match error {
                FormatError::InvalidSyntax(code) => {
                    let code = SourceDiagnosticCode::Syntax(code).as_str();
                    format!("{path}: [{code}] {error}")
                }
                FormatError::InvalidFill(fill) => format!("{path}: [{}] {error}", fill.code()),
                _ => format!("{path}: {error}"),
            }
        })?;
        if let Some(output) = &output {
            if output.canonicalize().ok().as_ref() == Some(&path) {
                if original != formatted {
                    candidates.push(Write {
                        path,
                        before: Some(original.into_bytes()),
                        after: formatted.into_bytes(),
                    });
                }
            } else {
                crate::transaction::replace(output, formatted.into_bytes())?;
            }
        } else if original != formatted {
            unchanged = false;
            if check {
                println!("{}", path.display());
            } else {
                candidates.push(Write {
                    path,
                    before: Some(original.into_bytes()),
                    after: formatted.into_bytes(),
                });
            }
        }
    }
    if let Some(first) = candidates.first() {
        let root = first
            .path
            .ancestors()
            .skip(1)
            .find(|ancestor| {
                candidates
                    .iter()
                    .all(|write| write.path.starts_with(ancestor))
            })
            .ok_or("formatted files must share a filesystem root")?
            .to_owned();
        let root = crate::transaction::output_root(&root)?;
        publish(root.path(), candidates)?;
    }
    Ok(!check || unchanged)
}
