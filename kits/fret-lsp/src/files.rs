use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{self, Read, Write},
    path::{Component, Path, PathBuf},
    sync::{Arc, OnceLock},
};

use fret_data::asset::{AssetBytes, AssetProvider, AssetRef, AssetStatus, AssetUri, PackageRoots};
use fret_tooling::{
    catalog::{
        CONTROL_CATALOG_SUFFIX, ProjectCatalog, ProjectCatalogError, discover_project_manifest,
    },
    project::{
        EmbeddedPackages, MANIFEST_FILENAME, PackageManifest, package_import, read_manifest,
    },
    registry_lock::{FRET_LOCK_FILE, read_package_mappings},
    sha256,
};
use fret_ui_assets::{AssetKind, BuiltinAssetProvider};
use tempfile::TempDir;
use tower_lsp_server::ls_types::Uri;

const MAX_SOURCE_BYTES: u64 = 64 * 1024 * 1024;
const MAX_LOCK_BYTES: u64 = 16 * 1024 * 1024;

#[derive(Debug)]
pub(crate) struct Files {
    pub(crate) root: PathBuf,
    packages: BTreeMap<String, PathBuf>,
    manifests: BTreeMap<PathBuf, PackageManifest>,
    builtin_manifests: BTreeMap<String, PackageManifest>,
    roots: PackageRoots,
    builtin: BuiltinAssetProvider,
    builtin_sources: Arc<BuiltinSources>,
    embedded: bool,
}

#[derive(Debug, Default)]
pub(crate) struct BuiltinSources(OnceLock<Option<(TempDir, PathBuf)>>);

impl BuiltinSources {
    pub(crate) fn root(&self) -> Option<&Path> {
        self.0.get()?.as_ref().map(|(_, path)| path.as_path())
    }

    fn uri(&self, logical: &AssetUri, text: &str) -> Option<Uri> {
        let (_, root) = self
            .0
            .get_or_init(|| {
                let directory = tempfile::Builder::new()
                    .prefix("fret-lsp-")
                    .tempdir()
                    .ok()?;
                let path = dunce::canonicalize(directory.path()).ok()?;
                Some((directory, path))
            })
            .as_ref()?;
        let path = root.join(logical.as_str());
        if !path.is_file() {
            let parent = path.parent()?;
            fs::create_dir_all(parent).ok()?;
            let mut snapshot = tempfile::NamedTempFile::new_in(parent).ok()?;
            snapshot.write_all(text.as_bytes()).ok()?;
            snapshot.persist_noclobber(&path).ok()?;
        }
        Uri::from_file_path(path)
    }
}

impl Files {
    pub(crate) fn new(
        root: PathBuf,
        workspace: &Path,
        builtin_sources: Arc<BuiltinSources>,
    ) -> Self {
        let mut builtin = BuiltinAssetProvider::default();
        let mut roots = builtin.package_roots().clone();
        let mut packages = BTreeMap::new();
        let embedded = builtin_sources.root() == Some(root.as_path());
        if !embedded
            && let Ok(bytes) = read(&root, &root.join(FRET_LOCK_FILE), MAX_LOCK_BYTES)
            && let Ok(mappings) = read_package_mappings(&bytes)
        {
            for (package, directory) in mappings {
                let Ok(path) = dunce::canonicalize(root.join(directory)) else {
                    continue;
                };
                if path != root
                    && path.starts_with(&root)
                    && path.is_dir()
                    && roots.insert(&package).is_ok()
                {
                    packages.insert(package, path);
                }
            }
        }
        let mut manifests = BTreeMap::new();
        if !embedded {
            let mut pending = vec![root.clone()];
            while let Some(path) = pending.pop() {
                if manifests.contains_key(&path) {
                    continue;
                }
                let Some(manifest) = disk_manifest(workspace, &path) else {
                    continue;
                };
                for (name, spec) in &manifest.dependencies {
                    let Some(directory) = spec
                        .path
                        .as_ref()
                        .and_then(|dir| dunce::canonicalize(path.join(dir)).ok())
                    else {
                        continue;
                    };
                    if directory.starts_with(workspace)
                        && roots.insert(name).is_ok()
                        && disk_manifest(workspace, &directory)
                            .is_some_and(|dependency| dependency.name == *name)
                    {
                        packages
                            .entry(name.clone())
                            .or_insert_with(|| directory.clone());
                        pending.push(directory);
                    }
                }
                manifests.insert(path, manifest);
            }
        }
        let builtin_manifests = builtin
            .manifest()
            .packages
            .iter()
            .filter_map(|package| {
                let name = &package.package_id;
                let AssetStatus::Ready { bytes, .. } =
                    builtin.fetch(&format!("{name}/{MANIFEST_FILENAME}"))
                else {
                    return None;
                };
                let manifest = read_manifest(std::str::from_utf8(bytes.as_ref()).ok()?).ok()?;
                (manifest.name == *name).then(|| (name.clone(), manifest))
            })
            .collect();
        Self {
            root,
            packages,
            manifests,
            builtin_manifests,
            roots,
            builtin,
            builtin_sources,
            embedded,
        }
    }

