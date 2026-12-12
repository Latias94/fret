use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};

use fret_data::{
    SourceSpan,
    asset::{
        AssetBytes, AssetProvider, AssetStatus, AssetUri, LoadOutcome, PackageRoots, load_blueprint,
    },
    patch::CompiledModule,
    schema::{DescriptorCatalog, EngineRegistryPins, EngineSchemaManifest, TypeId},
};
use fret_tooling::{
    Diagnostic, Source,
    catalog::{ProjectCatalog, ProjectCatalogError},
    check_blueprint, check_error,
    diagnostics::{deprecation_diagnostics, distinct_compiler_diagnostics, projection_diagnostics},
    project::{ProjectCompilation, ProjectFiles, compile_project},
    registry_lock::FRET_LOCK_FILE,
    semantic::Location,
};
use tower_lsp_server::ls_types::Uri;

use crate::{
    actions,
    files::{BuiltinSources, Files, canonical_path, project_manifest, raw_file_path, read},
    index::Index,
    workspace::OpenDocument,
};

pub(crate) type Overlays<'a> = BTreeMap<&'a Path, (&'a Uri, &'a OpenDocument)>;

pub(crate) struct Issue {
    pub(crate) diagnostic: Diagnostic,
    pub(crate) related: Vec<Location>,
}

#[derive(Debug)]
pub(crate) struct Project {
    pub(crate) files: Files,
    pub(crate) index: Index,
    opened: BTreeMap<PathBuf, Uri>,
    identities: BTreeMap<AssetUri, PathBuf>,
    linked: BTreeMap<AssetUri, LinkedDocument>,
    catalog: ProjectCatalog,
    catalog_error: Option<ProjectCatalogError>,
    manifest: Option<PathBuf>,
    workspace: PathBuf,
    compilation: Option<ProjectCompilation>,
}

#[derive(Clone, Debug)]
pub(crate) struct LinkedDocument {
    pub(crate) module: Arc<CompiledModule>,
    files: BTreeMap<AssetUri, Vec<u32>>,
}

impl LinkedDocument {
    pub(crate) fn declaration_type(
        &self,
        uri: &str,
        span: fret_tooling::ByteSpan,
    ) -> Option<TypeId> {
        let mut types = self
            .files
            .get(&AssetUri::new(uri).ok()?)?
            .iter()
            .filter_map(|&file_id| {
                self.module.type_graph().declaration_type(SourceSpan {
                    file_id,
                    start: span.start,
                    len: span.end - span.start,
                })
            });
        let first = types.next()?;
        types.all(|ty| ty == first).then_some(first)
    }
}

impl Project {
    pub(crate) fn new(
        root: PathBuf,
        workspace: PathBuf,
        builtin_sources: Arc<BuiltinSources>,
        explicit: Option<&Path>,
    ) -> Self {
        let files = Files::new(root, &workspace, builtin_sources);
        let index = Index::new(files.package_roots().clone());
        let (manifest, catalog, catalog_error) = match files.catalog(explicit) {
            Ok((manifest, catalog)) => (manifest, catalog, None),
            Err(error) => (None, ProjectCatalog::default(), Some(error)),
        };
        Self {
            files,
            index,
            opened: BTreeMap::new(),
            identities: BTreeMap::new(),
            linked: BTreeMap::new(),
            catalog,
            catalog_error,
            manifest,
            workspace,
            compilation: None,
        }
    }

    pub(crate) fn catalog(&self) -> &DescriptorCatalog {
        self.catalog.descriptors()
    }

    pub(crate) fn catalog_input(&self) -> Option<&Path> {
        self.catalog_error
            .as_ref()
            .map(|error| error.path.as_path())
            .or_else(|| self.catalog.path())
    }

    pub(crate) fn mis_cased_input(&self) -> Option<&Path> {
        let error = self.catalog_error.as_ref()?;
        (error.code == "E601").then_some(error.path.as_path())
    }

    pub(crate) fn refresh(
        &mut self,
        overlays: &Overlays<'_>,
        dirty: &BTreeSet<PathBuf>,
        initial: bool,
    ) -> (BTreeSet<AssetUri>, BTreeSet<AssetUri>) {
        let package_changed =
            self.manifest.is_some() && dirty.iter().any(|path| self.files.logical(path).is_some());
        if package_changed {
            self.compilation = None;
        }
        let opened = overlays
            .iter()
            .filter_map(|(&path, &(uri, _))| Some((path, uri, self.files.logical(path)?)));
        self.opened = opened
            .clone()
            .map(|(path, uri, _)| (path.to_owned(), uri.clone()))
            .collect();
        let dirty = self.dirty_assets(dirty);
        let mut affected: BTreeSet<_> = dirty
            .iter()
            .flat_map(|uri| self.index.affected_by(uri))
            .collect();
        let mut seeds = dirty.clone();
        if initial {
            seeds.extend(self.files.workspace_sources());
            seeds.extend(opened.map(|(_, _, logical)| logical));
        }
        self.refresh_index(overlays, seeds);
        affected.extend(dirty.iter().flat_map(|uri| self.index.affected_by(uri)));
        self.linked.retain(|uri, _| !affected.contains(uri));
        (affected, dirty)
    }

