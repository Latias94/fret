use std::collections::{BTreeMap, BTreeSet};

use fret_data::{
    BlueprintEntry, BlueprintNode, PropExpr, SandboxPolicy, UiValue,
    asset::{
        AssetBytes, AssetRef, AssetUri, LoadOutcome, MemoryAssetProvider, PackageRoots,
        load_blueprint_with_policy,
    },
    parse_blueprint,
};
use fret_tooling::{Source, TextEdit};

use super::{
    AddMode,
    path::{join, package_path},
    registry::{Recipe, Resolution},
};
use crate::CliResult;

pub(super) struct Project {
    pub(super) files: BTreeMap<String, Vec<u8>>,
    roots: PackageRoots,
    modules: Vec<Module>,
}

struct Module {
    path: String,
    uri: String,
    entry: bool,
}

impl Project {
    pub(super) fn validate(&self) -> CliResult<()> {
        let mut provider = MemoryAssetProvider::new(self.roots.clone());
        let mut policy = SandboxPolicy::default();
        let mut entries = BTreeSet::new();
        let mut modules = BTreeSet::new();
        for module in &self.modules {
            provider.insert(
                &module.uri,
                AssetBytes::Shared(self.files[&module.path].as_slice().into()),
            )?;
            policy.allow_asset(module.uri.as_str());
            if module.entry {
                entries.insert(module.uri.as_str());
            } else {
                modules.insert(module.uri.as_str());
            }
        }
        validate_modules(&entries, &modules, &mut provider, &policy)
    }
}

pub(super) fn project(
    resolution: &mut Resolution,
    mode: AddMode,
    dest: &str,
) -> CliResult<Project> {
    let mut roots = PackageRoots::new();
    let mut destinations = BTreeMap::new();
    for recipe in &resolution.recipes {
        roots.insert(&recipe.id)?;
        let directory = join(dest, package_path(&recipe.id)?);
        for asset in &recipe.files {
            destinations.insert(
                format!("{}/{}", recipe.id, asset.path),
                join(&directory, &asset.path),
            );
        }
    }
    let context = References {
        roots: &roots,
        destinations: &destinations,
        host_assets: &resolution.host_assets,
        mode,
    };
    let mut project = Project {
        files: BTreeMap::new(),
        roots: match mode {
            AddMode::Copy => PackageRoots::new(),
            AddMode::Import => roots.clone(),
        },
        modules: Vec::new(),
    };
    let mut incoming = std::mem::take(&mut resolution.files);
    for recipe in &resolution.recipes {
        for asset in &recipe.files {
            let name = format!("{}/{}", recipe.id, asset.path);
            let mut bytes = incoming
                .remove(&name)
                .ok_or_else(|| format!("missing verified asset {name}"))?;
            let path = &destinations[&name];
            if asset.path.ends_with(".fret") {
                let uri = roots.resolve(&name)?;
                if let Some(rewritten) = context.check(recipe, &uri, &bytes)? {
                    bytes = rewritten;
                }
                let projected = match mode {
                    AddMode::Copy => path,
                    AddMode::Import => &name,
                };
                project.modules.push(Module {
                    path: path.clone(),
                    uri: projected.clone(),
                    entry: asset.path == recipe.entry,
                });
            }
            if project.files.insert(path.clone(), bytes).is_some() {
                return Err(format!("registry assets collide at {path}").into());
            }
        }
    }
    project.validate()?;
    Ok(project)
}

struct References<'a> {
    roots: &'a PackageRoots,
    destinations: &'a BTreeMap<String, String>,
    host_assets: &'a BTreeSet<String>,
    mode: AddMode,
}