    pub(crate) fn catalog(
        &self,
        explicit: Option<&Path>,
    ) -> Result<(Option<PathBuf>, ProjectCatalog), ProjectCatalogError> {
        let manifest = if self.embedded {
            None
        } else {
            project_manifest(&self.root, Some(&self.root))?
        };
        let catalog = ProjectCatalog::load(manifest.as_deref(), explicit, |path| {
            let base = if Some(path) == explicit {
                dunce::canonicalize(path)?
                    .parent()
                    .ok_or(io::ErrorKind::InvalidInput)?
                    .to_owned()
            } else {
                self.root.clone()
            };
            String::from_utf8(read(&base, path, MAX_LOCK_BYTES)?)
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
        })?;
        Ok((manifest, catalog))
    }

    pub(crate) fn embedded_packages(&self, parent: &Path) -> Result<EmbeddedPackages, String> {
        let mut provider = BuiltinAssetProvider::new();
        let paths = self
            .builtin
            .manifest()
            .packages
            .iter()
            .flat_map(|package| package.assets.iter().map(|asset| asset.uri.as_str()));
        EmbeddedPackages::new(parent, &mut provider, paths)
    }

    pub(crate) fn is_embedded(&self, uri: &AssetUri) -> bool {
        self.builtin.revision(uri.as_str()).is_some() && self.builtin_has_precedence(uri)
    }

    pub(crate) fn logical(&self, file: &Path) -> Option<AssetUri> {
        if let Some(relative) = self
            .builtin_sources
            .root()
            .and_then(|root| file.strip_prefix(root).ok())
        {
            let uri = self.roots.resolve(&relative_name(relative)?).ok()?;
            return (self.builtin.revision(uri.as_str()).is_some()
                && self.builtin_has_precedence(&uri))
            .then_some(uri);
        }
        let package = self
            .packages
            .iter()
            .filter(|(_, root)| file.starts_with(root))
            .max_by_key(|(_, root)| root.components().count());
        let name = if let Some((package, root)) = package {
            format!(
                "{package}/{}",
                relative_name(file.strip_prefix(root).ok()?)?
            )
        } else {
            relative_name(file.strip_prefix(&self.root).ok()?)?
        };
        self.roots.resolve(&name).ok()
    }

    /// Resolves imports to their physical module identity for navigation and overlays.
    pub(crate) fn resolve_import(&self, from: &AssetUri, authored: &str) -> Option<AssetUri> {
        if authored.starts_with("./") || authored.starts_with("../") {
            let target = self
                .roots
                .resolve_ref(from, &AssetRef::new(authored).ok()?)
                .ok()?;
            return (!from.rel_path().starts_with("src/") || target.rel_path().starts_with("src/"))
                .then_some(target);
        }
        let (name, export) = package_import(authored)?;
        let origin = self
            .base(from)
            .and_then(|path| self.manifests.get(path))
            .or_else(|| self.builtin_manifests.get(from.package_id()?));
        if origin.is_some_and(|manifest| {
            !manifest.dependencies.contains_key(name)
                && manifest
                    .mod_target
                    .as_ref()
                    .is_none_or(|target| target.target != name)
        }) {
            return None;
        }
        let manifest = if let Some(directory) = self.packages.get(name) {
            self.manifests.get(directory)?
        } else {
            self.builtin_manifests.get(name)?
        };
        let source = manifest.exports.get(&export)?;
        self.roots.resolve(&format!("{name}/{source}")).ok()
    }

    fn base(&self, uri: &AssetUri) -> Option<&Path> {
        if self.embedded || uri.scheme().is_some() {
            return None;
        }
        match uri.package_id() {
            Some(package) => self.packages.get(package).map(PathBuf::as_path),
            None => Some(&self.root),
        }
    }