    fn refresh_index(&mut self, overlays: &Overlays<'_>, seeds: BTreeSet<AssetUri>) {
        let mut pending: Vec<_> = seeds.iter().cloned().collect();
        let mut visited = BTreeSet::new();
        while let Some(uri) = pending.pop() {
            if !visited.insert(uri.clone()) {
                continue;
            }
            if seeds.contains(&uri) || self.index.source(&uri).is_none() {
                if let Some(path) = self.files.source_path(&uri) {
                    self.identities.insert(uri.clone(), path);
                }
                let source = match self
                    .files
                    .overlay_path(&uri, |path| overlays.contains_key(path))
                    .and_then(|path| overlays.get(path.as_path()))
                {
                    Some((_, doc)) => (!doc.desynced).then(|| doc.source.with_uri(uri.as_str())),
                    None => (|| {
                        let AssetStatus::Ready { bytes, .. } = self.files.fetch(uri.as_str())
                        else {
                            return None;
                        };
                        std::str::from_utf8(bytes.as_ref())
                            .ok()
                            .map(|text| Source::new(uri.as_str(), text))
                    })(),
                };
                if let Some(source) = source {
                    self.index.insert(uri.clone(), source, |from, path| {
                        self.files.resolve_import(from, path)
                    });
                } else {
                    self.index.remove(&uri);
                }
            }
            pending.extend(
                self.index
                    .import_targets(&uri)
                    .filter(|&target| !visited.contains(target))
                    .cloned(),
            );
        }
    }

    pub(crate) fn inspect(
        &mut self,
        entry: &AssetUri,
        source: &Source,
        overlays: &Overlays<'_>,
        manifest: Option<&EngineSchemaManifest>,
    ) -> (Vec<Issue>, BTreeSet<AssetUri>) {
        self.linked.remove(entry);
        let mut diagnostics = Vec::new();
        if let Some(error) = &self.catalog_error {
            let mut issue = error.diagnostic(entry.as_str());
            issue.message = format!("{}: {}", error.path.display(), issue.message);
            diagnostics.push(Issue {
                diagnostic: issue,
                related: Vec::new(),
            });
            return (diagnostics, BTreeSet::new());
        }
        let catalog = self.catalog();
        let dependencies = self.index.dependencies(entry);
        let documents: Vec<_> = dependencies
            .iter()
            .filter_map(|uri| self.index.projection(uri))
            .collect();
        let mut damaged = false;
        for projection in &documents {
            let Ok(uri) = self.files.package_roots().resolve(projection.index.uri()) else {
                continue;
            };
            let scope = self.index.scope(&uri, catalog);
            let semantic = projection_diagnostics(projection, &documents, catalog, &scope);
            diagnostics.extend(semantic.into_iter().map(|mut semantic| Issue {
                related: std::mem::take(&mut semantic.related),
                diagnostic: semantic.into_diagnostic(),
            }));
            diagnostics.extend(
                deprecation_diagnostics(projection, &documents)
                    .into_iter()
                    .map(|diagnostic| Issue {
                        diagnostic,
                        related: Vec::new(),
                    }),
            );
            damaged |= !projection.index.parse().is_ok();
        }
        if damaged {
            return (diagnostics, dependencies);
        }
        if self.manifest.is_some() || self.files.is_embedded(entry) {
            return self.inspect_package(entry, diagnostics, overlays, manifest);
        }
        let mut provider = Tracking {
            files: &mut self.files,
            entry: (entry, source),
            overlays,
            identities: &mut self.identities,
            dependencies: BTreeSet::new(),
        };
        let tags = self.catalog.tags();
        let compiled = match load_blueprint(&mut provider, entry) {
            Ok(LoadOutcome::Ready(blueprint)) => {
                let (module, mut diagnostics) = check_blueprint(&blueprint, &mut provider, tags);
                let module = module.filter(|module| {
                    if let Some(expected) = manifest
                        && let Err(message) = check_manifest(module, expected)
                    {
                        let mut issue = Diagnostic::unresolved(entry.as_str(), message);
                        issue.code = "schema.manifest-mismatch";
                        diagnostics.push(issue);
                        return false;
                    }
                    true
                });
                if let Some(module) = module {
                    let mut files = BTreeMap::<_, Vec<_>>::new();
                    for (id, snapshot) in blueprint.source_snapshots.iter().enumerate() {
                        if let Some(uri) = snapshot.uri() {
                            files.entry(uri.clone()).or_default().push(id as u32);
                        }
                    }
                    self.linked
                        .insert(entry.clone(), LinkedDocument { module, files });
                }
                diagnostics
            }
            Ok(LoadOutcome::Pending { .. }) => vec![Diagnostic::unresolved(
                entry.as_str(),
                "waiting for an imported asset",
            )],
            Err(error) => check_error(&error, entry.as_str(), tags),
        };
        let compiler = distinct_compiler_diagnostics(
            diagnostics.iter().map(|item| &item.diagnostic),
            compiled,
        );
        for mut issue in compiler {
            let related = actions::decorate(&self.index, &mut issue)
                .into_iter()
                .collect();
            diagnostics.push(Issue {
                diagnostic: issue,
                related,
            });
        }
        sort_issues(&mut diagnostics);
        (diagnostics, provider.dependencies)
    }

