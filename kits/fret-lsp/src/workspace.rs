use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet, HashMap},
    path::{Path, PathBuf},
    sync::Arc,
};

use fret_data::{
    asset::{AssetProvider, AssetUri},
    schema::EngineSchemaManifest,
};
use fret_tooling::{
    ByteSpan, Diagnostic as Issue, Severity, Source, TextEdit,
    diagnostics::DiagnosticTag as IssueTag,
    semantic::{DocumentIndex, RenameDocument, RenameError, plan_rename_with_catalog},
};
use serde_json::json;
use tower_lsp_server::{
    jsonrpc::{Error, Result},
    ls_types::{
        CodeAction, CodeActionKind, CodeActionParams, CodeActionResponse, Diagnostic,
        DiagnosticRelatedInformation, DiagnosticSeverity, DocumentChangeOperation, DocumentChanges,
        Location, NumberOrString, OneOf, Range, RenameFile, ResourceOp,
        TextDocumentContentChangeEvent, TextDocumentItem, TextDocumentPositionParams, Uri,
        WorkspaceEdit,
    },
};

use crate::{
    bindings::read_index,
    files::{
        BuiltinSources, Files, canonical_path, catalog_path, is_rust_source, is_source, lock_path,
        project_manifest, raw_file_path, read_text,
    },
    index::Location as SymbolLocation,
    positions::{apply_changes, document_edit, offset, range, span},
    project::{Issue as ProjectIssue, Overlays, Project, locate_file},
};

#[derive(Debug)]
pub(crate) struct OpenDocument {
    raw_path: PathBuf,
    path: PathBuf,
    version: i32,
    pub(crate) source: Source,
    pub(crate) desynced: bool,
    updated: u64,
}

#[derive(Debug)]
pub(crate) struct Workspace {
    folders: BTreeMap<PathBuf, PathBuf>,
    projects: BTreeMap<PathBuf, Project>,
    open: BTreeMap<Uri, OpenDocument>,
    published: BTreeMap<Uri, Report>,
    builtin_sources: Arc<BuiltinSources>,
    explicit_catalog: Option<PathBuf>,
    engine_manifest: Option<EngineSchemaManifest>,
    generation: u64,
    capabilities: EditCapabilities,
}

#[derive(Debug, Default)]
pub(crate) struct EditCapabilities {
    pub(crate) diagnostic_data: bool,
    pub(crate) document_changes: bool,
    pub(crate) rename_files: bool,
}

#[derive(Debug)]
struct Report {
    dependencies: BTreeSet<AssetUri>,
    fixes: Vec<(Diagnostic, Issue)>,
}

#[derive(Debug)]
pub(crate) struct Publication {
    pub(crate) uri: Uri,
    pub(crate) version: Option<i32>,
    pub(crate) diagnostics: Vec<Diagnostic>,
}

impl Workspace {
    pub(crate) fn new(explicit_catalog: Option<PathBuf>) -> Self {
        Self {
            folders: BTreeMap::new(),
            projects: BTreeMap::new(),
            open: BTreeMap::new(),
            published: BTreeMap::new(),
            builtin_sources: Arc::default(),
            explicit_catalog,
            engine_manifest: None,
            generation: 0,
            capabilities: EditCapabilities::default(),
        }
    }

    pub(crate) fn configure(
        &mut self,
        folders: Vec<Uri>,
        capabilities: EditCapabilities,
        engine_manifest: Option<EngineSchemaManifest>,
    ) {
        self.folders = folders.iter().filter_map(workspace_folder).collect();
        self.capabilities = capabilities;
        self.engine_manifest = engine_manifest;
    }

    pub(crate) fn folders(&mut self, added: Vec<Uri>, removed: Vec<Uri>) -> Vec<Publication> {
        for path in removed.iter().filter_map(raw_file_path) {
            self.folders.remove(&path);
        }
        self.folders
            .extend(added.iter().filter_map(workspace_folder));
        self.refresh(BTreeSet::new(), true)
    }

    pub(crate) fn open(&mut self, document: TextDocumentItem) -> Vec<Publication> {
        let Some(raw_path) =
            raw_file_path(&document.uri).filter(|path| is_source(path) || is_rust_source(path))
        else {
            return Vec::new();
        };
        let fret = is_source(&raw_path);
        let Some((_, path)) = locate_file(&self.folders, &self.builtin_sources, &raw_path, None)
        else {
            return Vec::new();
        };
        let path = path.into_owned();
        if self
            .open
            .get(&document.uri)
            .is_some_and(|open| open.version >= document.version)
        {
            return Vec::new();
        }
        let source = Source::new(document.uri.as_str(), document.text);
        self.generation += 1;
        self.open.insert(
            document.uri,
            OpenDocument {
                raw_path,
                path: path.clone(),
                version: document.version,
                source,
                desynced: false,
                updated: self.generation,
            },
        );
        if fret {
            self.refresh(BTreeSet::from([path]), false)
        } else {
            Vec::new()
        }
    }

