use std::{
    cell::RefCell,
    collections::BTreeMap,
    fs::{self, File, Metadata},
    io::{self, Read},
    path::{Component, Path, PathBuf},
};

use fret_data::asset::{
    AssetBytes, AssetProvider, AssetStatus, AssetUri, CompositeAssetProvider, PackageRoots,
};
use fret_tooling::{
    Source,
    catalog::{ProjectCatalog, discover_project_manifest},
    project::{ProjectCompilation, ProjectFiles, compile_project, package_import, read_manifest},
    registry_lock::FRET_LOCK_FILE,
};
use fret_ui_assets::{AssetKind, BuiltinAssetProvider};

use super::CliResult;

pub(super) mod builtin;
pub(crate) mod installed;

#[derive(Debug, Default)]
pub(super) struct Sources {
    pub root: Option<PathBuf>,
    pub pinned_root: Option<PinnedDirectory>,
    pub packages: BTreeMap<String, PathBuf>,
    pub builtin: bool,
    pub catalog: Option<PathBuf>,
}

impl Sources {
    pub(super) fn project_root(&self) -> &Path {
        self.pinned_root
            .as_ref()
            .map(PinnedDirectory::path)
            .or(self.root.as_deref())
            .unwrap_or(Path::new("."))
    }

    pub fn resolve(&self, input: &Path) -> CliResult<(Files, PathBuf)> {
        self.resolve_with_recovery(input, false)
    }

    pub fn resolve_for_write(&self, input: &Path) -> CliResult<(Files, PathBuf)> {
        self.resolve_with_recovery(input, true)
    }

    fn input_path(&self, input: &Path) -> io::Result<PathBuf> {
        if !package_path(input)
            && !input.is_absolute()
            && let Some(root) = self
                .pinned_root
                .as_ref()
                .map(PinnedDirectory::path)
                .or(self.root.as_deref())
        {
            let rooted = root.join(input);
            if rooted.try_exists()? || !input.try_exists()? {
                return Ok(rooted);
            }
        }
        Ok(input.to_owned())
    }