impl References<'_> {
    fn check(&self, recipe: &Recipe, uri: &AssetUri, bytes: &[u8]) -> CliResult<Option<Vec<u8>>> {
        let source = std::str::from_utf8(bytes).map_err(|error| format!("{uri}: {error}"))?;
        let document = parse_blueprint(source).map_err(|error| format!("{uri}: {error}"))?;
        let mut edits = Vec::new();
        let mut pending: Vec<_> = document.declarations.iter().collect();
        while let Some(node) = pending.pop() {
            for entry in node.entries.iter() {
                if let Some(edit) = self.check_entry(recipe, uri, node, entry)? {
                    edits.push(edit);
                }
            }
            pending.extend(&node.children);
        }
        if edits.is_empty() {
            return Ok(None);
        }
        let source = Source::new(uri.as_str(), source);
        let rewritten = source.apply(source.version(), &edits)?;
        Ok(Some(rewritten.text().as_bytes().to_vec()))
    }

    fn check_entry(
        &self,
        recipe: &Recipe,
        document: &AssetUri,
        node: &BlueprintNode,
        entry: &BlueprintEntry,
    ) -> CliResult<Option<TextEdit>> {
        let literal;
        let reference = match &entry.value {
            PropExpr::Asset(reference) => reference,
            // The motion compiler also resolves a keyframe marker's positional string as an asset.
            PropExpr::Literal(UiValue::Str(uri)) if node.tag == "cue" && entry.name.is_none() => {
                literal = AssetRef::new(uri)
                    .map_err(|error| format!("{document}: cue {uri:?}: {error}"))?;
                &literal
            }
            _ => return Ok(None),
        };
        let target = self
            .roots
            .resolve_ref(document, reference)
            .map_err(|error| format!("{document}: asset {:?}: {error}", reference.as_str()))?;
        let package = target.package_id().ok_or_else(|| {
            format!("{document}: asset {target} is outside the registry package sandbox")
        })?;
        if package != recipe.id
            && !recipe
                .dependencies
                .iter()
                .any(|dependency| dependency.recipe == package)
        {
            return Err(
                format!("{document}: {target} belongs to undeclared dependency {package}").into(),
            );
        }
        let is_import = node.tag == "import" && entry.name.is_none();
        let Some(path) = self.destinations.get(target.as_str()) else {
            if !is_import && self.host_assets.contains(target.as_str()) {
                return Ok(None);
            }
            return Err(format!(
                "{document}: asset {target} is missing from the verified registry files"
            )
            .into());
        };
        if is_import && !target.rel_path().ends_with(".fret") {
            return Err(format!("{document}: import {target} must reference a .fret file").into());
        }
        if self.mode != AddMode::Copy || !reference.as_str().starts_with('@') {
            return Ok(None);
        }
        let from = &self.destinations[document.as_str()];
        let relative = relative_reference(from, path);
        let mut replacement = String::new();
        if let Some(name) = &entry.name {
            replacement.push_str(&serde_json::to_string(name.as_str())?);
            replacement.push('=');
        }
        if let Some(annotation) = &entry.annotation {
            replacement.push('(');
            replacement.push_str(&serde_json::to_string(annotation.as_str())?);
            replacement.push(')');
        }
        replacement.push_str(&serde_json::to_string(&relative)?);
        Ok(Some(TextEdit {
            start: entry.span.start,
            end: entry.span.start + entry.span.len,
            replacement,
        }))
    }
}

fn relative_reference(from: &str, to: &str) -> String {
    let from_dir = from.rsplit_once('/').map_or("", |(dir, _)| dir);
    let mut from = from_dir
        .split('/')
        .filter(|segment| !segment.is_empty())
        .peekable();
    let mut to = to.split('/').peekable();
    while from.peek().is_some() && from.peek() == to.peek() {
        from.next();
        to.next();
    }
    from.map(|_| "..").chain(to).collect::<Vec<_>>().join("/")
}

fn validate_modules(
    entries: &BTreeSet<&str>,
    modules: &BTreeSet<&str>,
    provider: &mut MemoryAssetProvider,
    policy: &SandboxPolicy,
) -> CliResult<()> {
    use fret_data::asset::AssetProvider as _;

    let tags = fret_tooling::standard_tags();
    let mut loaded = BTreeSet::new();
    for name in entries.iter().chain(modules) {
        let entry = entries.contains(name);
        if !entry && loaded.contains(*name) {
            continue;
        }
        let uri = provider.package_roots().resolve(name)?;
        let LoadOutcome::Ready(blueprint) = load_blueprint_with_policy(provider, &uri, policy)
            .map_err(|error| format!("{uri}: {error}"))?
        else {
            return Err(format!("{uri}: unresolved registry imports").into());
        };
        loaded.extend(
            blueprint
                .dependencies
                .iter()
                .map(|dependency| dependency.uri.as_str().to_owned()),
        );
        if entry {
            blueprint
                .compile(&tags)
                .map_err(|error| format!("{uri}: {error}"))?;
        }
    }
    Ok(())
}