    pub(crate) fn change(
        &mut self,
        uri: Uri,
        version: i32,
        changes: Vec<TextDocumentContentChangeEvent>,
    ) -> Vec<Publication> {
        let Some(open) = self
            .open
            .get_mut(&uri)
            .filter(|open| version > open.version)
        else {
            return Vec::new();
        };
        open.version = version;
        let full = changes.iter().rposition(|change| change.range.is_none());
        if open.desynced && full.is_none() {
            return Vec::new();
        }
        let Some(candidate) =
            apply_changes(&open.source, changes.into_iter().skip(full.unwrap_or(0)))
        else {
            open.desynced = true;
            self.generation += 1;
            open.updated = self.generation;
            let path = open.path.clone();
            if is_source(&path) {
                return self.refresh(BTreeSet::from([path]), false);
            }
            return Vec::new();
        };
        open.source = candidate;
        open.desynced = false;
        self.generation += 1;
        open.updated = self.generation;
        if !is_source(&open.raw_path) {
            return Vec::new();
        }
        let path = open.path.clone();
        self.refresh(BTreeSet::from([path]), false)
    }

    pub(crate) fn close(&mut self, uri: Uri) -> Vec<Publication> {
        let Some(open) = self.open.remove(&uri) else {
            return Vec::new();
        };
        if !is_source(&open.raw_path) {
            return Vec::new();
        }
        self.published.remove(&uri);
        let mut results = vec![Publication {
            uri,
            version: None,
            diagnostics: Vec::new(),
        }];
        results.extend(self.refresh(BTreeSet::from([open.path]), false));
        results
    }

    pub(crate) fn disk_changed(&mut self, uris: Vec<Uri>) -> Vec<Publication> {
        let catalog_changed = |path: &Path| {
            catalog_path(path)
                || self.explicit_catalog.as_deref() == Some(path)
                || self
                    .projects
                    .values()
                    .any(|project| project.catalog_input() == Some(path))
        };
        let dirty: BTreeSet<_> = uris
            .iter()
            .filter_map(raw_file_path)
            .flat_map(|raw| {
                let canonical = canonical_path(&raw);
                // Also invalidate an import when a watched symlink changes its target.
                let lexical = raw
                    .parent()
                    .and_then(canonical_path)
                    .zip(raw.file_name())
                    .map(|(parent, name)| parent.join(name));
                [Some(raw), lexical, canonical].into_iter().flatten()
            })
            .filter(|path| is_source(path) || lock_path(path) || catalog_changed(path))
            .collect();
        if dirty.is_empty() {
            return Vec::new();
        }
        let reset = dirty
            .iter()
            .any(|path| lock_path(path) || catalog_changed(path));
        self.refresh(dirty, reset)
    }