    fn resolve_with_recovery(&self, input: &Path, recover: bool) -> CliResult<(Files, PathBuf)> {
        let configured_root = self
            .pinned_root
            .as_ref()
            .map(PinnedDirectory::path)
            .or(self.root.as_deref());
        if let Some(root) = &self.pinned_root {
            root.verify()?;
        }
        let mut path = self.input_path(input)?;
        let starting_dir = if package_path(input) {
            std::path::absolute(configured_root.unwrap_or(Path::new(".")))?
        } else if path.is_dir() {
            std::path::absolute(&path)?
        } else {
            std::path::absolute(
                path.parent()
                    .filter(|dir| !dir.as_os_str().is_empty())
                    .unwrap_or(Path::new(".")),
            )?
        };
        let manifest = discover_project_manifest(&starting_dir, |dir| {
            if let Some(root) = &self.pinned_root
                && !dir.starts_with(root.path())
            {
                return Ok(Vec::new());
            }
            fs::read_dir(dir)?
                .map(|entry| entry.map(|entry| entry.file_name()))
                .collect()
        })?;
        let package = manifest.as_deref().and_then(Path::parent);
        let root = configured_root.or(package).unwrap_or_else(|| {
            starting_dir
                .ancestors()
                .find(|dir| dir.join(FRET_LOCK_FILE).is_file())
                .unwrap_or(&starting_dir)
        });
        let root = if let Some(pinned) = &self.pinned_root {
            DiskRoot::pinned(pinned.clone())
        } else {
            DiskRoot::new(root)?
        };
        if recover {
            crate::transaction::recover(&root.directory)?;
        }
        let lock = crate::add::read_lock(&root.directory)?;
        let mut packages: BTreeMap<_, _> =
            crate::add::package_roots_from_lock(&root.directory, lock.as_deref())?
                .into_iter()
                .map(|(package, directory)| (package, DiskRoot::pinned(directory)))
                .collect();
        for (package, dir) in &self.packages {
            packages.insert(package.clone(), DiskRoot::new(dir)?);
        }
        let mut roots = PackageRoots::new();
        for package in packages.keys() {
            roots.insert(package)?;
        }
        root.directory.verify()?;
        let target = package_path(input)
            .then(|| logical_name(input))
            .transpose()?;
        let target_package = target.as_deref().and_then(package_import);
        let target_id = target_package.as_ref().map(|(id, _)| *id);
        let target_root = target_id.and_then(|id| packages.get(id));
        let embedded = (target_id.is_some() && target_root.is_none() && self.builtin)
            .then(|| builtin::packages(Path::new("registry")))
            .transpose()?;
        let manifest = if let Some(base) = target_root {
            if recover {
                crate::transaction::recover(&base.directory)?;
            }
            let root = base.directory.path();
            discover_project_manifest(root, |path| {
                if path != root {
                    return Ok(Vec::new());
                }
                fs::read_dir(path)?
                    .map(|entry| entry.map(|entry| entry.file_name()))
                    .collect()
            })?
        } else if let Some(id) = target_id {
            let path = Path::new("registry").join(id).join("fret.toml");
            embedded
                .as_ref()
                .and_then(|assets| assets.uri(&path))
                .map(|_| path)
        } else {
            manifest
        };
        let catalog_root = manifest.as_deref().and_then(Path::parent);
        let mut catalog_manifest = None;
        let mut read_catalog = |path: &Path| {
            root.directory.verify()?;
            let bytes = if self.catalog.as_deref() == Some(path) {
                if let Some(pinned) = &self.pinned_root {
                    read_source(pinned.path(), path)?
                } else {
                    let explicit = path.canonicalize()?;
                    read_source(explicit.parent().unwrap_or(Path::new(".")), &explicit)?
                }
            } else if let Some(embedded) = &embedded {
                embedded.read(path).ok_or(io::ErrorKind::NotFound)?
            } else {
                if let Some(pinned) = &self.pinned_root
                    && !path.canonicalize()?.starts_with(pinned.path())
                {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        "catalog escapes the workspace",
                    ));
                }
                let base = catalog_root
                    .ok_or(io::ErrorKind::NotFound)?
                    .canonicalize()?;
                read_source(&base, path)?
            };
            root.directory.verify()?;
            if manifest.as_deref() == Some(path) {
                catalog_manifest = Some((path.to_owned(), fret_tooling::sha256(&bytes)));
            }
            String::from_utf8(bytes)
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
        };
        if let Some((id, key)) = target_package
            && key == "."
        {
            let manifest_path = manifest
                .as_deref()
                .ok_or_else(|| format!("{id}: missing fret.toml"))?;
            let package = read_manifest(&read_catalog(manifest_path)?)?;
            let entry = package
                .exports
                .get(".")
                .or(package.entry.as_ref())
                .ok_or_else(|| format!("{id}: no package entry or public facade"))?;
            path = PathBuf::from(format!("{id}/{entry}"));
        }
        let catalog =
            ProjectCatalog::load(manifest.as_deref(), self.catalog.as_deref(), read_catalog)?;
        let files = Files {
            root,
            packages,
            roots,
            builtin: self.builtin,
            catalog,
            manifest,
            catalog_manifest,
            lock,
            confined: self.pinned_root.is_some(),
        };
        Ok((files, path))
    }
}

pub(super) struct Files {
    root: DiskRoot,
    packages: BTreeMap<String, DiskRoot>,
    roots: PackageRoots,
    builtin: bool,
    catalog: ProjectCatalog,
    manifest: Option<PathBuf>,
    catalog_manifest: Option<(PathBuf, String)>,
    lock: Option<Vec<u8>>,
    confined: bool,
}

struct DiskRoot {
    logical: PathBuf,
    directory: PinnedDirectory,
}