    pub(crate) fn linked(&self, uri: &AssetUri) -> Option<&LinkedDocument> {
        self.linked.get(uri)
    }

    fn inspect_package(
        &mut self,
        entry: &AssetUri,
        mut issues: Vec<Issue>,
        overlays: &Overlays<'_>,
        manifest: Option<&EngineSchemaManifest>,
    ) -> (Vec<Issue>, BTreeSet<AssetUri>) {
        let embedded;
        let package = if self.manifest.is_some() {
            if self.compilation.is_none() {
                self.compilation = self.compile_package(overlays);
            }
            self.compilation.as_ref()
        } else {
            embedded = self
                .files
                .embedded_packages(Path::new("registry"))
                .and_then(|assets| {
                    assets.compile_entry(entry, |uri| self.overlay_bytes(uri, overlays))
                });
            match &embedded {
                Ok(compilation) => compilation.as_ref(),
                Err(message) => {
                    issues.push(Issue {
                        diagnostic: Diagnostic::unresolved(entry.as_str(), message),
                        related: Vec::new(),
                    });
                    return (issues, BTreeSet::new());
                }
            }
        };
        let Some(package) = package else {
            let issue = Diagnostic::unresolved(entry.as_str(), "cannot read Fret package");
            issues.push(Issue {
                diagnostic: issue,
                related: Vec::new(),
            });
            return (issues, BTreeSet::new());
        };
        let dependencies = package
            .sources
            .values()
            .filter_map(|source| AssetUri::new(source.uri()).ok())
            .collect();
        let diagnostics = distinct_compiler_diagnostics(
            issues.iter().map(|item| &item.diagnostic),
            package.diagnostics.clone(),
        );
        issues.extend(diagnostics.into_iter().map(|mut diagnostic| {
            let related = actions::decorate(&self.index, &mut diagnostic)
                .into_iter()
                .collect();
            Issue {
                diagnostic,
                related,
            }
        }));
        let checked = package.blueprint().and_then(|blueprint| {
            blueprint
                .map(|blueprint| blueprint.compile(self.catalog.tags()))
                .transpose()
        });
        match checked {
            Ok(Some(module)) => {
                if let Some(expected) = manifest
                    && let Err(message) = check_manifest(&module, expected)
                {
                    let mut diagnostic = Diagnostic::unresolved(entry.as_str(), message);
                    diagnostic.code = "schema.manifest-mismatch";
                    issues.push(Issue {
                        diagnostic,
                        related: Vec::new(),
                    });
                } else {
                    let mut files = BTreeMap::<_, Vec<_>>::new();
                    for (id, source) in package.source_file_ids() {
                        if let Ok(uri) = AssetUri::new(source.uri()) {
                            files.entry(uri).or_default().push(id);
                        }
                    }
                    self.linked
                        .insert(entry.clone(), LinkedDocument { module, files });
                }
            }
            Ok(None) => {}
            Err(error) => issues.extend(
                check_error(&error, entry.as_str(), self.catalog.tags())
                    .into_iter()
                    .map(|diagnostic| Issue {
                        diagnostic,
                        related: Vec::new(),
                    }),
            ),
        }
        sort_issues(&mut issues);
        (issues, dependencies)
    }