    fn refresh(&mut self, dirty: BTreeSet<PathBuf>, reset: bool) -> Vec<Publication> {
        if reset {
            self.projects.clear();
        }
        let mut active = BTreeMap::<PathBuf, Vec<_>>::new();
        let mut results = Vec::new();
        for (uri, document) in &self.open {
            if !is_source(&document.raw_path) {
                continue;
            }
            if let Some(root) = document_root(&self.folders, &self.builtin_sources, document) {
                active.entry(root).or_default().push((uri, document));
            } else if self.published.remove(uri).is_some() {
                results.push(Publication {
                    uri: uri.clone(),
                    version: Some(document.version),
                    diagnostics: Vec::new(),
                });
            }
        }
        let overlays = open_overlays(active.values().flatten().copied());
        self.projects.retain(|root, _| active.contains_key(root));
        for (root, docs) in active {
            let initial = !self.projects.contains_key(&root);
            let workspace = self
                .folders
                .values()
                .filter(|path| root.starts_with(path))
                .max_by_key(|path| path.components().count())
                .unwrap_or(&root)
                .clone();
            let project = self.projects.entry(root.clone()).or_insert_with(|| {
                Project::new(
                    root,
                    workspace,
                    self.builtin_sources.clone(),
                    self.explicit_catalog.as_deref(),
                )
            });
            let (affected, changed) = project.refresh(&overlays, &dirty, initial);
            for (client_uri, open) in docs {
                if open.desynced {
                    if self.published.remove(client_uri).is_some() {
                        results.push(Publication {
                            uri: client_uri.clone(),
                            version: Some(open.version),
                            diagnostics: Vec::new(),
                        });
                    }
                    continue;
                }
                let Some(uri) = project.files.logical(&open.path) else {
                    continue;
                };
                if project
                    .index
                    .source(&uri)
                    .is_some_and(|indexed| indexed.version() != open.source.version())
                {
                    if self.published.remove(client_uri).is_some() {
                        results.push(Publication {
                            uri: client_uri.clone(),
                            version: Some(open.version),
                            diagnostics: Vec::new(),
                        });
                    }
                    continue;
                }
                let traced = self
                    .published
                    .get(client_uri)
                    .is_some_and(|report| !report.dependencies.is_disjoint(&changed));
                if !initial && !affected.contains(&uri) && !traced {
                    continue;
                }
                let (issues, dependencies) =
                    project.inspect(&uri, &open.source, &overlays, self.engine_manifest.as_ref());
                let mut diagnostics = Vec::new();
                let mut fixes = Vec::new();
                self.generation += 1;
                for report in issues {
                    let mut diagnostic = convert_diagnostic(project, &uri, &open.source, &report);
                    let issue = report.diagnostic;
                    if self.capabilities.diagnostic_data
                        && issue.uri == uri.as_str()
                        && !issue.edits.is_empty()
                    {
                        diagnostic.data =
                            Some(json!([open.version, self.generation, diagnostics.len()]));
                        fixes.push((diagnostic.clone(), issue));
                    }
                    diagnostics.push(diagnostic);
                }
                self.published.insert(
                    client_uri.clone(),
                    Report {
                        dependencies,
                        fixes,
                    },
                );
                results.push(Publication {
                    uri: client_uri.clone(),
                    version: Some(open.version),
                    diagnostics,
                });
            }
        }
        results
    }

    pub(crate) fn document(&self, uri: &Uri) -> Option<(&Project, AssetUri, &Source)> {
        let open = self.open.get(uri);
        let raw = if let Some(open) = open {
            Cow::Borrowed(open.raw_path.as_path())
        } else {
            Cow::Owned(raw_file_path(uri)?)
        };
        let (root, path) = locate_file(
            &self.folders,
            &self.builtin_sources,
            &raw,
            open.map(|doc| doc.path.as_path()),
        )?;
        let project = self.projects.get(&root)?;
        let logical = project.files.logical(&path)?;
        let source = project.index.source(&logical)?;
        if open.is_some_and(|open| open.desynced || open.source.version() != source.version())
            || project
                .open_uri(&path)
                .and_then(|uri| self.open.get(uri))
                .is_some_and(|open| open.desynced)
        {
            return None;
        }
        Some((project, logical, source))
    }

    pub(crate) fn at(
        &self,
        params: &TextDocumentPositionParams,
    ) -> Option<(&Project, AssetUri, &Source, usize)> {
        let (project, uri, source) = self.document(&params.text_document.uri)?;
        let byte = offset(source, params.position)?;
        Some((project, uri, source, byte))
    }

    pub(crate) fn definitions(&self, params: &TextDocumentPositionParams) -> Vec<Location> {
        if raw_file_path(&params.text_document.uri).is_some_and(|path| is_rust_source(&path)) {
            return self.rust_definitions(params).unwrap_or_default();
        }
        let Some((project, uri, _, byte)) = self.at(params) else {
            return Vec::new();
        };
        let targets = project.index.definitions(&uri, byte);
        let mut locations: Vec<_> = targets
            .iter()
            .cloned()
            .filter_map(|target| lsp_location(project, target))
            .collect();
        if targets.is_empty() {
            return locations;
        }
        let files = &project.files;
        let root = &files.root;
        let bindings = read_index(root);
        if bindings.is_empty() {
            return locations;
        }
        for target in targets {
            let Some(index) = project.index.semantic(&target.uri) else {
                continue;
            };
            let mut matching = bindings
                .iter()
                .filter_map(|binding| {
                    let symbol = binding.fret_symbol(index)?;
                    (symbol.span.bytes == target.span).then_some((binding, symbol))
                })
                .peekable();
            if matching.peek().is_none() {
                continue;
            }
            let Some(path) = files.source_path(&target.uri) else {
                continue;
            };
            if self
                .binding_source(root, &path)
                .is_none_or(|(_, source)| source.version() != index.revision())
            {
                continue;
            }
            let generated = matching.filter_map(|(binding, symbol)| {
                if binding.fret_path(files)? != path {
                    return None;
                }
                let (uri, rust) = self.binding_source(root, &binding.rust_path(root)?)?;
                let span = binding.rust_span(index, symbol, &rust)?;
                Some(Location::new(uri, range(&rust, span)?))
            });
            for location in generated {
                if !locations.contains(&location) {
                    locations.push(location);
                }
            }
        }
        locations
    }