impl DiskRoot {
    fn new(path: &Path) -> CliResult<Self> {
        Ok(Self {
            logical: std::path::absolute(path)?,
            directory: PinnedDirectory::new(path)?,
        })
    }

    fn pinned(directory: PinnedDirectory) -> Self {
        Self {
            logical: directory.path().to_owned(),
            directory,
        }
    }

    fn relative<'a>(&self, path: &'a Path) -> Option<&'a Path> {
        path.strip_prefix(&self.logical)
            .or_else(|_| path.strip_prefix(self.directory.path()))
            .ok()
            .filter(|relative| {
                !relative
                    .components()
                    .any(|part| part == Component::ParentDir)
            })
    }
}

#[derive(Clone, Debug)]
pub(super) struct PinnedDirectory {
    path: PathBuf,
    #[cfg(unix)]
    identity: (u64, u64),
    #[cfg(windows)]
    creation_time: u64,
}

impl PinnedDirectory {
    pub fn new(path: &Path) -> CliResult<Self> {
        let path = directory(path)?;
        let metadata = path.symlink_metadata()?;
        #[cfg(windows)]
        use std::os::windows::fs::MetadataExt as _;
        let directory = Self {
            path,
            #[cfg(unix)]
            identity: directory_identity(&metadata),
            #[cfg(windows)]
            creation_time: metadata.creation_time(),
        };
        directory.verify()?;
        Ok(directory)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn verify(&self) -> io::Result<()> {
        let matches = || -> io::Result<bool> {
            Ok(self.path.canonicalize()? == self.path
                && self.matches(&self.path.symlink_metadata()?))
        };
        if matches().unwrap_or(false) {
            Ok(())
        } else {
            Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("pinned directory changed: {}", self.path.display()),
            ))
        }
    }

    pub fn matches(&self, metadata: &Metadata) -> bool {
        #[cfg(unix)]
        if self.identity != directory_identity(metadata) {
            return false;
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            const REPARSE_POINT: u32 = 0x400;
            if metadata.file_attributes() & REPARSE_POINT != 0
                || metadata.creation_time() != self.creation_time
            {
                return false;
            }
        }
        metadata.is_dir()
    }
}

#[cfg(unix)]
fn directory_identity(metadata: &Metadata) -> (u64, u64) {
    use std::os::unix::fs::MetadataExt as _;
    (metadata.dev(), metadata.ino())
}

impl Files {
    pub(super) fn manifest_path(&self) -> Option<&Path> {
        self.manifest.as_deref()
    }

    pub(super) fn catalog(&self) -> &ProjectCatalog {
        &self.catalog
    }

    pub(super) fn catalog_identity(&self) -> (Option<&Path>, Option<&str>) {
        (self.catalog.path(), self.catalog.digest())
    }

    pub(super) fn resolution_digest(&self) -> String {
        let mut inputs = vec![fret_tooling::sha256(
            self.root().as_os_str().as_encoded_bytes(),
        )];
        if let Some(lock) = &self.lock {
            inputs.push(fret_tooling::sha256(lock));
        }
        if let Some((path, digest)) = &self.catalog_manifest {
            inputs.push(fret_tooling::sha256(path.as_os_str().as_encoded_bytes()));
            inputs.push(digest.clone());
        }
        if let (Some(path), Some(digest)) = self.catalog_identity() {
            inputs.push(fret_tooling::sha256(path.as_os_str().as_encoded_bytes()));
            inputs.push(digest.to_owned());
        }
        fret_tooling::sha256(inputs.concat().as_bytes())
    }

    pub(super) fn compile_entry(&self, uri: &AssetUri) -> CliResult<Option<ProjectCompilation>> {
        self.compile_target(std::slice::from_ref(uri), &BTreeMap::new())
    }

