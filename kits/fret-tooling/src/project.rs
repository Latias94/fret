//! Host-supplied package reads for the canonical Fret compiler.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Component, Path, PathBuf},
};

use fret_compiler::{
    CompileOptions, CompileOutput, CompilerDiagnostic, ComponentContracts, PackageFs,
    ResolvedLintConfig, SourceModuleLink, WorkspaceManifest,
};
use fret_data::{
    BlueprintError, UiBlueprint,
    asset::AssetUri,
    runtime::{BundleError, FretBundle},
};

use crate::{Diagnostic, Source};

mod embedded;

pub use embedded::EmbeddedPackages;
pub use fret_compiler::{
    AbiSnapshot, MANIFEST_FILENAME, MemoryPackageFs, PackageManifest, PackageRole, blake3_64,
    diff_app_abi, normalize_contained_path, parse_manifest,
};

/// Splits a v1 package import into its package ID and `[exports]` key.
pub fn package_import(path: &str) -> Option<(&str, String)> {
    let scope = if path.starts_with('@') {
        path.find('/')? + 1
    } else {
        0
    };
    let end = path
        .get(scope..)?
        .find('/')
        .map_or(path.len(), |end| scope + end);
    let package = path.get(..end)?;
    if scope == end || package.is_empty() || package.contains(['.', '\\', ':']) {
        return None;
    }
    let Some(subpath) = path.get(end + 1..) else {
        return Some((package, ".".into()));
    };
    let relative =
        normalize_contained_path(&fret_compiler::MemoryPackageFs::new(), "", "", subpath).ok()?;
    (!relative.is_empty()).then(|| (package, format!("./{relative}")))
}

pub(crate) fn parse_manifest_metadata(
    source: &str,
) -> (Option<PackageManifest>, Vec<CompilerDiagnostic>) {
    // Package compilation resolves the enclosing workspace and validates its inherited lints.
    let (package, _, diagnostics) = parse_manifest(
        &MemoryPackageFs::new(),
        "",
        source,
        Some(&WorkspaceManifest::default()),
    );
    (package, diagnostics)
}

/// Parses a package manifest when only its authored metadata is needed.
pub fn read_manifest(source: &str) -> Result<PackageManifest, String> {
    let (package, _, diagnostics) = parse_manifest(&MemoryPackageFs::new(), "", source, None);
    if let Some(error) = diagnostics
        .iter()
        .find(|item| item.severity == fret_compiler::Severity::Error)
    {
        return Err(format!("{}: {}", error.code, error.message));
    }
    package.ok_or_else(|| "expected a [package] table in fret.toml".into())
}

/// The shared compiler filesystem used by the CLI and language server.
#[derive(Debug)]
pub struct ProjectFiles<Read, List, Escapes> {
    read: Read,
    list: List,
    escapes: Escapes,
}

impl<Read, List, Escapes> ProjectFiles<Read, List, Escapes>
where
    Read: Fn(&Path) -> Option<Vec<u8>>,
    List: Fn(&Path) -> Option<Vec<String>>,
    Escapes: Fn(&Path) -> bool,
{
    pub fn new(read: Read, list: List, escapes: Escapes) -> Self {
        Self {
            read,
            list,
            escapes,
        }
    }
}

impl<Read, List, Escapes> PackageFs for ProjectFiles<Read, List, Escapes>
where
    Read: Fn(&Path) -> Option<Vec<u8>>,
    List: Fn(&Path) -> Option<Vec<String>>,
    Escapes: Fn(&Path) -> bool,
{
    fn read_bytes(&self, path: &str) -> Option<Vec<u8>> {
        (self.read)(Path::new(path))
    }

    fn list_dir(&self, path: &str) -> Option<Vec<String>> {
        let mut names = (self.list)(Path::new(path))?;
        names.sort_unstable();
        Some(names)
    }

    fn is_symlink_escape(&self, path: &str) -> bool {
        (self.escapes)(Path::new(path))
    }
}

#[derive(Debug)]
pub struct ProjectCompilation {
    pub diagnostics: Vec<Diagnostic>,
    pub bundle: Option<FretBundle>,
    pub fretb: Option<Vec<u8>>,
    pub abi: Option<AbiSnapshot>,
    pub sources: BTreeMap<PathBuf, Source>,
    pub(crate) component_contracts: ComponentContracts,
    source_links: BTreeMap<String, SourceModuleLink>,
    asset_paths: BTreeMap<String, BTreeSet<String>>,
    lints: ResolvedLintConfig,
    manifest_uri: String,
    anchor: PathBuf,
    package: String,
    files: BTreeMap<String, Vec<u8>>,
    origins: BTreeMap<PathBuf, String>,
    manifests: BTreeMap<PathBuf, PackageManifest>,
    entry: Option<String>,
}

