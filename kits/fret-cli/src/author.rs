use std::{
    collections::BTreeSet,
    ffi::OsString,
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
};

use fret_data::asset::{AssetUri, LoadOutcome, load_blueprint};
use fret_tooling::{
    ProjectSchema,
    catalog::standard_descriptor_catalog,
    diagnostics::SourceDiagnosticCode,
    docs::symbol_docs,
    format::{FormatError, format_source},
    project_symbol_docs, standard_tags,
    stories::StoryCatalog,
};
use fret_ui_assets::BuiltinAssetProvider;

use crate::{
    CliResult,
    files::{Sources, asset_files, read_source},
    next, set_once, source_option,
    transaction::{Write, publish},
    utf8,
};

pub(super) const DOCS_USAGE: &str = "Usage: fret docs <symbol> [--entry <file.fret>] [--template <name>] [--root <dir>] [--package @org/pkg=<dir>]... [--builtin]";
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
            Some("--template") => {
                set_once(&mut template, utf8(next(&mut args, &arg)?)?, "--template")?
            }
            Some("--root" | "--package" | "--builtin") => {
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
    let tags = standard_tags();
    let mut schema = ProjectSchema::new(&tags);
    if let Some(entry) = entry {
        let (files, input) = sources.resolve(entry)?;
        let uri = files.project_uri(&input)?;
        let mut provider = files.into_provider()?;
        let LoadOutcome::Ready(blueprint) = load_blueprint(&mut *provider, &uri)? else {
            return Err("entry imports are pending".into());
        };
        let compiled = blueprint.clone().compile(&tags)?;
        let manifest = match template {
            Some(name) => compiled.manifest(name)?,
            None => compiled.manifest_all()?,
        };
        schema.add(&blueprint, &manifest);
    } else if template.is_some() {
        return Err("--template requires --entry".into());
    }
    let catalog = standard_descriptor_catalog();
    let mut text = catalog
        .iter()
        .find(|tag| tag.key == symbol || format!("{}::{}", tag.package, tag.key) == symbol)
        .map(|tag| {
            let mut docs = symbol_docs(tag);
            let slot = match tag.key.as_str() {
                "host_slot" => Some("    host_slot { key: \"control\" }\n"),
                "render_slot" => Some("    render_slot { key: \"control\"; id: 0; }\n"),
                _ => None,
            };
            if let Some(slot) = slot
                && let Some((reference, _)) = docs.split_once("\n## Minimal Skin\n")
            {
                docs.truncate(reference.len());
                let _ = writeln!(docs, "\n## Minimal Skin\n\n```fret\n@fret(1)\n\ntemplate MinimalSkin {{\n{slot}}}\n```");
            }
            docs
        })
        .or_else(|| project_symbol_docs(&schema, symbol, &tags));
    let mut assets = BuiltinAssetProvider::new();
    let catalog = StoryCatalog::discover_symbol(assets.story_sources(), symbol)?;
    let mut examples = String::new();
    for story in catalog.for_symbol(symbol) {
        let LoadOutcome::Ready(blueprint) = load_blueprint(&mut assets, &story.uri)? else {
            return Err(format!("{}: story imports are pending", story.uri).into());
        };
        let compiled = blueprint.compile(&tags)?;
        let Some(snippet) = story.linked_snippet_for_symbol(symbol, &compiled)? else {
            continue;
        };
        writeln!(
            examples,
            "\n{} ({})\n\n```fret\n{}\n```",
            story.header.title, snippet.uri, snippet.text,
        )?;
    }
    if text.is_none() && examples.is_empty() && sources.builtin {
        let (files, _) = sources.resolve(Path::new("@fret-ui/app/index.fret"))?;
        let mut provider = files.into_provider()?;
        for package in ["app", "studio", "icons"] {
            let uri = AssetUri::new(&format!("@fret-ui/{package}/index.fret"))?;
            if let LoadOutcome::Ready(blueprint) = load_blueprint(&mut *provider, &uri)? {
                let compiled = blueprint.clone().compile(&tags)?;
                schema.add(&blueprint, &compiled.manifest_all()?);
            }
        }
        text = project_symbol_docs(&schema, symbol, &tags);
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
        let original = String::from_utf8(read_source(parent, &path)?)?;
        let formatted = format_source(&original).map_err(|error| {
            let path = path.display();
            match error {
                FormatError::InvalidSyntax(code) => {
                    let code = SourceDiagnosticCode::Syntax(code).as_str();
                    format!("{path}: [{code}] {error}")
                }
                _ => format!("{path}: {error}"),
            }
        })?;
        if let Some(output) = &output {
            if fs::read(output).ok().as_deref() != Some(formatted.as_bytes()) {
                fs::write(output, formatted)?;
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
        publish(&root, candidates)?;
    }
    Ok(!check || unchanged)
}