    pub(super) fn compile_target(
        &self,
        uris: &[AssetUri],
        overlay: &BTreeMap<String, Source>,
    ) -> CliResult<Option<ProjectCompilation>> {
        let edit = |uri: &AssetUri| Some(overlay.get(uri.as_str())?.text().as_bytes().to_vec());
        if let [uri] = uris
            && let Some(id) = uri.package_id()
            && self.builtin
            && !self.packages.contains_key(id)
        {
            return builtin::compile(uri, edit);
        }
        let package = match uris {
            [uri] if uri.package_id().is_some() => self
                .packages
                .get(uri.package_id().unwrap())
                .map(|base| base.directory.path().to_owned())
                .filter(|root| root.join("fret.toml").is_file()),
            _ => self
                .manifest
                .as_deref()
                .and_then(Path::parent)
                .map(Path::canonicalize)
                .transpose()?,
        };
        Ok(package
            .as_deref()
            .and_then(|root| self.compile_at(root, edit)))
    }

    fn compile_at(
        &self,
        package: &Path,
        overlay: impl Fn(&AssetUri) -> Option<Vec<u8>>,
    ) -> Option<ProjectCompilation> {
        if self.confined {
            self.pinned_root().verify().ok()?;
        }
        if let Some(lock) = &self.lock {
            let projections = fret_tooling::registry_lock::read_projection_hashes(lock).ok()?;
            if let Some((id, _)) = self.packages.iter().find(|(id, directory)| {
                projections.contains_key(*id) && directory.directory.path() == package
            }) {
                return installed::compile_with_overlay(
                    id,
                    self.packages
                        .iter()
                        .map(|(name, directory)| (name.as_str(), &directory.directory)),
                    None,
                    |name| self.roots.resolve(name).ok().as_ref().and_then(&overlay),
                );
            }
        }
        let parent = package.parent()?;
        let embedded = self
            .builtin
            .then(|| builtin::packages(parent))
            .transpose()
            .ok()?;
        let resolve_disk = |path: &Path| {
            self.packages
                .iter()
                .find_map(|(id, package)| {
                    let suffix = path.strip_prefix(parent.join(id)).ok()?;
                    Some(package.directory.path().join(suffix))
                })
                .unwrap_or_else(|| path.to_owned())
        };
        let inside = |path: &Path| !self.confined || path.starts_with(self.root());
        let escapes = |path: &Path| {
            if !inside(path) {
                // The compiler also probes ancestor directories while finding the workspace.
                return !self.root().starts_with(path);
            }
            path.canonicalize().is_ok_and(|resolved| resolved != path)
        };
        let origins = RefCell::new(BTreeMap::new());
        let embedded_uris = RefCell::new(BTreeMap::new());
        let fs = ProjectFiles::new(
            |path: &Path| {
                let physical = resolve_disk(path);
                let disk = (inside(&physical) && !escapes(&physical))
                    .then(|| {
                        self.project_uri(&physical)
                            .ok()
                            .as_ref()
                            .and_then(&overlay)
                            .or_else(|| {
                                let base = if self.confined {
                                    self.root()
                                } else {
                                    physical.parent()?
                                };
                                read_source(base, &physical).ok()
                            })
                    })
                    .flatten();
                if let Some(bytes) = disk {
                    origins
                        .borrow_mut()
                        .insert(path.to_owned(), disk_origin(&physical));
                    return Some(bytes);
                }
                let embedded = embedded.as_ref()?;
                let uri = embedded.uri(path)?;
                origins
                    .borrow_mut()
                    .insert(path.to_owned(), embedded.origin(path)?.to_owned());
                embedded_uris
                    .borrow_mut()
                    .insert(path.to_owned(), uri.clone());
                overlay(uri).or_else(|| embedded.read(path))
            },
            |path: &Path| {
                let physical = resolve_disk(path);
                if inside(&physical)
                    && !escapes(&physical)
                    && let Ok(entries) = fs::read_dir(physical)
                {
                    return Some(
                        entries
                            .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
                            .collect(),
                    );
                }
                Some(embedded.as_ref()?.list(path).cloned().collect())
            },
            |path: &Path| {
                escapes(&resolve_disk(path))
                    && embedded.as_ref().is_none_or(|assets| {
                        assets.uri(path).is_none() && assets.list(path).next().is_none()
                    })
            },
        );
        let mut compilation =
            compile_project(&self.catalog.package_files(&fs, package), package, |path| {
                embedded_uris.borrow().get(path).map_or_else(
                    || {
                        let physical = resolve_disk(path);
                        self.project_uri(&physical)
                            .map_or_else(|_| physical.display().to_string(), |uri| uri.to_string())
                    },
                    ToString::to_string,
                )
            })?;
        compilation.set_input_origins(origins.into_inner());
        Some(compilation)
    }