impl ProjectCompilation {
    /// Compares a baseline against this App with the candidate package's resolved lint levels.
    pub fn diff_abi(&self, baseline: &AbiSnapshot) -> Option<Vec<Diagnostic>> {
        let candidate = self.abi.as_ref()?;
        Some(
            diff_app_abi(baseline, candidate, &self.lints, &self.manifest_uri)
                .into_iter()
                .map(|item| Diagnostic::from_compiler(item, &self.manifest_uri, None))
                .collect(),
        )
    }

    pub fn entry_source(&self) -> Option<&Source> {
        self.sources.get(&self.anchor.join(self.entry.as_ref()?))
    }

    pub fn matches_entry(&self, uri: &AssetUri) -> bool {
        self.entry_source().is_some_and(|entry| {
            entry.uri() == uri.as_str() || self.export_source(uri) == Some(entry)
        })
    }

    /// Identifies the compiler input behind a public package facade.
    pub fn export_source(&self, uri: &AssetUri) -> Option<&Source> {
        let package = uri.package_id()?;
        let (root, manifest) = self
            .manifests
            .iter()
            .find(|(_, manifest)| manifest.name == package)?;
        let (_, export) = package_import(uri.as_str())?;
        self.sources.get(&root.join(manifest.exports.get(&export)?))
    }

    /// Builds a source-backed adapter for consumers needing `MountedBlueprint` and bindgen metadata.
    pub fn blueprint(&self) -> Result<Option<UiBlueprint>, BlueprintError> {
        if self.bundle.is_none() || self.abi.is_none() {
            return Ok(None);
        }
        let files = self
            .package_files()
            .map(|(name, bytes)| (name.clone(), bytes.clone()));
        UiBlueprint::from_package_files(&self.package, files).map(Some)
    }

    pub fn source_file_ids(&self) -> impl Iterator<Item = (u32, &Source)> {
        self.checked_sources().map(|(id, _, source)| (id, source))
    }

    pub(crate) fn checked_sources(&self) -> impl Iterator<Item = (u32, &str, &Source)> {
        self.package_files()
            .filter(|(name, bytes)| name.ends_with(".fret") && std::str::from_utf8(bytes).is_ok())
            .enumerate()
            .filter_map(|(id, (name, _))| {
                Some((
                    id as u32,
                    name.as_str(),
                    self.sources.get(&self.anchor.join(name))?,
                ))
            })
    }

    pub(crate) fn module_link(&self, path: &str) -> Option<&SourceModuleLink> {
        self.source_links.get(path)
    }