    fn compile_package(&self, overlays: &Overlays<'_>) -> Option<ProjectCompilation> {
        let package = self.manifest.as_deref()?.parent()?;
        let boundary = &self.workspace;
        let embedded = self.files.embedded_packages(package.parent()?).ok()?;
        let eligible = |path: &Path| {
            path.starts_with(boundary)
                && canonical_path(path).is_some_and(|canonical| canonical == path)
        };
        let fs = ProjectFiles::new(
            |path: &Path| {
                if eligible(path) {
                    if let Some((_, open)) = overlays.get(path) {
                        return (!open.desynced).then(|| open.source.text().as_bytes().to_vec());
                    }
                    if let Ok(bytes) = read(boundary, path, 64 * 1024 * 1024) {
                        return Some(bytes);
                    }
                }
                self.overlay_bytes(embedded.uri(path)?, overlays)
                    .or_else(|| embedded.read(path))
            },
            |path: &Path| {
                let mut names: BTreeSet<_> = embedded.list(path).cloned().collect();
                if eligible(path) {
                    names.extend(
                        fs::read_dir(path)
                            .into_iter()
                            .flatten()
                            .filter_map(|entry| entry.ok()?.file_name().into_string().ok()),
                    );
                    names.extend(
                        overlays
                            .keys()
                            .filter(|file| file.parent() == Some(path))
                            .filter_map(|file| Some(file.file_name()?.to_str()?.to_owned())),
                    );
                }
                Some(names.into_iter().collect())
            },
            |path: &Path| {
                !eligible(path)
                    && !boundary.starts_with(path)
                    && embedded.uri(path).is_none()
                    && embedded.list(path).next().is_none()
            },
        );
        compile_project(&self.catalog.package_files(&fs, package), package, |path| {
            embedded
                .uri(path)
                .cloned()
                .or_else(|| self.files.logical(path))
                .map_or_else(|| path.display().to_string(), |uri| uri.to_string())
        })
    }

    fn overlay_bytes(&self, uri: &AssetUri, overlays: &Overlays<'_>) -> Option<Vec<u8>> {
        let path = self
            .files
            .overlay_path(uri, |path| overlays.contains_key(path))?;
        let (_, open) = overlays.get(path.as_path())?;
        (!open.desynced).then(|| open.source.text().as_bytes().to_vec())
    }

    pub(crate) fn uri(&self, logical: &AssetUri) -> Option<Uri> {
        self.files
            .overlay_path(logical, |path| self.opened.contains_key(path))
            .and_then(|path| self.opened.get(&path).cloned())
            .or_else(|| self.files.uri(logical, self.index.source(logical)?.text()))
    }

    pub(crate) fn open_uri(&self, path: &Path) -> Option<&Uri> {
        self.opened.get(path)
    }

    pub(crate) fn writable_path(&self, logical: &AssetUri) -> Option<PathBuf> {
        let disk = self.files.disk_path(logical)?;
        let path = self.files.source_path(logical)?;
        if self.identities.get(logical) != Some(&path) {
            return None;
        }
        if let Some(uri) = self.opened.get(&path) {
            return (canonical_path(&raw_file_path(uri)?)? == path).then_some(path);
        }
        (disk == path && path.is_file()).then_some(path)
    }

    fn dirty_assets(&self, paths: &BTreeSet<PathBuf>) -> BTreeSet<AssetUri> {
        paths
            .iter()
            .filter_map(|path| self.files.logical(path))
            .chain(
                self.identities
                    .iter()
                    .filter(|(logical, path)| {
                        paths.contains(*path)
                            || self
                                .files
                                .disk_path(logical)
                                .is_some_and(|disk| paths.contains(&disk))
                    })
                    .map(|(logical, _)| logical.clone()),
            )
            .collect()
    }
}

fn sort_issues(issues: &mut Vec<Issue>) {
    issues.sort_by(|a, b| {
        let (a, b) = (&a.diagnostic, &b.diagnostic);
        (&a.uri, a.span, a.code, &a.message).cmp(&(&b.uri, b.span, b.code, &b.message))
    });
    issues.dedup_by(|a, b| a.diagnostic == b.diagnostic && a.related == b.related);
}

fn check_manifest(module: &CompiledModule, expected: &EngineSchemaManifest) -> Result<(), String> {
    let pins = EngineRegistryPins {
        intrinsics: expected.intrinsics.clone(),
        codecs: expected.codecs.clone(),
        directives: expected.directives.clone(),
        capabilities: expected.capabilities.clone(),
        reflection: expected.reflection.clone(),
    };
    let actual = module
        .engine_schema_manifest(expected.engine_contract, pins)
        .map_err(|error| error.to_string())?;
    if &actual == expected {
        Ok(())
    } else {
        Err(format!(
            "Engine schema manifest mismatch. Expected {}, got {}",
            expected.digest(),
            actual.digest()
        ))
    }
}