    pub(super) fn fix_root(&self, uris: &[AssetUri]) -> &PinnedDirectory {
        if let [uri] = uris
            && let Some(directory) = uri.package_id().and_then(|id| self.packages.get(id))
        {
            return &directory.directory;
        }
        self.pinned_root()
    }

    pub(super) fn project_uris(&mut self, path: &Path) -> CliResult<(Vec<AssetUri>, bool)> {
        let project = !package_path(path) && path.is_dir();
        let paths = if project {
            let directory = self.project_directory(path)?;
            self.mount_builtin_registry(&directory)?;
            asset_files(&directory, "fret")?
        } else {
            vec![path.to_owned()]
        };
        let uris = paths
            .iter()
            .map(|path| self.project_uri(path))
            .collect::<CliResult<_>>()?;
        Ok((uris, project))
    }

    /// Gives a registry directory the package identity used by its palette and imports.
    fn mount_builtin_registry(&mut self, directory: &Path) -> CliResult<()> {
        if !self.builtin
            || self
                .packages
                .values()
                .any(|root| root.relative(directory).is_some())
        {
            return Ok(());
        }
        let package = match directory.file_name().and_then(|name| name.to_str()) {
            Some("fret-ui-app") => "@fret_ui/app",
            Some("fret-ui-studio") => "@fret_ui/studio",
            _ => return Ok(()),
        };
        if !self.packages.contains_key(package) {
            self.roots.insert(package)?;
            self.packages
                .insert(package.into(), DiskRoot::new(directory)?);
        }
        Ok(())
    }

    pub fn root(&self) -> &Path {
        self.pinned_root().path()
    }

    pub fn pinned_root(&self) -> &PinnedDirectory {
        &self.root.directory
    }

    pub fn disk_path(&self, uri: &AssetUri) -> Option<PathBuf> {
        let base = match uri.package_id() {
            Some(package) => self.packages.get(package)?,
            None if uri.scheme().is_none() => &self.root,
            None => return None,
        };
        Some(base.directory.path().join(uri.rel_path()))
    }

