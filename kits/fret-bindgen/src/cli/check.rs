use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

use fret_bindgen::{Options, ProjectSchema};
use fret_data::{
    UiBlueprint,
    asset::{AssetProvider, AssetStatus, LoadOutcome, load_blueprint},
    parse_blueprint,
};

use super::{
    CliResult,
    files::{Sources, package_path},
    write_output,
};

pub(super) fn run(
    input: &Path,
    sources: &Sources,
    options: &Options,
    deny_warnings: bool,
    schema_output: Option<Option<PathBuf>>,
) -> CliResult<bool> {
    let (mut files, path) = sources.resolve(input)?;
    let project = !package_path(&path) && path.is_dir();
    let paths = if project {
        let directory = files.project_directory(&path)?;
        files.mount_builtin_registry(&directory)?;
        source_files(&directory)?
    } else {
        vec![path]
    };
    let uris = paths
        .iter()
        .map(|path| files.project_uri(path))
        .collect::<CliResult<Vec<_>>>()?;
    let mut provider = files.into_provider()?;
    let mut errors = BTreeSet::new();
    let mut warnings = BTreeSet::new();
    let mut candidates = BTreeMap::new();
    let mut imported = BTreeSet::new();
    for uri in uris {
        if project && imported.contains(uri.as_str()) {
            continue;
        }
        match load_blueprint(&mut *provider, &uri) {
            Ok(LoadOutcome::Ready(blueprint)) => {
                let files: BTreeSet<_> = blueprint
                    .declarations
                    .iter()
                    .map(|node| node.span.file_id)
                    .collect();
                // Theme imports project only styles and tokens. A file imported only as a
                // palette still needs a standalone check of its other declarations.
                for dep in blueprint
                    .dependencies
                    .iter()
                    .filter(|dep| dep.file_id != 0 && files.contains(&dep.file_id))
                {
                    imported.insert(dep.uri.as_str().to_owned());
                    candidates.remove(dep.uri.as_str());
                }
                candidates.insert(uri.as_str().to_owned(), blueprint);
            }
            Ok(LoadOutcome::Pending { .. }) => {
                errors.insert(format!("{uri}: waiting for an imported asset"));
            }
            Err(error) => {
                errors.insert(error.to_string());
            }
        }
    }
    let mut schema = schema_output
        .as_ref()
        .map(|_| ProjectSchema::new(&options.custom_tags));
    let mut entry_found = options.entry.is_none();
    let mut palettes = BTreeMap::new();
    for (uri, blueprint) in candidates {
        let compiled = match blueprint.clone().compile(&options.custom_tags) {
            Ok(compiled) => compiled,
            Err(error) => {
                errors.insert(error.to_string());
                continue;
            }
        };
        let palette_tokens = palette_tokens(&mut *provider, &blueprint, &mut palettes)?;
        let mut analysis = compiled.analyze_with_tokens(palette_tokens.iter().map(String::as_str));
        errors.extend(analysis.errors.drain(..).map(|error| error.to_string()));
        warnings.extend(
            analysis
                .warnings
                .drain(..)
                .map(|warning| warning.to_string()),
        );
        if let Some(entry) = &options.entry {
            match compiled.manifest(entry) {
                Ok(manifest) => {
                    entry_found = true;
                    if let Some(schema) = &mut schema {
                        schema.add(&blueprint, &manifest);
                    }
                    continue;
                }
                Err(error) if !project => {
                    errors.insert(format!("{uri}: {}", error.message));
                }
                Err(_) => {}
            }
        }
        if let Some(schema) = &mut schema {
            schema.add(&blueprint, &compiled.manifest_all()?);
        }
    }
    if !entry_found
        && errors.is_empty()
        && let Some(entry) = &options.entry
    {
        errors.insert(format!("{}: unknown template `{entry}`", input.display()));
    }
    for warning in &warnings {
        eprintln!("warning: {warning}");
    }
    for error in &errors {
        eprintln!("error: {error}");
    }
    let success = errors.is_empty() && (!deny_warnings || warnings.is_empty());
    if success && let (Some(schema), Some(file)) = (schema, schema_output) {
        write_output(file.as_deref(), &schema.to_json()?)?;
    }
    Ok(success)
}

fn source_files(root: &Path) -> CliResult<Vec<PathBuf>> {
    let mut directories = vec![root.to_owned()];
    let mut files = Vec::new();
    while let Some(directory) = directories.pop() {
        for entry in fs::read_dir(directory)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            let path = entry.path();
            if kind.is_dir() {
                directories.push(path);
            } else if kind.is_file() && path.extension().is_some_and(|ext| ext == "fret") {
                files.push(path);
            }
        }
    }
    if files.is_empty() {
        return Err(format!("{}: no .fret files found", root.display()).into());
    }
    files.sort();
    Ok(files)
}

fn palette_tokens(
    provider: &mut dyn AssetProvider,
    blueprint: &UiBlueprint,
    cache: &mut BTreeMap<String, BTreeSet<String>>,
) -> CliResult<BTreeSet<String>> {
    let mut tokens = BTreeSet::new();
    for dep in &blueprint.dependencies {
        // The two registry catalogs are intentionally palette-independent. Check their token
        // contract against the real companion palettes from the same layer/namespace.
        let package = match dep.uri.package_id() {
            Some(package @ ("@fret-ui/app" | "@fret-ui/studio")) => package,
            _ => continue,
        };
        if !cache.contains_key(package) {
            let mut common: Option<BTreeSet<String>> = None;
            for name in ["dark", "light"] {
                let uri = format!("{package}/themes/{name}.fret");
                let declared: BTreeSet<_> = match provider.fetch(&uri) {
                    AssetStatus::Ready { bytes, .. } => {
                        let text = std::str::from_utf8(bytes.as_ref())
                            .map_err(|error| format!("{uri}: {error}"))?;
                        let palette =
                            parse_blueprint(text).map_err(|error| format!("{uri}: {error}"))?;
                        palette
                            .declarations("tokens")
                            .flat_map(|block| &block.children)
                            .map(|token| token.tag.trim_start_matches('$').to_owned())
                            .collect()
                    }
                    AssetStatus::NotFound => BTreeSet::new(),
                    AssetStatus::Error(error) => return Err(format!("{uri}: {error}").into()),
                    AssetStatus::Pending => {
                        return Err(format!("{uri}: waiting for palette").into());
                    }
                };
                common = Some(match common {
                    None => declared,
                    Some(mut common) => {
                        common.retain(|token| declared.contains(token));
                        common
                    }
                });
            }
            cache.insert(package.to_owned(), common.unwrap_or_default());
        }
        for name in &cache[package] {
            let name = if dep.namespace.is_empty() {
                format!("${name}")
            } else {
                format!("${}::{name}", dep.namespace)
            };
            tokens.insert(name);
        }
    }
    Ok(tokens)
}
