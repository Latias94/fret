use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::Arc,
};

use fret_data::{
    asset::{
        AssetBytes, AssetProvider, AssetStatus, AssetUri, LoadOutcome, PackageRoots, load_blueprint,
    },
    schema::DescriptorCatalog,
};
use fret_tooling::{
    Diagnostic, Source, check_blueprint, check_error,
    native::{native_diagnostics, native_projection_diagnostics},
    registry_lock::FRET_LOCK_FILE,
    standard_tags,
};
use tower_lsp_server::ls_types::Uri;

use crate::{
    files::{BuiltinSources, Files, canonical_path, raw_file_path},
    index::Index,
    workspace::OpenDocument,
};

pub(crate) type Overlays<'a> = BTreeMap<&'a Path, (&'a Uri, &'a OpenDocument)>;

#[derive(Debug)]
pub(crate) struct Project {
    pub(crate) files: Files,
    pub(crate) index: Index,
    opened: BTreeMap<PathBuf, Uri>,
    identities: BTreeMap<AssetUri, PathBuf>,
}

impl Project {
    pub(crate) fn new(root: PathBuf, builtin_sources: Arc<BuiltinSources>) -> Self {
        let files = Files::new(root, builtin_sources);
        let index = Index::new(files.package_roots().clone());
        Self {
            files,
            index,
            opened: BTreeMap::new(),
            identities: BTreeMap::new(),
        }
    }

    pub(crate) fn refresh(
        &mut self,
        overlays: &Overlays<'_>,
        dirty: &BTreeSet<PathBuf>,
        initial: bool,
    ) -> (BTreeSet<AssetUri>, BTreeSet<AssetUri>) {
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
                let source = self
                    .files
                    .overlay_path(&uri, |path| overlays.contains_key(path))
                    .and_then(|path| overlays.get(path.as_path()))
                    .map(|(_, doc)| doc.source.with_uri(uri.as_str()))
                    .or_else(|| {
                        let AssetStatus::Ready { bytes, .. } = self.files.fetch(uri.as_str())
                        else {
                            return None;
                        };
                        std::str::from_utf8(bytes.as_ref())
                            .ok()
                            .map(|text| Source::new(uri.as_str(), text))
                    });
                if let Some(source) = source {
                    self.index.insert(uri.clone(), source);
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
        catalog: &DescriptorCatalog,
    ) -> (Vec<Diagnostic>, BTreeSet<AssetUri>) {
        let mut diagnostics = Vec::new();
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
            let native = if projection.imports.is_empty() {
                native_diagnostics(projection.index, catalog, &scope)
            } else {
                native_projection_diagnostics(projection, &documents, catalog, &scope)
            };
            diagnostics.extend(native.into_iter().map(|native| {
                let mut issue = Diagnostic::unresolved(&native.uri, native.message);
                issue.code = native.code.as_str();
                issue.span = native.primary.bytes;
                issue.severity = native.severity;
                issue.version = Some(native.revision.clone());
                if let Some(fix) = native
                    .fixes
                    .into_iter()
                    .find(|fix| fix.revision == native.revision)
                {
                    issue.fix = Some(fix.title);
                    issue.edits = fix.edits;
                }
                issue
            }));
            damaged |= !projection.index.parse().is_ok();
        }
        if damaged {
            return (diagnostics, dependencies);
        }
        let mut provider = Tracking {
            files: &mut self.files,
            entry: (entry, source),
            overlays,
            identities: &mut self.identities,
            dependencies: BTreeSet::new(),
        };
        let tags = standard_tags();
        let compiled = match load_blueprint(&mut provider, entry) {
            Ok(LoadOutcome::Ready(blueprint)) => {
                check_blueprint(&blueprint, &mut provider, &tags).1
            }
            Ok(LoadOutcome::Pending { .. }) => vec![Diagnostic::unresolved(
                entry.as_str(),
                "waiting for an imported asset",
            )],
            Err(error) => check_error(&error, entry.as_str(), &tags),
        };
        for mut issue in compiled {
            if diagnostics
                .iter()
                .any(|native| native.uri == issue.uri && native.span == issue.span)
            {
                continue;
            }
            issue.edits.clear();
            diagnostics.push(issue);
        }
        diagnostics.sort_by(|a, b| {
            (&a.uri, a.span, a.code, &a.message).cmp(&(&b.uri, b.span, b.code, &b.message))
        });
        diagnostics.dedup();
        (diagnostics, provider.dependencies)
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

    fn fetch(&mut self, uri: &str) -> AssetStatus {
        if let Ok(uri) = self.package_roots().resolve(uri) {
            self.dependencies.insert(uri.clone());
            let source = if uri == *self.entry.0 {
                Some(self.entry.1)
            } else {
                let source = self
                    .files
                    .overlay_path(&uri, |path| self.overlays.contains_key(path))
                    .and_then(|path| self.overlays.get(path.as_path()))
                    .map(|(_, doc)| &doc.source);
                if let Some(path) = self.files.source_path(&uri) {
                    self.identities.entry(uri).or_insert(path);
                }
                source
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
        root
    } else if let Some(root) = configured {
        if !path.starts_with(root) {
            return None;
        }
        root.as_path()
    } else if let Some(root) = builtin.root().filter(|root| path.starts_with(root)) {
        root
    } else {
        let parent = path.parent()?;
        parent
            .ancestors()
            .find(|path| path.join(FRET_LOCK_FILE).is_file())
            .unwrap_or(parent)
    };
    Some((root.to_owned(), path))
}
