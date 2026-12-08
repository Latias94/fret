use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{self, Read, Write},
    path::{Component, Path, PathBuf},
    sync::{Arc, OnceLock},
};

use fret_data::asset::{AssetBytes, AssetProvider, AssetStatus, AssetUri, PackageRoots};
use fret_tooling::{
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
    pub(crate) fn new(root: PathBuf, builtin_sources: Arc<BuiltinSources>) -> Self {
        let builtin = BuiltinAssetProvider::default();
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
        Self {
            root,
            packages,
            roots,
            builtin,
            builtin_sources,
            embedded,
        }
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
        let relative = file.strip_prefix(&self.root).ok()?;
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
            relative_name(relative)?
        };
        self.roots.resolve(&name).ok()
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
        let directory = self.packages.get(package)?.join("themes");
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
                        .resolve(&format!("{package}/themes/{}", name.to_str()?))
                        .ok()
                })
                .filter(|uri| uri.companion_palette_directory_scope() == Some(package))
                .collect(),
        )
    }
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
    path.file_name().is_some_and(|name| name == FRET_LOCK_FILE)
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

fn read(base: &Path, path: &Path, limit: u64) -> io::Result<Vec<u8>> {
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