    pub(crate) fn facade_paths(&self) -> impl Iterator<Item = PathBuf> + '_ {
        let root = Path::new(&self.package);
        self.manifests
            .get(&self.anchor.join(root))
            .into_iter()
            .flat_map(move |manifest| manifest.exports.values().map(move |path| root.join(path)))
    }

    pub(crate) fn schema_source_uri(&self, path: &str, source: &Source) -> String {
        let Some(module) = self.module_link(path) else {
            return source.uri().to_owned();
        };
        let relative = Path::new(path)
            .strip_prefix(&module.package_root)
            .ok()
            .and_then(Path::to_str)
            .unwrap_or(path);
        self.schema_uri(&module.package_root, &module.package, relative)
    }

    pub(crate) fn schema_asset_uris(&self) -> impl Iterator<Item = String> + '_ {
        self.asset_paths.iter().flat_map(move |(root, paths)| {
            self.manifests
                .get(&self.anchor.join(root))
                .into_iter()
                .flat_map(move |manifest| {
                    paths
                        .iter()
                        .map(move |path| self.schema_uri(root, &manifest.name, path))
                })
        })
    }

    fn schema_uri(&self, package_root: &str, package: &str, relative: &str) -> String {
        if package_root == self.package {
            relative.to_owned()
        } else if package.starts_with('@') {
            format!("{package}/{relative}")
        } else {
            format!("package://{package}/{relative}")
        }
    }

    pub fn source_uris(&self) -> BTreeMap<u32, &str> {
        self.source_file_ids()
            .map(|(id, source)| (id, source.uri()))
            .collect()
    }

    /// Exact compiler inputs, including manifests and non-source assets.
    pub fn input_files(&self) -> impl Iterator<Item = (PathBuf, &[u8])> {
        self.files
            .iter()
            .map(|(path, bytes)| (self.anchor.join(path), bytes.as_slice()))
    }

    pub fn set_input_origins(&mut self, origins: BTreeMap<PathBuf, String>) {
        self.origins = origins;
    }

    pub fn input_digest(&self) -> String {
        let inputs = self.input_fingerprints().collect::<Vec<_>>();
        crate::sha256(&serde_json::to_vec(&inputs).expect("inputs are JSON serializable"))
    }

    pub fn input_fingerprints(&self) -> impl Iterator<Item = (PathBuf, String)> + '_ {
        self.input_files().map(|(path, bytes)| {
            let input = (
                self.origins.get(&path),
                self.sources.get(&path).map(Source::uri),
                crate::sha256(bytes),
            );
            let digest =
                crate::sha256(&serde_json::to_vec(&input).expect("input is JSON serializable"));
            (path, digest)
        })
    }

    pub(crate) fn app_source_pair(&self, file: u32) -> Option<(&str, &str)> {
        let entry = self.entry.as_deref()?;
        let (source, _) = self
            .package_files()
            .filter(|(name, bytes)| name.ends_with(".fret") && std::str::from_utf8(bytes).is_ok())
            .nth(file as usize)?;
        let prefix = format!("{}/src/", self.package);
        source.starts_with(&prefix).then_some((entry, source))
    }

    pub(crate) fn recompile_sources(&self, sources: &[(&str, String)]) -> Option<Self> {
        let mut captured = MemoryPackageFs::new();
        for (name, bytes) in &self.files {
            let bytes = sources
                .iter()
                .find_map(|(path, text)| (*path == name).then_some(text.as_bytes()))
                .unwrap_or(bytes);
            captured.insert_bytes(name, bytes.to_vec());
        }
        let relative = |path: &Path| {
            Some(
                path.strip_prefix(&self.anchor)
                    .ok()?
                    .to_str()?
                    .replace(std::path::MAIN_SEPARATOR, "/"),
            )
        };
        let fs = ProjectFiles::new(
            |file: &Path| captured.read_bytes(&relative(file)?),
            |dir: &Path| captured.list_dir(&relative(dir)?),
            |_| false,
        );
        compile_project(&fs, &self.anchor.join(&self.package), |path| {
            self.sources.get(path).map_or_else(
                || path.display().to_string(),
                |source| source.uri().to_owned(),
            )
        })
    }

    /// Resolves an import to a source in the captured compiler inputs.
    pub fn import_target(&self, source: &Path, authored: &str) -> Option<&Source> {
        let path = source.strip_prefix(&self.anchor).ok()?.to_str()?;
        if let Some(module) = self.module_link(path) {
            return self
                .sources
                .get(&self.anchor.join(module.imports.get(authored)?));
        }
        let directory = source.parent()?;
        let (root, manifest) = directory
            .ancestors()
            .find_map(|path| self.manifests.get_key_value(path))?;
        if authored.starts_with("./") || authored.starts_with("../") {
            let target = join_relative(directory, authored)?;
            return target
                .starts_with(root.join("src"))
                .then(|| self.sources.get(&target))?;
        }
        let (id, export) = package_import(authored)?;
        let dependency = manifest.dependencies.get(id);
        if dependency.is_none() && manifest.mod_target.as_ref()?.target != id {
            return None;
        }
        let (root, manifest) = if let Some(path) = dependency.and_then(|spec| spec.path.as_deref())
        {
            self.manifests.get_key_value(&join_relative(root, path)?)?
        } else {
            let mut candidates = self
                .manifests
                .iter()
                .filter(|(_, manifest)| manifest.name == id);
            let candidate = candidates.next()?;
            if candidates.next().is_some() {
                return None;
            }
            candidate
        };
        self.sources.get(&root.join(manifest.exports.get(&export)?))
    }

    fn package_files(&self) -> impl Iterator<Item = (&String, &Vec<u8>)> {
        let entry = self
            .entry
            .as_ref()
            .and_then(|entry| self.files.get_key_value(entry));
        entry.into_iter().chain(
            self.files
                .iter()
                .filter(|(name, _)| Some(*name) != self.entry.as_ref()),
        )
    }
}

fn join_relative(root: &Path, relative: &str) -> Option<PathBuf> {
    Path::new(relative)
        .components()
        .try_fold(root.to_owned(), |mut path, part| {
            match part {
                Component::Normal(name) => path.push(name),
                Component::CurDir => {}
                Component::ParentDir if path.pop() => {}
                _ => return None,
            }
            Some(path)
        })
}