    pub(crate) fn disk_path(&self, uri: &AssetUri) -> Option<PathBuf> {
        Some(self.base(uri)?.join(uri.rel_path()))
    }

    pub(crate) fn source_path(&self, uri: &AssetUri) -> Option<PathBuf> {
        let base = self.base(uri)?;
        let path = canonical_path(&base.join(uri.rel_path()))?;
        (path.starts_with(base)
            && (path.is_file()
                || path
                    .symlink_metadata()
                    .is_err_and(|error| error.kind() == io::ErrorKind::NotFound)))
        .then_some(path)
    }

    fn builtin_has_precedence(&self, uri: &AssetUri) -> bool {
        self.disk_path(uri).is_none_or(|path| {
            self.source_path(uri)
                .is_some_and(|source| !source.is_file())
                && path
                    .metadata()
                    .is_err_and(|error| error.kind() == io::ErrorKind::NotFound)
        })
    }

    pub(crate) fn overlay_path(
        &self,
        uri: &AssetUri,
        is_open: impl Fn(&Path) -> bool,
    ) -> Option<PathBuf> {
        self.source_path(uri)
            .filter(|path| is_open(path))
            .or_else(|| {
                let path = self.builtin_sources.root()?.join(uri.as_str());
                (is_open(&path)
                    && self.builtin.revision(uri.as_str()).is_some()
                    && self.builtin_has_precedence(uri))
                .then_some(path)
            })
    }

    pub(crate) fn uri(&self, logical: &AssetUri, text: &str) -> Option<Uri> {
        if let Some(path) = self.source_path(logical).filter(|path| path.is_file()) {
            Uri::from_file_path(path)
        } else if self.builtin.revision(logical.as_str()).is_some() {
            self.builtin_sources.uri(logical, text)
        } else {
            None
        }
    }

    pub(crate) fn workspace_sources(&self) -> BTreeSet<AssetUri> {
        if self.embedded {
            return BTreeSet::new();
        }
        let mut directories = vec![self.root.clone()];
        let mut sources = BTreeSet::new();
        while let Some(directory) = directories.pop() {
            let Ok(entries) = fs::read_dir(directory) else {
                continue;
            };
            for entry in entries.flatten() {
                let Ok(kind) = entry.file_type() else {
                    continue;
                };
                let path = entry.path();
                if kind.is_dir()
                    && Some(path.as_path()) != self.builtin_sources.root()
                    && !matches!(
                        entry.file_name().to_str(),
                        Some(".git" | "target" | "node_modules")
                    )
                {
                    directories.push(path);
                } else if kind.is_file()
                    && is_source(&path)
                    && let Some(uri) = self.logical(&path)
                {
                    sources.insert(uri);
                }
            }
        }
        sources
    }

    pub(crate) fn read_source(&self, uri: &AssetUri) -> io::Result<Vec<u8>> {
        let base = self.base(uri).ok_or(io::ErrorKind::NotFound)?;
        read(base, &base.join(uri.rel_path()), MAX_SOURCE_BYTES)
    }

    fn disk_palette_candidates(&self, package: &str) -> Option<Vec<AssetUri>> {
        let directory = self.packages.get(package)?.join("src/themes");
        if dunce::canonicalize(&directory).ok()? != directory {
            return None;
        }
        Some(
            fs::read_dir(&directory)
                .ok()?
                .filter_map(Result::ok)
                .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
                .filter_map(|entry| {
                    let name = entry.file_name();
                    self.roots
                        .resolve(&format!("{package}/src/themes/{}", name.to_str()?))
                        .ok()
                })
                .filter(|uri| uri.companion_palette_directory_scope() == Some(package))
                .collect(),
        )
    }
}

fn disk_manifest(workspace: &Path, package: &Path) -> Option<PackageManifest> {
    let source = read_text(workspace, &package.join(MANIFEST_FILENAME))?;
    read_manifest(&source).ok()
}

impl AssetProvider for Files {
    fn package_roots(&self) -> &PackageRoots {
        &self.roots
    }

