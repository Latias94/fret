use std::{collections::BTreeMap, path::Path};

use fret_data::asset::PackageRoots;
use fret_tooling::{
    Severity,
    catalog::ProjectCatalog,
    project::{MANIFEST_FILENAME, MemoryPackageFs, compile_project, read_manifest},
    sha256,
};
use toml::{Table, Value};

use super::{
    path::{join, package_path},
    registry::{Asset, Recipe, Resolution},
};
use crate::CliResult;

pub(super) struct Project {
    pub(super) files: BTreeMap<String, Vec<u8>>,
    packages: BTreeMap<String, String>,
}

impl Project {
    pub(super) fn omit(&mut self, path: &str) {
        self.files.remove(path);
    }

    pub(super) fn validate(&self, catalog: &ProjectCatalog) -> CliResult<()> {
        let mut fs = MemoryPackageFs::new();
        let mut roots = PackageRoots::new();
        for (path, bytes) in &self.files {
            fs.insert_bytes(path.clone(), bytes.clone());
        }
        for package in self.packages.keys() {
            roots.insert(package)?;
        }
        for (id, directory) in &self.packages {
            let compilation = compile_project(&fs, Path::new(directory), |path| {
                self.packages
                    .iter()
                    .find_map(|(package, dir)| {
                        let relative = path.strip_prefix(dir).ok()?.to_str()?;
                        Some(format!("{package}/{relative}"))
                    })
                    .unwrap_or_else(|| path.display().to_string())
            })
            .ok_or_else(|| format!("cannot compile registry package {id}"))?;
            if let Some(issue) = crate::check::project_diagnostics(&compilation, &roots, catalog)
                .into_iter()
                .find(|issue| issue.severity == Severity::Error)
            {
                return Err(issue.to_string().into());
            }
        }
        Ok(())
    }
}

pub(super) fn project(
    resolution: &mut Resolution,
    dest: &str,
    catalog: &ProjectCatalog,
) -> CliResult<Project> {
    let packages = resolution
        .recipes
        .iter()
        .map(|recipe| Ok((recipe.id.clone(), join(dest, package_path(&recipe.id)?))))
        .collect::<CliResult<BTreeMap<_, _>>>()?;
    let mut project = Project {
        files: BTreeMap::new(),
        packages,
    };
    let mut incoming = std::mem::take(&mut resolution.files);
    for recipe in &mut resolution.recipes {
        let directory = &project.packages[&recipe.id];
        for asset in &recipe.files {
            let name = format!("{}/{}", recipe.id, asset.path);
            let bytes = incoming
                .remove(&name)
                .ok_or_else(|| format!("missing verified asset {name}"))?;
            if project
                .files
                .insert(join(directory, &asset.path), bytes)
                .is_some()
            {
                return Err(format!("registry assets collide at {name}").into());
            }
        }
        let path = join(directory, MANIFEST_FILENAME);
        let manifest = projected_manifest(
            recipe,
            &project.packages,
            project.files.get(&path).map(Vec::as_slice),
        )?;
        if let Some(asset) = recipe
            .files
            .iter_mut()
            .find(|asset| asset.path == MANIFEST_FILENAME)
        {
            asset.sha256 = sha256(&manifest);
        } else {
            recipe.files.push(Asset {
                path: MANIFEST_FILENAME.into(),
                uri: format!("{}/{MANIFEST_FILENAME}", recipe.id),
                sha256: sha256(&manifest),
            });
            recipe
                .files
                .sort_by(|left, right| left.path.cmp(&right.path));
        }
        project.files.insert(path, manifest);
    }
    project.validate(catalog)?;
    Ok(project)
}

fn projected_manifest(
    recipe: &Recipe,
    packages: &BTreeMap<String, String>,
    bytes: Option<&[u8]>,
) -> CliResult<Vec<u8>> {
    let mut manifest: Table = if let Some(bytes) = bytes {
        let text = std::str::from_utf8(bytes)?;
        let authored = read_manifest(text)?;
        let [major, minor, patch] = authored.version;
        if authored.name != recipe.id || format!("{major}.{minor}.{patch}") != recipe.version {
            return Err(format!("{}: registry identity differs from fret.toml", recipe.id).into());
        }
        let entry = authored
            .entry
            .as_ref()
            .or_else(|| authored.exports.get("."));
        if entry != Some(&recipe.entry) {
            return Err(format!(
                "{}: registry entry differs from the manifest entry or public facade",
                recipe.id
            )
            .into());
        }
        if !authored
            .dependencies
            .keys()
            .eq(recipe.dependencies.iter().map(|dep| &dep.recipe))
        {
            return Err(
                format!("{}: registry dependencies differ from fret.toml", recipe.id).into(),
            );
        }
        toml::from_str(text)?
    } else {
        let mut package = Table::new();
        package.insert("name".into(), recipe.id.clone().into());
        package.insert("version".into(), recipe.version.clone().into());
        package.insert("role".into(), "library".into());
        let mut exports = Table::new();
        exports.insert(".".into(), recipe.entry.clone().into());
        for asset in &recipe.files {
            if let Some(path) = asset
                .path
                .strip_prefix("src/")
                .filter(|path| path.ends_with(".fret"))
            {
                exports.insert(format!("./{path}"), asset.path.clone().into());
            } else if asset.path.ends_with(".fret") {
                return Err(format!("{}: {} must be under src/", recipe.id, asset.path).into());
            }
        }
        Table::from_iter([
            ("package".into(), Value::Table(package)),
            ("exports".into(), Value::Table(exports)),
        ])
    };
    let root = &packages[&recipe.id];
    if !recipe.dependencies.is_empty() {
        let dependencies = manifest
            .entry("dependencies")
            .or_insert_with(|| Value::Table(Table::new()))
            .as_table_mut()
            .ok_or("expected manifest dependencies table")?;
        for dependency in &recipe.dependencies {
            let destination = &packages[&dependency.recipe];
            let path = relative_reference(root, destination);
            let spec = dependencies
                .entry(dependency.recipe.clone())
                .or_insert_with(|| Value::String(dependency.version.clone()));
            if let Value::String(version) = spec {
                *spec = Value::Table(Table::from_iter([(
                    "version".into(),
                    Value::String(version.clone()),
                )]));
            }
            spec.as_table_mut()
                .ok_or("expected manifest dependency table")?
                .insert("path".into(), path.into());
        }
    }
    Ok(toml::to_string(&manifest)?.into_bytes())
}

fn relative_reference(from: &str, to: &str) -> String {
    let mut from = from.split('/').peekable();
    let mut to = to.split('/').peekable();
    while from.peek().is_some() && from.peek() == to.peek() {
        from.next();
        to.next();
    }
    from.map(|_| "..").chain(to).collect::<Vec<_>>().join("/")
}
