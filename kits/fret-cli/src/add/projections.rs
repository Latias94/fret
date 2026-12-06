use std::collections::BTreeMap;

use fret_tooling::{
    sha256,
    upgrade::{
        FileTree, NativeUpgradeFs, ProjectionSnapshot, ProjectionSource, UpgradeError, UpgradeFs,
        UpgradeState,
    },
};

use super::{
    AddMode, RegistryLock, blueprints,
    path::{MAX_ASSET_BYTES, join, package_path, portable_path, read_file},
    registry::{self, Recipe},
    source::{CommandTransport, Origin},
};
use crate::{CliResult, files::PinnedDirectory, transaction::Write};

pub(crate) const STORE: &str = ".fret-upgrade";
const GENERATION_PREFIX: &str = ".fret-import-";

pub(super) fn generation_directory(nominal: &str, address: &str) -> String {
    let parent = nominal.rsplit_once('/').map_or("", |(parent, _)| parent);
    join(parent, &format!("{GENERATION_PREFIX}{address}"))
}

pub(super) fn check_install_directory(directory: &str) -> CliResult<()> {
    if directory
        .split('/')
        .any(|part| part.to_ascii_lowercase().starts_with(GENERATION_PREFIX))
    {
        return Err(format!("registry install directory {directory:?} is reserved").into());
    }
    Ok(())
}

pub(super) fn package_tree(
    recipe: &Recipe,
    directory: &str,
    files: &FileTree,
) -> CliResult<FileTree> {
    recipe
        .files
        .iter()
        .map(|asset| {
            let path = join(directory, &asset.path);
            let bytes = files
                .get(&path)
                .ok_or_else(|| format!("missing projected asset {path}"))?;
            Ok((asset.path.clone(), bytes.clone()))
        })
        .collect()
}

pub(super) fn projection_source(recipe: &Recipe, origin: &Origin) -> CliResult<ProjectionSource> {
    let revision = match origin {
        Origin::Builtin { .. } => sha256(&serde_json::to_vec(recipe)?),
        Origin::Local {
            manifest_sha256, ..
        }
        | Origin::Https {
            manifest_sha256, ..
        } => manifest_sha256.clone(),
        Origin::Git { commit, .. } => commit.clone(),
    };
    Ok(ProjectionSource {
        package: recipe.id.clone(),
        version: recipe.version.clone(),
        revision,
        entry: recipe.entry.clone(),
    })
}

type Capture = (ProjectionSource, FileTree, String);

pub(super) fn capture(
    workspace: &PinnedDirectory,
    lock: &RegistryLock,
    captures: Vec<Capture>,
    files: &FileTree,
) -> CliResult<(Vec<u8>, Vec<Write>)> {
    let mut lock_bytes = serde_json::to_vec_pretty(lock)?;
    lock_bytes.push(b'\n');
    let mut writes = BTreeMap::new();
    for (source, base, directory) in captures {
        let installed = base
            .keys()
            .map(|path| {
                let output = join(&directory, path);
                let bytes = files
                    .get(&output)
                    .ok_or_else(|| format!("missing install output {output}"))?;
                Ok((path.clone(), bytes.clone()))
            })
            .collect::<CliResult<FileTree>>()?;
        let state = UpgradeState::capture(&lock_bytes, source, &base, &installed)?;
        lock_bytes = state.lock;
        for bytes in state.base.into_values().chain([state.snapshot]) {
            let digest = sha256(&bytes);
            let path = join(STORE, &digest);
            if writes.contains_key(&path) {
                continue;
            }
            workspace.verify()?;
            match read_file(workspace.path(), &path, MAX_ASSET_BYTES)? {
                Some(existing) if existing == bytes => {}
                Some(_) => return Err(format!("invalid content at SHA-256 {digest}").into()),
                None => {
                    writes.entry(path.clone()).or_insert_with(|| Write {
                        path: workspace.path().join(path),
                        before: None,
                        after: bytes,
                    });
                }
            }
        }
    }
    Ok((lock_bytes, writes.into_values().collect()))
}

pub(crate) struct InstalledRegistry {
    lock: RegistryLock,
    bytes: Vec<u8>,
}

impl InstalledRegistry {
    pub(crate) fn read(root: &PinnedDirectory) -> CliResult<Self> {
        let (lock, bytes) = RegistryLock::read(root)?;
        lock.validated_index()?;
        Ok(Self {
            lock,
            bytes: bytes.ok_or("missing fret-lock.json; use fret add --mode import first")?,
        })
    }