    fn rust_definitions(&self, params: &TextDocumentPositionParams) -> Option<Vec<Location>> {
        let requested = &params.text_document.uri;
        let raw = raw_file_path(requested)?;
        let open = self.open.get(requested);
        let (root, path) = locate_file(
            &self.folders,
            &self.builtin_sources,
            &raw,
            open.map(|doc| doc.path.as_path()),
        )?;
        let bindings = read_index(&root);
        if bindings.is_empty() {
            return None;
        }
        let (_, rust) = self.binding_source(&root, &path)?;
        if open.is_some_and(|doc| doc.desynced || doc.source.version() != rust.version()) {
            return None;
        }
        let byte = offset(&rust, params.position)?;
        let standalone;
        let files = if let Some(project) = self.projects.get(&root) {
            &project.files
        } else {
            standalone = Files::new(root.clone(), &root, self.builtin_sources.clone());
            &standalone
        };
        let mut locations = Vec::new();
        let authored = bindings.iter().filter_map(|binding| {
            if binding.rust_line != params.position.line as usize
                || binding.rust_path(&root)?.as_path() != path.as_ref()
            {
                return None;
            }
            let (uri, source) = self.binding_source(&root, &binding.fret_path(files)?)?;
            let index = DocumentIndex::new(source.uri(), source.text());
            let symbol = binding.fret_symbol(&index)?;
            let identifier = binding.rust_span(&index, symbol, &rust)?;
            if !(identifier.start..identifier.end).contains(&byte) {
                return None;
            }
            Some(Location::new(uri, range(&source, symbol.span.bytes)?))
        });
        for location in authored {
            if !locations.contains(&location) {
                locations.push(location);
            }
        }
        Some(locations)
    }

    fn binding_source(&self, root: &Path, path: &Path) -> Option<(Uri, Cow<'_, Source>)> {
        if !path.starts_with(root) {
            return None;
        }
        if let Some((uri, document)) = self
            .open
            .iter()
            .filter(|(_, doc)| {
                doc.path == path
                    && document_root(&self.folders, &self.builtin_sources, doc).is_some()
            })
            .max_by_key(|(_, doc)| doc.updated)
        {
            return (!document.desynced).then(|| (uri.clone(), Cow::Borrowed(&document.source)));
        }
        let uri = Uri::from_file_path(path)?;
        let source = Source::new(uri.as_str(), read_text(root, path)?);
        Some((uri, Cow::Owned(source)))
    }

