use std::collections::{BTreeMap, BTreeSet};

use fret_data::asset::{AssetProvider, AssetStatus};
use fret_tooling::{
    project::{MANIFEST_FILENAME, read_manifest},
    sha256,
};
use fret_ui_assets::BuiltinAssetProvider;
use serde::{Deserialize, Serialize};

use super::{
    path::{MAX_ASSET_BYTES, package_path, portable_path},
    source::{Origin, Source, Transport},
};
use crate::{CliResult, files::PinnedDirectory};

const MAX_DEPENDENCY_DEPTH: usize = 32;
const MAX_REGISTRY_BYTES: usize = 256 * 1024 * 1024;
const MAX_FILES: usize = 4096;

/// The manifest schema uses exact versions and paths relative to the source manifest.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    schema_version: u32,
    recipes: Vec<Recipe>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Recipe {
    pub id: String,
    pub version: String,
    pub license: String,
    pub entry: String,
    #[serde(default)]
    pub dependencies: Vec<Dependency>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub required_kits: Vec<String>,
    pub files: Vec<Asset>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Dependency {
    pub recipe: String,
    pub version: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Asset {
    pub path: String,
    pub uri: String,
    pub sha256: String,
}

pub(super) struct Resolution {
    pub selected: String,
    pub origin: Origin,
    pub recipes: Vec<Recipe>,
    pub files: BTreeMap<String, Vec<u8>>,
}

pub(super) fn resolve(
    root: &PinnedDirectory,
    requested: &str,
    from: Option<&str>,
    transport: &dyn Transport,
    restrict_local: bool,
) -> CliResult<Resolution> {
    let mut source = Source::open(root, from, transport, restrict_local)?;
    let (manifest, origin) = match &source {
        Source::Builtin(provider) => builtin_manifest(provider)?,
        _ => {
            let (bytes, origin) = source.manifest()?;
            let manifest = serde_json::from_slice(&bytes)
                .map_err(|error| format!("invalid registry manifest: {error}"))?;
            (manifest, origin)
        }
    };
    if manifest.schema_version != 1 {
        return Err(format!(
            "unsupported registry schema_version {}",
            manifest.schema_version
        )
        .into());
    }
    let mut recipes = BTreeMap::new();
    for recipe in &manifest.recipes {
        package_path(&recipe.id)?;
        if recipes.insert(recipe.id.as_str(), recipe).is_some() {
            return Err(format!("duplicate registry recipe {:?}", recipe.id).into());
        }
    }
    let selected = select(requested, &recipes)?;
    let mut resolved = BTreeMap::new();
    visit(selected, &recipes, &mut Vec::new(), &mut resolved)?;

    let builtin = matches!(origin, Origin::Builtin { .. });
    let mut files = BTreeMap::new();
    let mut remaining = MAX_REGISTRY_BYTES;
    let recipes = resolved
        .into_values()
        .map(|(recipe, _)| {
            let mut recipe = recipe.clone();
            recipe.validate()?;
            recipe
                .dependencies
                .sort_by(|left, right| left.recipe.cmp(&right.recipe));
            recipe
                .files
                .sort_by(|left, right| left.path.cmp(&right.path));
            recipe.required_kits.sort();
            for asset in &recipe.files {
                if files.len() == MAX_FILES {
                    return Err(format!("registry install exceeds {MAX_FILES} files").into());
                }
                let name = format!("{}/{}", recipe.id, asset.path);
                if builtin && asset.uri != name {
                    return Err(
                        format!("unexpected built-in URI {:?} for {name}", asset.uri).into(),
                    );
                }
                let limit = MAX_ASSET_BYTES.min(remaining);
                let bytes = source.asset(&asset.uri, limit)?;
                if bytes.len() > limit || sha256(&bytes) != asset.sha256 {
                    return Err(format!(
                        "checksum or size mismatch for {name} from {:?}",
                        asset.uri
                    )
                    .into());
                }
                remaining -= bytes.len();
                files.insert(name, bytes);
            }
            Ok(recipe)
        })
        .collect::<CliResult<_>>()?;
    Ok(Resolution {
        selected: selected.into(),
        origin,
        recipes,
        files,
    })
}

impl Recipe {
    pub(super) fn validate(&self) -> CliResult<()> {
        package_path(&self.id)?;
        if self.version.trim().is_empty() || self.license.trim().is_empty() {
            return Err(format!("recipe {} requires a version and license", self.id).into());
        }
        portable_path(&self.entry)?;
        if !self.entry.ends_with(".fret")
            || !self.files.iter().any(|asset| asset.path == self.entry)
        {
            return Err(format!(
                "recipe {} must list its .fret entry {:?}",
                self.id, self.entry
            )
            .into());
        }
        let mut names = BTreeSet::new();
        for asset in &self.files {
            portable_path(&asset.path)?;
            if !valid_digest(&asset.sha256) {
                return Err(format!("invalid SHA-256 for {}/{}", self.id, asset.path).into());
            }
            if !names.insert(asset.path.to_lowercase()) {
                return Err(format!("duplicate file {}/{}", self.id, asset.path).into());
            }
        }
        let mut dependencies = BTreeSet::new();
        for dependency in &self.dependencies {
            package_path(&dependency.recipe)?;
            if !dependencies.insert(&dependency.recipe) {
                return Err(
                    format!("duplicate dependency {} in {}", dependency.recipe, self.id).into(),
                );
            }
        }
        Ok(())
    }
}

pub(super) fn valid_digest(digest: &str) -> bool {
    digest.len() == 64
        && digest
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

pub(super) fn select<'a>(
    requested: &str,
    recipes: &BTreeMap<&'a str, &Recipe>,
) -> CliResult<&'a str> {
    if let Some((&id, _)) = recipes.get_key_value(requested) {
        return Ok(id);
    }
    let mut matches = recipes.keys().copied().filter(|id| {
        id.split_once('/')
            .is_some_and(|(_, name)| name == requested)
    });
    match (matches.next(), matches.next()) {
        (Some(id), None) => Ok(id),
        (Some(first), Some(second)) => Err(format!(
            "ambiguous recipe {requested:?}; use its full package ID ({first}, {second}, ...)"
        )
        .into()),
        _ => Err(format!("unknown registry recipe {requested:?}").into()),
    }
}

type Resolved<'a> = BTreeMap<&'a str, (&'a Recipe, usize)>;

fn visit<'a>(
    id: &'a str,
    recipes: &BTreeMap<&str, &'a Recipe>,
    visiting: &mut Vec<&'a str>,
    resolved: &mut Resolved<'a>,
) -> CliResult<usize> {
    let height = resolved.get(id).map_or(1, |(_, height)| *height);
    if visiting.len() + height > MAX_DEPENDENCY_DEPTH {
        return Err(format!("registry dependency depth exceeds {MAX_DEPENDENCY_DEPTH}").into());
    }
    if resolved.contains_key(id) {
        return Ok(height);
    }
    if visiting.contains(&id) {
        let cycle = visiting
            .iter()
            .copied()
            .chain([id])
            .collect::<Vec<_>>()
            .join(" -> ");
        return Err(format!("registry dependency cycle: {cycle}").into());
    }
    let recipe = recipes
        .get(id)
        .copied()
        .ok_or_else(|| format!("missing registry recipe {id}"))?;
    visiting.push(id);
    let mut height = 1;
    for dependency in &recipe.dependencies {
        let target = recipes.get(dependency.recipe.as_str()).ok_or_else(|| {
            format!(
                "{} depends on missing recipe {}",
                recipe.id, dependency.recipe
            )
        })?;
        if target.version != dependency.version {
            return Err(format!(
                "{} requires {} version {:?}, but the registry has {:?}",
                recipe.id, dependency.recipe, dependency.version, target.version
            )
            .into());
        }
        height = height.max(1 + visit(&dependency.recipe, recipes, visiting, resolved)?);
    }
    visiting.pop();
    resolved.insert(id, (recipe, height));
    Ok(height)
}

fn builtin_manifest(provider: &BuiltinAssetProvider) -> CliResult<(Manifest, Origin)> {
    let catalog = provider.manifest();
    let version = &catalog.version;
    let mut reader = BuiltinAssetProvider::new();
    let mut manifests = BTreeMap::new();
    for package in &catalog.packages {
        let id = &package.package_id;
        let uri = format!("{id}/{MANIFEST_FILENAME}");
        let AssetStatus::Ready { bytes, .. } = reader.fetch(&uri) else {
            return Err(format!("missing embedded manifest {uri}").into());
        };
        let manifest = read_manifest(std::str::from_utf8(bytes.as_ref())?)?;
        if manifest.name != *id {
            return Err(format!("{uri}: package name must be {id}").into());
        }
        manifests.insert(id.as_str(), manifest);
    }
    let mut recipes = Vec::new();
    for package in &catalog.packages {
        let id = &package.package_id;
        let package_prefix = format!("{id}/");
        let files = package
            .assets
            .iter()
            .map(|entry| {
                let path = entry
                    .uri
                    .strip_prefix(&package_prefix)
                    .ok_or_else(|| format!("invalid built-in asset URI {:?}", entry.uri))?;
                Ok(Asset {
                    path: path.into(),
                    uri: entry.uri.clone(),
                    sha256: entry.content_hash.clone(),
                })
            })
            .collect::<CliResult<Vec<_>>>()?;
        let manifest = &manifests[id.as_str()];
        let entry = manifest
            .exports
            .get(".")
            .or(manifest.entry.as_ref())
            .ok_or_else(|| format!("{id}: missing package entry or root export"))?;
        recipes.push(Recipe {
            id: id.clone(),
            version: package_version(manifest),
            license: "MIT OR Apache-2.0".into(),
            entry: entry.clone(),
            dependencies: manifest
                .dependencies
                .keys()
                .map(|name| {
                    let dependency = manifests
                        .get(name.as_str())
                        .ok_or_else(|| format!("{id}: missing embedded dependency {name}"))?;
                    Ok(Dependency {
                        recipe: name.clone(),
                        version: package_version(dependency),
                    })
                })
                .collect::<CliResult<_>>()?,
            required_kits: package.required_kits.clone(),
            files,
        });
    }
    Ok((
        Manifest {
            schema_version: 1,
            recipes,
        },
        Origin::Builtin {
            version: version.clone(),
        },
    ))
}

fn package_version(manifest: &fret_tooling::project::PackageManifest) -> String {
    let [major, minor, patch] = manifest.version;
    format!("{major}.{minor}.{patch}")
}