    pub fn provider(&self) -> CliResult<Box<dyn AssetProvider + '_>> {
        if self.builtin {
            Ok(Box::new(CompositeAssetProvider::new(
                FilesProvider(self),
                BuiltinAssetProvider::default(),
            )?))
        } else {
            Ok(Box::new(FilesProvider(self)))
        }
    }

    pub fn into_provider(self) -> CliResult<Box<dyn AssetProvider>> {
        if self.builtin {
            Ok(Box::new(CompositeAssetProvider::new(
                self,
                BuiltinAssetProvider::default(),
            )?))
        } else {
            Ok(Box::new(self))
        }
    }

    /// Project paths under explicitly mounted package directories have the same identity as package imports.
    pub fn project_uri(&self, path: &Path) -> CliResult<AssetUri> {
        if package_path(path) {
            return logical_uri(path);
        }
        let absolute = std::path::absolute(path)?;
        if let Some(package) = self.package_uri(&absolute) {
            return package;
        }
        let canonical = path.canonicalize().ok();
        if let Some(package) = canonical.as_deref().and_then(|path| self.package_uri(path)) {
            return package;
        }
        logical_uri(
            self.root
                .relative(&absolute)
                .or_else(|| self.root.relative(canonical.as_deref()?))
                .ok_or_else(|| format!("{} is outside --root", path.display()))?,
        )
    }

    fn project_directory(&self, path: &Path) -> CliResult<PathBuf> {
        let canonical = directory(path)?;
        if std::iter::once(&self.root)
            .chain(self.packages.values())
            .any(|root| canonical.starts_with(root.directory.path()))
        {
            Ok(canonical)
        } else {
            Err(format!(
                "{} is outside --root and its package directories",
                path.display()
            )
            .into())
        }
    }

    fn package_uri(&self, path: &Path) -> Option<CliResult<AssetUri>> {
        if let Some((package, relative, _)) = self
            .packages
            .iter()
            .filter_map(|(package, dir)| {
                let relative = dir.relative(path)?;
                let depth = path.components().count() - relative.components().count();
                Some((package, relative, depth))
            })
            .max_by_key(|(_, _, depth)| *depth)
        {
            return Some(
                logical_name(relative)
                    .and_then(|name| Ok(AssetUri::new(&format!("{package}/{name}"))?)),
            );
        }
        None
    }
}

fn directory(path: &Path) -> CliResult<PathBuf> {
    let dir = path
        .canonicalize()
        .map_err(|error| format!("{}: {error}", path.display()))?;
    if !dir.is_dir() {
        return Err(format!("{} is not a directory", path.display()).into());
    }
    Ok(dir)
}

fn disk_origin(path: &Path) -> String {
    format!(
        "disk:{}",
        fret_tooling::sha256(path.as_os_str().as_encoded_bytes())
    )
}

pub(super) fn asset_files(root: &Path, extension: &str) -> CliResult<Vec<PathBuf>> {
    let mut directories = vec![root.to_owned()];
    let mut files = Vec::new();
    while let Some(directory) = directories.pop() {
        for entry in fs::read_dir(directory)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            let path = entry.path();
            if kind.is_dir() {
                directories.push(path);
            } else if kind.is_file() && path.extension().is_some_and(|ext| ext == extension) {
                files.push(path);
            }
        }
    }
    if files.is_empty() {
        return Err(format!("{}: no .{extension} files found", root.display()).into());
    }
    files.sort();
    Ok(files)
}

fn package_path(path: &Path) -> bool {
    path.to_str().is_some_and(|path| path.starts_with('@'))
}

fn logical_uri(path: &Path) -> CliResult<AssetUri> {
    Ok(AssetUri::new(&logical_name(path)?)?)
}

fn logical_name(path: &Path) -> CliResult<String> {
    let mut parts = Vec::new();
    for part in path.components() {
        match part {
            Component::Normal(part) => {
                parts.push(part.to_str().ok_or("expected a UTF-8 source path")?)
            }
            Component::CurDir => {}
            _ => return Err("expected a source path relative to its root".into()),
        }
    }
    Ok(parts.join("/"))
}

struct FilesProvider<'a>(&'a Files);

impl AssetProvider for FilesProvider<'_> {
    fn package_roots(&self) -> &PackageRoots {
        self.0.package_roots()
    }
    fn companion_palette_candidates(&self, package: &str) -> Vec<AssetUri> {
        self.0.companion_palette_candidates(package)
    }
    fn fetch(&mut self, uri: &str) -> AssetStatus {
        self.0.read(uri)
    }
    fn revision(&self, _uri: &str) -> Option<u64> {
        None
    }
}

impl AssetProvider for Files {
    fn package_roots(&self) -> &PackageRoots {
        &self.roots
    }