    fn companion_palette_candidates(&self, package: &str) -> Vec<AssetUri> {
        let mut candidates = self.disk_palette_candidates(package).unwrap_or_default();
        let assets = self
            .builtin
            .manifest()
            .packages
            .iter()
            .find(|entry| entry.package_id == package)
            .into_iter()
            .flat_map(|entry| &entry.assets);
        candidates.extend(
            assets
                .filter(|asset| asset.kind == AssetKind::Blueprint)
                .filter_map(|asset| self.roots.resolve(&asset.uri).ok())
                .filter(|uri| uri.companion_palette_directory_scope() == Some(package)),
        );
        candidates
    }

    fn fetch(&mut self, uri: &str) -> AssetStatus {
        let Ok(logical) = self.roots.resolve(uri) else {
            return AssetStatus::Error("invalid asset URI".into());
        };
        match self.read_source(&logical) {
            Ok(bytes) => {
                let revision = sha256(&bytes);
                let rev = u64::from_str_radix(&revision[..16], 16).unwrap_or_default();
                AssetStatus::Ready {
                    bytes: AssetBytes::Shared(bytes.into()),
                    rev,
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => self.builtin.fetch(uri),
            Err(error) => AssetStatus::Error(error.to_string().into()),
        }
    }

    fn revision(&self, _: &str) -> Option<u64> {
        None
    }
}

pub(crate) fn is_source(path: &Path) -> bool {
    path.extension()
        .is_some_and(|extension| extension == "fret")
}

pub(crate) fn is_rust_source(path: &Path) -> bool {
    path.extension().is_some_and(|extension| extension == "rs")
}

pub(crate) fn read_text(base: &Path, path: &Path) -> Option<String> {
    String::from_utf8(read(base, path, MAX_SOURCE_BYTES).ok()?).ok()
}

pub(crate) fn raw_file_path(uri: &Uri) -> Option<PathBuf> {
    if !uri.scheme().as_str().eq_ignore_ascii_case("file")
        || uri.query().is_some()
        || uri.fragment().is_some()
        || uri.authority().is_some_and(|authority| {
            !authority.host().is_empty() && !authority.host().eq_ignore_ascii_case("localhost")
        })
    {
        return None;
    }
    let path = uri.to_file_path()?;
    path.is_absolute().then(|| path.into_owned())
}

pub(crate) fn canonical_path(path: &Path) -> Option<PathBuf> {
    for ancestor in path.ancestors() {
        match dunce::canonicalize(ancestor) {
            Ok(canonical) if ancestor == path => return Some(canonical),
            Ok(canonical) => {
                let rest = path.strip_prefix(ancestor).ok()?;
                return relative_name(rest).map(|_| canonical.join(rest));
            }
            Err(error)
                if error.kind() == io::ErrorKind::NotFound
                    && ancestor
                        .symlink_metadata()
                        .is_err_and(|error| error.kind() == io::ErrorKind::NotFound) => {}
            Err(_) => return None,
        }
    }
    None
}

pub(crate) fn lock_path(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name == FRET_LOCK_FILE || name.eq_ignore_ascii_case("fret.lock"))
}

pub(crate) fn project_manifest(
    start: &Path,
    boundary: Option<&Path>,
) -> Result<Option<PathBuf>, ProjectCatalogError> {
    discover_project_manifest(start, |directory| {
        if boundary.is_some_and(|base| !directory.starts_with(base)) {
            return Ok(Vec::new());
        }
        fs::read_dir(directory)?
            .map(|entry| entry.map(|entry| entry.file_name()))
            .collect()
    })
}

pub(crate) fn catalog_path(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| {
            name.eq_ignore_ascii_case(MANIFEST_FILENAME) || name.ends_with(CONTROL_CATALOG_SUFFIX)
        })
}

fn relative_name(path: &Path) -> Option<String> {
    let components: Option<Vec<_>> = path
        .components()
        .map(|component| match component {
            Component::Normal(part) => part.to_str(),
            _ => None,
        })
        .collect();
    let components = components?;
    (!components.is_empty()).then(|| components.join("/"))
}

pub(crate) fn read(base: &Path, path: &Path, limit: u64) -> io::Result<Vec<u8>> {
    let canonical = dunce::canonicalize(path)?;
    let metadata = canonical.symlink_metadata()?;
    if !canonical.starts_with(base) || !metadata.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "asset is not a regular file within its mapped directory",
        ));
    }
    if metadata.len() > limit {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "asset exceeds read limit",
        ));
    }
    let mut bytes = Vec::new();
    File::open(canonical)?
        .take(limit + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "asset exceeds read limit",
        ));
    }
    Ok(bytes)
}