    pub(crate) fn code_actions(&mut self, params: CodeActionParams) -> CodeActionResponse {
        if !self.capabilities.document_changes {
            return Vec::new();
        }
        if params.context.only.as_ref().is_some_and(|only| {
            !only.contains(&CodeActionKind::QUICKFIX) && !only.contains(&CodeActionKind::EMPTY)
        }) {
            return Vec::new();
        }
        let client_uri = &params.text_document.uri;
        let Some(open) = self.open.get(client_uri) else {
            return Vec::new();
        };
        let Some((project, entry, source)) = self.document(client_uri) else {
            return Vec::new();
        };
        if project.files.disk_path(&entry).is_none() {
            return Vec::new();
        }
        let root = project.files.root.clone();
        let source = source.clone();
        let Some(selected) = span(&source, params.range) else {
            return Vec::new();
        };
        let Some(report) = self.published.get(client_uri) else {
            return Vec::new();
        };
        if self.capabilities.rename_files
            && let Some(path) = project.mis_cased_input()
            && let Some(action) = case_rename(project, path, &params)
        {
            return vec![action.into()];
        }
        let fresh = params
            .context
            .diagnostics
            .iter()
            .any(|issue| issue.data.is_none())
            .then(|| {
                let overlays = open_overlays(self.open.iter().filter(|(_, doc)| {
                    document_root(&self.folders, &self.builtin_sources, doc).is_some()
                }));
                let project = self
                    .projects
                    .get_mut(&root)
                    .expect("active document project");
                let (issues, _) =
                    project.inspect(&entry, &source, &overlays, self.engine_manifest.as_ref());
                issues
                    .into_iter()
                    .filter_map(|fresh_issue| {
                        let issue = &fresh_issue.diagnostic;
                        if issue.uri != entry.as_str() || issue.edits.is_empty() {
                            return None;
                        }
                        let diagnostic = report
                            .fixes
                            .iter()
                            .find(|(_, cached)| cached == issue)
                            .map_or_else(
                                || convert_diagnostic(project, &entry, &source, &fresh_issue),
                                |(diagnostic, _)| diagnostic.clone(),
                            );
                        Some((diagnostic, fresh_issue.diagnostic))
                    })
                    .collect::<Vec<_>>()
            });
        fresh
            .as_deref()
            .unwrap_or(&report.fixes)
            .iter()
            .filter_map(|(diagnostic, issue)| {
                let matches = params.context.diagnostics.iter().any(|received| {
                    received.code == diagnostic.code
                        && received.range == diagnostic.range
                        && received
                            .source
                            .as_ref()
                            .is_none_or(|source| source == "fret")
                        && received
                            .data
                            .as_ref()
                            .is_none_or(|data| diagnostic.data.as_ref() == Some(data))
                });
                if !matches
                    || selected.start > issue.span.end
                    || issue.span.start > selected.end
                    || source.apply(issue.version.as_deref()?, &issue.edits).ok()? == source
                {
                    return None;
                }
                let edit = document_edit(
                    &source,
                    client_uri.clone(),
                    Some(open.version),
                    &issue.edits,
                )?;
                Some(
                    CodeAction {
                        title: issue.fix.clone()?,
                        kind: Some(CodeActionKind::QUICKFIX),
                        diagnostics: Some(vec![diagnostic.clone()]),
                        edit: Some(WorkspaceEdit {
                            document_changes: Some(DocumentChanges::Edits(vec![edit])),
                            ..WorkspaceEdit::default()
                        }),
                        is_preferred: Some(matches!(
                            issue.applicability,
                            None | Some(fret_tooling::Applicability::MachineApplicable)
                        )),
                        ..CodeAction::default()
                    }
                    .into(),
                )
            })
            .collect()
    }

    pub(crate) fn prepare(&self, params: &TextDocumentPositionParams) -> Option<Range> {
        let (project, uri, source, byte) = self.at(params)?;
        if let Some((target, span)) = project.index.import_at(&uri, byte) {
            self.validate_file_rename(project, target).ok()?;
            for (importer, _) in project.index.import_sites(target) {
                let (path, _, source) = writable(project, importer).ok()?;
                self.validated_version(project, importer, &path, source)
                    .ok()?;
            }
            return range(source, span);
        }
        let (name, prepared) = project.index.site(&uri, byte)?;
        self.rename_plan(project, &uri, byte, name).ok()?;
        for target in project.index.rename_documents(&uri, byte) {
            let (path, _, snapshot) = writable(project, &target).ok()?;
            self.validated_version(project, &target, &path, snapshot)
                .ok()?;
        }
        range(source, prepared)
    }

    pub(crate) fn rename(
        &self,
        params: &TextDocumentPositionParams,
        name: &str,
    ) -> Result<WorkspaceEdit> {
        if self
            .open
            .get(&params.text_document.uri)
            .is_some_and(|open| open.desynced)
        {
            return Err(Error::content_modified());
        }
        let (project, uri, _, byte) = self
            .at(params)
            .ok_or_else(|| Error::invalid_params("invalid document or position"))?;
        if let Some((target, _)) = project.index.import_at(&uri, byte) {
            return self.rename_file(project, target, name);
        }
        let plan = self.rename_plan(project, &uri, byte, name)?;
        let mut edits = Vec::new();
        for document in plan {
            let target = project
                .files
                .package_roots()
                .resolve(&document.document)
                .map_err(|_| Error::content_modified())?;
            let (path, target_uri, source) = writable(project, &target)?;
            if source.version() != document.revision {
                return Err(Error::content_modified());
            }
            let version = self.validated_version(project, &target, &path, source)?;
            edits.push(
                document_edit(source, target_uri, version, &document.edits)
                    .ok_or_else(Error::content_modified)?,
            );
        }
        let changes = if self.capabilities.document_changes {
            DocumentChanges::Edits(edits)
        } else {
            let mut changes = HashMap::<_, Vec<_>>::new();
            for edit in edits {
                changes.entry(edit.text_document.uri).or_default().extend(
                    edit.edits.into_iter().filter_map(|edit| match edit {
                        OneOf::Left(text) => Some(text),
                        OneOf::Right(_) => None,
                    }),
                );
            }
            return Ok(WorkspaceEdit {
                changes: Some(changes),
                ..WorkspaceEdit::default()
            });
        };
        Ok(WorkspaceEdit {
            document_changes: Some(changes),
            ..WorkspaceEdit::default()
        })
    }