    pub(crate) fn package(&self, requested: &str) -> CliResult<&str> {
        let recipes = self
            .lock
            .installs
            .iter()
            .filter(|install| install.mode == AddMode::Import)
            .flat_map(|install| &install.recipes)
            .map(|recipe| (recipe.id.as_str(), recipe))
            .collect();
        let package = registry::select(requested, &recipes)
            .map_err(|error| format!("{error} in import installs"))?;
        if !self.lock.install_projections.contains_key(package) {
            return Err(format!(
                "{package} has no recorded projection; rerun fret add --mode import with the original registry revision"
            )
            .into());
        }
        Ok(package)
    }

    pub(crate) fn directory(&self, package: &str) -> &str {
        &self.lock.packages[package]
    }

    pub(crate) fn read_import(
        &self,
        root: &PinnedDirectory,
        package: &str,
    ) -> CliResult<(UpgradeState, ProjectionSnapshot)> {
        read_import(root, package, &self.bytes)
    }

    pub(crate) fn validate_candidate(lock: &[u8]) -> CliResult<()> {
        RegistryLock::decode(lock)?.validated_index()?;
        Ok(())
    }

    pub(crate) fn upstream(
        &self,
        root: &PinnedDirectory,
        package: &str,
        from: Option<&str>,
    ) -> CliResult<(ProjectionSource, FileTree, bool)> {
        let recorded;
        let (from, restrict_local) = if let Some(from) = from {
            (Some(from), false)
        } else {
            recorded = self.recorded_source(package)?;
            let restrict = recorded
                .as_deref()
                .and_then(|source| source.strip_prefix("./"))
                .is_some_and(|path| path.contains('/'));
            (recorded.as_deref(), restrict)
        };
        let mut resolution =
            registry::resolve(root, package, from, &CommandTransport, restrict_local)?;
        let builtin = matches!(resolution.origin, Origin::Builtin { .. });
        let project = blueprints::project(&mut resolution, AddMode::Import, "")?;
        for dependency in resolution
            .recipes
            .iter()
            .filter(|recipe| recipe.id != package)
        {
            let id = &dependency.id;
            let installed = if self.lock.install_projections.contains_key(id) {
                self.read_import(root, id)?.1.source.version
            } else {
                self.lock
                    .installs
                    .iter()
                    .filter(|item| item.mode == AddMode::Import)
                    .flat_map(|item| &item.recipes)
                    .find(|recipe| recipe.id == *id)
                    .ok_or_else(|| format!("{package} requires an import of {id}"))?
                    .version
                    .clone()
            };
            if installed != dependency.version {
                return Err(format!(
                    "{package} requires {id} version {:?}, but the workspace imports {installed:?}; upgrade the dependency first",
                    dependency.version
                )
                .into());
            }
        }
        let recipe = resolution
            .recipes
            .iter()
            .find(|recipe| recipe.id == package)
            .ok_or("missing selected upstream recipe")?;
        Ok((
            projection_source(recipe, &resolution.origin)?,
            package_tree(recipe, package_path(package)?, &project.files)?,
            builtin,
        ))
    }

    fn recorded_source(&self, package: &str) -> CliResult<Option<String>> {
        let mut owners = self.lock.installs.iter().filter(|item| {
            item.mode == AddMode::Import && item.recipes.iter().any(|recipe| recipe.id == package)
        });
        if let Some(direct) = owners.clone().find(|item| item.recipe == package) {
            return recorded_source(&direct.source);
        }
        let first = owners.next().ok_or("missing registry install owner")?;
        let recorded = recorded_source(&first.source)?;
        if owners.any(|item| recorded_source(&item.source).ok().as_ref() != Some(&recorded)) {
            return Err(format!("{package} has different registry owners; pass --from").into());
        }
        Ok(recorded)
    }
}

pub(super) fn read_import(
    root: &PinnedDirectory,
    package: &str,
    expected_lock: &[u8],
) -> CliResult<(UpgradeState, ProjectionSnapshot)> {
    root.verify()?;
    let state = NativeUpgradeFs::new(root.path(), package)?.read()?;
    root.verify()?;
    if state.lock != expected_lock {
        return Err(UpgradeError::Stale.into());
    }
    let snapshot = state.projection()?;
    Ok((state, snapshot))
}

fn recorded_source(origin: &Origin) -> CliResult<Option<String>> {
    match origin {
        Origin::Builtin { .. } => Ok(None),
        Origin::Local { uri: Some(uri), .. } => {
            portable_path(uri)?;
            Ok(Some(format!("./{uri}")))
        }
        Origin::Https { uri, .. } if uri.starts_with("https://") => Ok(Some(uri.clone())),
        _ => Err("pass --from to select the upstream registry revision for this install".into()),
    }
}