struct Tracking<'a, 'open> {
    files: &'a mut Files,
    entry: (&'a AssetUri, &'a Source),
    overlays: &'a Overlays<'open>,
    identities: &'a mut BTreeMap<AssetUri, PathBuf>,
    dependencies: BTreeSet<AssetUri>,
}

impl AssetProvider for Tracking<'_, '_> {
    fn package_roots(&self) -> &PackageRoots {
        self.files.package_roots()
    }

    fn companion_palette_candidates(&self, package: &str) -> Vec<AssetUri> {
        self.files.companion_palette_candidates(package)
    }

    fn fetch(&mut self, uri: &str) -> AssetStatus {
        if let Ok(uri) = self.package_roots().resolve(uri) {
            self.dependencies.insert(uri.clone());
            let source = if uri == *self.entry.0 {
                Some(self.entry.1)
            } else {
                let source = self
                    .files
                    .overlay_path(&uri, |path| self.overlays.contains_key(path))
                    .and_then(|path| self.overlays.get(path.as_path()));
                if let Some(path) = self.files.source_path(&uri) {
                    self.identities.entry(uri).or_insert(path);
                }
                if source.is_some_and(|(_, doc)| doc.desynced) {
                    return AssetStatus::Pending;
                }
                source.map(|(_, doc)| &doc.source)
            };
            if let Some(source) = source {
                return AssetStatus::Ready {
                    bytes: AssetBytes::Shared(source.text().as_bytes().into()),
                    rev: u64::from_str_radix(&source.version()[..16], 16).unwrap_or_default(),
                };
            }
        }
        self.files.fetch(uri)
    }

    fn revision(&self, uri: &str) -> Option<u64> {
        self.files.revision(uri)
    }
}

pub(crate) fn locate_file<'a>(
    folders: &BTreeMap<PathBuf, PathBuf>,
    builtin: &BuiltinSources,
    raw: &Path,
    opened_path: Option<&'a Path>,
) -> Option<(PathBuf, Cow<'a, Path>)> {
    // Pick the workspace from the spelling the client opened. An escaped symlink must not
    // fall through to the standalone-file root or another configured workspace.
    let configured = folders
        .iter()
        .filter(|(folder, root)| raw.starts_with(folder) || raw.starts_with(root))
        .max_by_key(|(folder, root)| {
            if raw.starts_with(folder) {
                folder
            } else {
                root
            }
            .components()
            .count()
        })
        .map(|(_, root)| root)
        .or_else(|| {
            if folders.is_empty() {
                return None;
            }
            // An editor can spell an ancestor of the workspace differently. Match workspace
            // ancestors without letting a link inside one workspace switch to a sibling.
            raw.ancestors()
                .skip(1)
                .filter_map(canonical_path)
                .filter_map(|ancestor| {
                    folders
                        .values()
                        .find(|root| root.as_path() == ancestor.as_path())
                })
                .reduce(|inner, outer| {
                    if inner.starts_with(outer) {
                        inner
                    } else {
                        outer
                    }
                })
        });
    let path = match opened_path {
        Some(path) => Cow::Borrowed(path),
        None => Cow::Owned(canonical_path(raw)?),
    };
    let root = if let Some(root) = builtin
        .root()
        .filter(|root| raw.starts_with(root) && path.starts_with(root))
    {
        root.to_owned()
    } else if let Some(root) = configured {
        if !path.starts_with(root) {
            return None;
        }
        project_root(path.parent()?, Some(root)).unwrap_or_else(|| root.to_owned())
    } else if let Some(root) = builtin.root().filter(|root| path.starts_with(root)) {
        root.to_owned()
    } else {
        let parent = path.parent()?;
        project_root(parent, None).unwrap_or_else(|| {
            parent
                .ancestors()
                .find(|path| path.join(FRET_LOCK_FILE).is_file())
                .unwrap_or(parent)
                .to_owned()
        })
    };
    Some((root, path))
}

fn project_root(start: &Path, boundary: Option<&Path>) -> Option<PathBuf> {
    let manifest = match project_manifest(start, boundary) {
        Ok(manifest) => manifest?,
        Err(error) if error.path.is_file() => error.path,
        Err(_) => return None,
    };
    manifest.parent().map(Path::to_owned)
}