    fn validate_file_rename(&self, project: &Project, target: &AssetUri) -> Result<PathBuf> {
        if !self.capabilities.rename_files || target.package_id().is_some() {
            return Err(Error::invalid_params(
                "file rename is unavailable for this source",
            ));
        }
        let (path, _, source) = writable(project, target)?;
        self.validated_version(project, target, &path, source)?;
        if !path.is_file() || project.files.disk_path(target).as_ref() != Some(&path) {
            return Err(Error::invalid_params(
                "rename requires a regular workspace file",
            ));
        }
        let parent = path.parent().ok_or_else(Error::content_modified)?;
        let manifest_path = project_manifest(parent, Some(&project.files.root))
            .map_err(|error| Error::invalid_params(error.message))?;
        if let Some(manifest_path) = manifest_path {
            let base = manifest_path.parent().ok_or_else(Error::content_modified)?;
            let text = read_text(base, &manifest_path).ok_or_else(Error::content_modified)?;
            if self.open.values().any(|open| {
                open.path == manifest_path && (open.desynced || open.source.text() != text)
            }) {
                return Err(Error::content_modified());
            }
            let manifest =
                fret_tooling::project::read_manifest(&text).map_err(Error::invalid_params)?;
            if manifest
                .entry
                .iter()
                .chain(manifest.exports.values())
                .any(|relative| canonical_path(&base.join(relative)).as_ref() == Some(&path))
            {
                return Err(Error::invalid_params(
                    "rename requires updating the package entry or exports in fret.toml",
                ));
            }
        }
        Ok(path)
    }

    fn rename_file(
        &self,
        project: &Project,
        target: &AssetUri,
        name: &str,
    ) -> Result<WorkspaceEdit> {
        let path = self.validate_file_rename(project, target)?;
        if name.contains(['/', '\\']) || !is_source(Path::new(name)) || AssetUri::new(name).is_err()
        {
            return Err(Error::invalid_params("expected a portable .fret filename"));
        }
        let destination = path.with_file_name(name);
        if destination.symlink_metadata().is_ok()
            || self.open.values().any(|open| open.path == destination)
        {
            return Err(Error::invalid_params("rename destination already exists"));
        }
        let edits = project.index.import_sites(target).try_fold(
            BTreeMap::<_, Vec<_>>::new(),
            |mut edits, (uri, span)| {
                let source = project
                    .index
                    .source(uri)
                    .ok_or_else(Error::content_modified)?;
                let index = project
                    .index
                    .semantic(uri)
                    .ok_or_else(Error::content_modified)?;
                let import = index
                    .imports()
                    .iter()
                    .find(|import| import.span.bytes == span)
                    .ok_or_else(Error::content_modified)?;
                let prefix = import
                    .path
                    .rsplit_once('/')
                    .map_or(String::new(), |(dir, _)| format!("{dir}/"));
                let authored = &source.text()[span.start..span.end];
                let delimiter = authored.find('"').ok_or_else(Error::content_modified)?;
                let end = authored
                    .rfind('"')
                    .filter(|end| *end > delimiter)
                    .ok_or_else(Error::content_modified)?;
                let replacement = format!("{prefix}{name}");
                let replacement = if authored.starts_with('r') {
                    if replacement.contains(&authored[end..]) {
                        return Err(Error::invalid_params(
                            "filename conflicts with raw string delimiter",
                        ));
                    }
                    replacement
                } else {
                    serde_json::to_string(&replacement)
                        .map_err(|_| Error::internal_error())?
                        .trim_matches('"')
                        .to_owned()
                };
                edits.entry(uri).or_default().push(TextEdit {
                    start: span.start + delimiter + 1,
                    end: span.start + end,
                    replacement,
                });
                Ok(edits)
            },
        )?;
        let mut operations = Vec::new();
        for (target, edits) in edits {
            let (path, uri, source) = writable(project, target)?;
            let version = self.validated_version(project, target, &path, source)?;
            operations.push(DocumentChangeOperation::Edit(
                document_edit(source, uri, version, &edits).ok_or_else(Error::content_modified)?,
            ));
        }
        operations.push(DocumentChangeOperation::Op(ResourceOp::Rename(
            RenameFile {
                old_uri: Uri::from_file_path(path).ok_or_else(Error::content_modified)?,
                new_uri: Uri::from_file_path(destination).ok_or_else(Error::content_modified)?,
                options: None,
                annotation_id: None,
            },
        )));
        Ok(WorkspaceEdit {
            document_changes: Some(DocumentChanges::Operations(operations)),
            ..WorkspaceEdit::default()
        })
    }