/// Compiles the actual package and captures the authored modules read by the compiler.
pub fn compile_project(
    fs: &impl PackageFs,
    package_root: &Path,
    source_uri: impl Fn(&Path) -> String,
) -> Option<ProjectCompilation> {
    // The virtual filesystem uses slash-separated, drive-independent paths.
    let anchor = package_root.ancestors().last()?;
    let package = package_root
        .strip_prefix(anchor)
        .ok()?
        .to_str()?
        .replace(std::path::MAIN_SEPARATOR, "/");
    let path = |relative: &str| anchor.join(relative);
    let sources = std::cell::RefCell::new(BTreeMap::<PathBuf, Source>::new());
    let files = std::cell::RefCell::new(BTreeMap::<String, Vec<u8>>::new());
    let fs = ProjectFiles::new(
        |relative: &Path| {
            let relative = relative.to_str()?;
            if let Some(bytes) = files.borrow().get(relative) {
                return Some(bytes.clone());
            }
            let physical = path(relative);
            let bytes = fs.read_bytes(physical.to_str()?)?;
            if physical.extension().is_some_and(|ext| ext == "fret")
                && let Ok(text) = std::str::from_utf8(&bytes)
            {
                sources
                    .borrow_mut()
                    .entry(physical.clone())
                    .or_insert_with(|| Source::new(source_uri(&physical), text));
            }
            files
                .borrow_mut()
                .insert(relative.to_owned(), bytes.clone());
            Some(bytes)
        },
        |directory: &Path| fs.list_dir(anchor.join(directory).to_str()?),
        |relative: &Path| {
            anchor
                .join(relative)
                .to_str()
                .is_none_or(|path| fs.is_symlink_escape(path))
        },
    );
    let options = CompileOptions::default();
    let CompileOutput {
        diagnostics,
        fretb,
        abi_snapshot,
        component_contracts,
        source_links,
        asset_paths,
        lints,
        ..
    } = fret_compiler::compile_package_with_contracts(&fs, &package, None, &options);
    let manifest_uri = source_uri(&package_root.join(MANIFEST_FILENAME));
    let mut diagnostics = diagnostics
        .into_iter()
        .map(|diagnostic| {
            let uri = source_uri(&path(&diagnostic.path));
            let source = fs
                .read_utf8(&diagnostic.path)
                .map(|text| Source::new(&uri, text));
            Diagnostic::from_compiler(diagnostic, &uri, source.as_ref())
        })
        .collect::<Vec<_>>();
    let bundle = fretb.as_deref().and_then(|bytes| {
        match FretBundle::from_fretb(bytes, &options.mount_profile) {
            Ok(bundle) => Some(bundle),
            Err(error) => {
                diagnostics.push(bundle_diagnostic(&manifest_uri, error));
                None
            }
        }
    });
    let files = files.into_inner();
    let manifests: BTreeMap<_, _> = files
        .iter()
        .filter_map(|(relative, bytes)| {
            let physical = path(relative);
            if physical.file_name()?.to_str()? != MANIFEST_FILENAME {
                return None;
            }
            let (manifest, diagnostics) = parse_manifest_metadata(std::str::from_utf8(bytes).ok()?);
            if diagnostics
                .iter()
                .any(|item| item.severity == fret_compiler::Severity::Error)
            {
                return None;
            }
            Some((physical.parent()?.to_owned(), manifest?))
        })
        .collect();
    let entry = manifests
        .get(package_root)
        .and_then(|manifest| manifest.entry.as_ref())
        .map(|entry| {
            Path::new(&package)
                .join(entry)
                .to_string_lossy()
                .replace(std::path::MAIN_SEPARATOR, "/")
        });
    Some(ProjectCompilation {
        diagnostics,
        fretb: bundle.as_ref().and(fretb),
        bundle,
        abi: abi_snapshot,
        sources: sources.into_inner(),
        component_contracts,
        source_links,
        asset_paths,
        lints,
        manifest_uri,
        anchor: anchor.to_owned(),
        package,
        files,
        origins: BTreeMap::new(),
        manifests,
        entry,
    })
}

fn bundle_diagnostic(uri: &str, error: BundleError) -> Diagnostic {
    let mut diagnostic = Diagnostic::unresolved(uri, error.to_string());
    diagnostic.code = "E608";
    diagnostic
}