    fn companion_palette_candidates(&self, package: &str) -> Vec<AssetUri> {
        let mut candidates = self.disk_palette_candidates(package).unwrap_or_default();
        if self.builtin {
            let builtin = BuiltinAssetProvider::new();
            let assets = builtin
                .manifest()
                .packages
                .iter()
                .find(|entry| entry.package_id == package)
                .into_iter()
                .flat_map(|entry| &entry.assets);
            candidates.extend(
                assets
                    .filter(|asset| asset.kind == AssetKind::Blueprint)
                    .filter_map(|asset| builtin.package_roots().resolve(&asset.uri).ok())
                    .filter(|uri| uri.companion_palette_directory_scope() == Some(package)),
            );
        }
        candidates
    }

    fn fetch(&mut self, uri: &str) -> AssetStatus {
        self.read(uri)
    }
    fn revision(&self, _uri: &str) -> Option<u64> {
        None
    }
}

impl Files {
    fn disk_palette_candidates(&self, package: &str) -> Option<Vec<AssetUri>> {
        let base = &self.packages.get(package)?.directory;
        self.pinned_root().verify().ok()?;
        base.verify().ok()?;
        let directory = base.path().join("src/themes");
        if !directory.symlink_metadata().ok()?.is_dir() {
            return None;
        }
        let candidates = fs::read_dir(&directory)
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
            .collect();
        base.verify().ok()?;
        self.pinned_root().verify().ok()?;
        Some(candidates)
    }

    fn read(&self, uri: &str) -> AssetStatus {
        let resolved = match self.roots.resolve(uri) {
            Ok(resolved) => resolved,
            Err(error) => return AssetStatus::Error(format!("{uri}: {error}").into()),
        };
        let base = match resolved.package_id() {
            Some(package) => match self.packages.get(package) {
                Some(base) => base,
                None => {
                    return AssetStatus::Error(
                        format!("no directory mapped for package {package:?}").into(),
                    );
                }
            },
            None => &self.root,
        };
        let read = || -> io::Result<Vec<u8>> {
            self.pinned_root().verify()?;
            let directory = &base.directory;
            directory.verify()?;
            let bytes = read_source(
                directory.path(),
                &directory.path().join(resolved.rel_path()),
            );
            directory.verify()?;
            self.pinned_root().verify()?;
            bytes
        };
        let result = read();
        match result {
            Ok(bytes) => AssetStatus::Ready {
                bytes: AssetBytes::Shared(bytes.into()),
                rev: 0,
            },
            Err(error) if error.kind() == io::ErrorKind::NotFound => AssetStatus::NotFound,
            Err(error) => AssetStatus::Error(format!("{uri}: {error}").into()),
        }
    }
}

const MAX_SOURCE_BYTES: u64 = 64 * 1024 * 1024;

pub(super) fn read_source(base: &Path, logical: &Path) -> io::Result<Vec<u8>> {
    let path = logical.canonicalize()?;
    if !path.starts_with(base) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "source is outside its mapped directory",
        ));
    }
    let expected = path.symlink_metadata()?;
    if !expected.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "source is not a regular file",
        ));
    }
    let opened = OpenSource::open(base, &path)?;
    let file = &opened.file;
    let before = file.metadata()?;
    verify_opened_path(logical, &path, file, &expected, &before)?;
    if before.len() > MAX_SOURCE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "source exceeds 64 MiB",
        ));
    }
    let mut bytes = Vec::new();
    file.take(before.len() + 1).read_to_end(&mut bytes)?;
    let after = file.metadata()?;
    verify_opened_path(logical, &path, file, &before, &after)?;
    if bytes.len() as u64 != before.len() {
        return Err(changed_during_read());
    }
    Ok(bytes)
}

struct OpenSource {
    file: File,
    #[cfg(windows)]
    _parents: Vec<File>,
}