    fn rename_plan(
        &self,
        project: &Project,
        uri: &AssetUri,
        byte: usize,
        name: &str,
    ) -> Result<Vec<RenameDocument>> {
        let index = project
            .index
            .semantic(uri)
            .ok_or_else(Error::content_modified)?;
        let position = index.position(byte).ok_or_else(Error::content_modified)?;
        let (scopes, projections): (Vec<_>, Vec<_>) = project
            .index
            .projections()
            .map(|(uri, projection)| (project.index.scope(uri, project.catalog()), projection))
            .unzip();
        plan_rename_with_catalog(
            &projections,
            project.catalog(),
            &scopes,
            index.uri(),
            index.revision(),
            position,
            name,
        )
        .map_err(|error| match error {
            RenameError::Stale(_) => Error::content_modified(),
            _ => Error::invalid_params(error.to_string()),
        })
    }

    fn validated_version(
        &self,
        project: &Project,
        uri: &AssetUri,
        path: &Path,
        source: &Source,
    ) -> Result<Option<i32>> {
        if let Some(open) = project.open_uri(path).and_then(|uri| self.open.get(uri)) {
            if !open.desynced && open.source.version() == source.version() {
                return Ok(Some(open.version));
            }
        } else if let Ok(bytes) = project.files.read_source(uri)
            && bytes == source.text().as_bytes()
        {
            return Ok(None);
        }
        Err(Error::content_modified())
    }
}

fn case_rename(project: &Project, path: &Path, params: &CodeActionParams) -> Option<CodeAction> {
    let diagnostic = params.context.diagnostics.iter().find(|diagnostic| {
        diagnostic.code == Some(NumberOrString::String("E601".into()))
            && diagnostic.range.start <= params.range.end
            && diagnostic.range.end >= params.range.start
    })?;
    let name = path.file_name()?.to_str()?;
    let exact = ["fret.toml", "fret.lock"]
        .into_iter()
        .find(|exact| name != *exact && name.eq_ignore_ascii_case(exact))?;
    let parent = path.parent()?;
    if !path.starts_with(&project.files.root) || !path.symlink_metadata().ok()?.is_file() {
        return None;
    }
    let names = std::fs::read_dir(parent)
        .ok()?
        .filter_map(|entry| entry.ok().map(|entry| entry.file_name()))
        .collect::<BTreeSet<_>>();
    if !names.contains(path.file_name()?) || names.contains(std::ffi::OsStr::new(exact)) {
        return None;
    }
    let temp = (0..128)
        .map(|index| parent.join(format!(".fret-case-rename-{index}")))
        .find(|path| {
            path.symlink_metadata()
                .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
        })?;
    let rename = |old: &Path, new: &Path| {
        Some(DocumentChangeOperation::Op(ResourceOp::Rename(
            RenameFile {
                old_uri: Uri::from_file_path(old)?,
                new_uri: Uri::from_file_path(new)?,
                options: None,
                annotation_id: None,
            },
        )))
    };
    Some(CodeAction {
        title: format!("Rename {name} to {exact}"),
        kind: Some(CodeActionKind::QUICKFIX),
        diagnostics: Some(vec![diagnostic.clone()]),
        edit: Some(WorkspaceEdit {
            document_changes: Some(DocumentChanges::Operations(vec![
                rename(path, &temp)?,
                rename(&temp, &parent.join(exact))?,
            ])),
            ..WorkspaceEdit::default()
        }),
        is_preferred: Some(true),
        ..CodeAction::default()
    })
}

fn workspace_folder(uri: &Uri) -> Option<(PathBuf, PathBuf)> {
    let raw = raw_file_path(uri)?;
    let root = dunce::canonicalize(&raw).ok()?;
    root.is_dir().then_some((raw, root))
}

fn document_root(
    folders: &BTreeMap<PathBuf, PathBuf>,
    builtin: &BuiltinSources,
    doc: &OpenDocument,
) -> Option<PathBuf> {
    locate_file(folders, builtin, &doc.raw_path, Some(&doc.path)).map(|(root, _)| root)
}