impl OpenSource {
    #[cfg(not(windows))]
    fn open(_base: &Path, path: &Path) -> io::Result<Self> {
        let mut options = File::options();
        options.read(true);
        #[cfg(target_vendor = "apple")]
        {
            use std::os::unix::fs::OpenOptionsExt;
            const O_NOFOLLOW_ANY: i32 = 0x2000_0000;
            const O_NONBLOCK: i32 = 0x4;
            options.custom_flags(O_NOFOLLOW_ANY | O_NONBLOCK);
        }
        #[cfg(any(target_os = "linux", target_os = "android"))]
        {
            use std::os::unix::fs::OpenOptionsExt;
            const O_NONBLOCK: i32 = if cfg!(any(target_arch = "mips", target_arch = "mips64")) {
                0x80
            } else if cfg!(target_arch = "sparc64") {
                0x4000
            } else {
                0x800
            };
            options.custom_flags(O_NONBLOCK);
        }
        Ok(Self {
            file: options.open(path)?,
        })
    }

    #[cfg(windows)]
    fn open(base: &Path, path: &Path) -> io::Result<Self> {
        use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
        const SHARE_READ: u32 = 0x1;
        const SHARE_WRITE: u32 = 0x2;
        const BACKUP_SEMANTICS: u32 = 0x0200_0000;
        const OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        const REPARSE_POINT: u32 = 0x400;
        const DEVICE: u32 = 0x40;

        // Keep the canonical path pinned from the package root until the read finishes.
        let ancestors: Vec<_> = path
            .ancestors()
            .skip(1)
            .take_while(|parent| parent.starts_with(base))
            .collect();
        let mut parents = Vec::with_capacity(ancestors.len());
        for parent in ancestors.into_iter().rev() {
            let dir = File::options()
                .read(true)
                .share_mode(SHARE_READ | SHARE_WRITE)
                .custom_flags(BACKUP_SEMANTICS | OPEN_REPARSE_POINT)
                .open(parent)?;
            let metadata = dir.metadata()?;
            if !metadata.is_dir() || metadata.file_attributes() & REPARSE_POINT != 0 {
                return Err(changed_during_read());
            }
            parents.push(dir);
        }
        let file = File::options()
            .read(true)
            .share_mode(SHARE_READ)
            .custom_flags(OPEN_REPARSE_POINT)
            .open(path)?;
        if file.metadata()?.file_attributes() & (REPARSE_POINT | DEVICE) != 0 {
            return Err(changed_during_read());
        }
        Ok(Self {
            file,
            _parents: parents,
        })
    }
}

fn verify_opened_path(
    logical: &Path,
    path: &Path,
    _file: &File,
    expected: &Metadata,
    opened: &Metadata,
) -> io::Result<()> {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        use std::os::fd::AsRawFd;
        let descriptor = Path::new("/proc/self/fd").join(_file.as_raw_fd().to_string());
        if descriptor.read_link()? != path {
            return Err(changed_during_read());
        }
    }
    if same_file_version(expected, opened)
        && logical.canonicalize()? == path
        && same_file_version(opened, &path.symlink_metadata()?)
    {
        Ok(())
    } else {
        Err(changed_during_read())
    }
}

fn changed_during_read() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "source changed while opening or reading",
    )
}

pub(super) fn same_file_version(expected: &Metadata, actual: &Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let identity = |metadata: &Metadata| {
            (
                metadata.dev(),
                metadata.ino(),
                metadata.ctime(),
                metadata.ctime_nsec(),
            )
        };
        if identity(expected) != identity(actual) {
            return false;
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if expected.creation_time() != actual.creation_time() {
            return false;
        }
    }
    actual.is_file()
        && expected.len() == actual.len()
        && expected.modified().ok() == actual.modified().ok()
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn rejects_a_handle_with_the_wrong_identity() {
        let path = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/src/lib.rs"))
            .canonicalize()
            .unwrap();
        let expected = path.symlink_metadata().unwrap();
        let wrong_file = File::open(path.with_file_name("main.rs")).unwrap();
        let error = verify_opened_path(
            &path,
            &path,
            &wrong_file,
            &expected,
            &wrong_file.metadata().unwrap(),
        )
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(error.to_string().contains("source changed"));
    }
}