fn open_overlays<'a>(docs: impl IntoIterator<Item = (&'a Uri, &'a OpenDocument)>) -> Overlays<'a> {
    let mut overlays = Overlays::new();
    for (uri, doc) in docs {
        if !is_source(&doc.raw_path) {
            continue;
        }
        // Versions are scoped to the client URI. Use the most recently synchronized buffer
        // if the editor has more than one URI open for the same file.
        let slot = overlays.entry(doc.path.as_path()).or_insert((uri, doc));
        if slot.1.updated < doc.updated {
            *slot = (uri, doc);
        }
    }
    overlays
}

fn writable<'a>(project: &'a Project, target: &AssetUri) -> Result<(PathBuf, Uri, &'a Source)> {
    let path = project
        .writable_path(target)
        .ok_or_else(|| Error::invalid_params("rename would edit a read-only source"))?;
    let uri = project.uri(target).ok_or_else(Error::content_modified)?;
    let source = project
        .index
        .source(target)
        .ok_or_else(Error::content_modified)?;
    Ok((path, uri, source))
}

pub(crate) fn lsp_location(project: &Project, location: SymbolLocation) -> Option<Location> {
    let source = project.index.source(&location.uri)?;
    Some(Location::new(
        project.uri(&location.uri)?,
        range(source, location.span)?,
    ))
}

fn versioned_lsp_location(
    project: &Project,
    uri: &str,
    span: ByteSpan,
    version: &str,
) -> Option<Location> {
    let uri = project.files.package_roots().resolve(uri).ok()?;
    let source = project.index.source(&uri)?;
    if source.version() != version {
        return None;
    }
    Some(Location::new(project.uri(&uri)?, range(source, span)?))
}

fn convert_diagnostic(
    project: &Project,
    uri: &AssetUri,
    source: &Source,
    report: &ProjectIssue,
) -> Diagnostic {
    let issue = &report.diagnostic;
    let local = issue.uri == uri.as_str();
    let foreign = (!local)
        .then(|| project.files.package_roots().resolve(&issue.uri).ok())
        .flatten();
    let primary = foreign.as_ref().and_then(|uri| {
        let location =
            versioned_lsp_location(project, uri.as_str(), issue.span, issue.version.as_deref()?)?;
        Some(DiagnosticRelatedInformation {
            location,
            message: issue.message.clone(),
        })
    });
    let related_information: Vec<_> = primary
        .into_iter()
        .chain(issue.related_spans.iter().filter_map(|related| {
            let location = versioned_lsp_location(
                project,
                &related.uri,
                related.span,
                issue.related_span_version(related)?,
            )?;
            Some(DiagnosticRelatedInformation {
                location,
                message: related.message.clone(),
            })
        }))
        .chain(report.related.iter().filter_map(|related| {
            let location = versioned_lsp_location(
                project,
                &related.uri,
                related.span.bytes,
                &related.revision,
            )?;
            Some(DiagnosticRelatedInformation {
                location,
                message: "Related source".into(),
            })
        }))
        .collect();
    let span = if let Some(foreign) = &foreign {
        project.index.import_span(uri, foreign).unwrap_or_default()
    } else {
        issue.span
    };
    let range = range(source, span)
        .or_else(|| {
            range(
                source,
                ByteSpan {
                    start: span.start,
                    end: span.start,
                },
            )
        })
        .unwrap_or_default();
    let mut message = if foreign.is_some() {
        format!("{}: {}", issue.uri, issue.message)
    } else {
        issue.message.clone()
    };
    if let Some(help) = issue.help() {
        message.push_str(&format!("\nhelp: {help}"));
    } else if let Some(fix) = &issue.fix {
        message.push_str(&format!("\nFix: {fix}"));
    }
    Diagnostic {
        range,
        severity: Some(match issue.severity {
            Severity::Error => DiagnosticSeverity::ERROR,
            Severity::Warning => DiagnosticSeverity::WARNING,
        }),
        code: Some(NumberOrString::String(issue.code.to_owned())),
        tags: (local && !issue.tags.is_empty()).then(|| {
            issue
                .tags
                .iter()
                .map(|tag| match tag {
                    IssueTag::Deprecated => tower_lsp_server::ls_types::DiagnosticTag::DEPRECATED,
                })
                .collect()
        }),
        source: Some("fret".to_owned()),
        message,
        related_information: (!related_information.is_empty()).then_some(related_information),
        ..Diagnostic::default()
    }
}
