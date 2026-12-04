use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet, HashMap},
    path::{Path, PathBuf},
    sync::Arc,
};

use fret_data::{
    asset::{AssetProvider, AssetUri},
    patch::CustomTagSpec,
};
use fret_tooling::{
    ByteSpan, Diagnostic as Issue, ProjectSchema, Severity, Source, apply_fixes,
    semantic::Location as SymbolLocation, standard_tags,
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
    files::{BuiltinSources, canonical_path, is_source, lock_path, raw_file_path},
    positions::{apply_changes, document_edit, offset, range, span},
    project::{Overlays, Project, locate_file},
};

#[derive(Debug)]
pub(crate) struct OpenDocument {
    raw_path: PathBuf,
    path: PathBuf,
    version: i32,
    pub(crate) source: Source,
    desynced: bool,
    updated: u64,
}

#[derive(Debug)]
pub(crate) struct Workspace {
    folders: BTreeMap<PathBuf, PathBuf>,
    projects: BTreeMap<PathBuf, Project>,
    open: BTreeMap<Uri, OpenDocument>,
    published: BTreeMap<Uri, Report>,
    builtin_sources: Arc<BuiltinSources>,
    pub(crate) tags: Vec<CustomTagSpec>,
    pub(crate) schema: ProjectSchema,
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
    pub(crate) fn new() -> Self {
        let tags = standard_tags();
        let schema = ProjectSchema::new(&tags);
        Self {
            folders: BTreeMap::new(),
            projects: BTreeMap::new(),
            open: BTreeMap::new(),
            published: BTreeMap::new(),
            builtin_sources: Arc::default(),
            tags,
            schema,
            generation: 0,
            capabilities: EditCapabilities::default(),
        }
    }

    pub(crate) fn configure(&mut self, folders: Vec<Uri>, capabilities: EditCapabilities) {
        self.folders = folders.iter().filter_map(workspace_folder).collect();
        self.capabilities = capabilities;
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
        let Some(raw_path) = raw_file_path(&document.uri).filter(|path| is_source(path)) else {
            return Vec::new();
        };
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
        self.refresh(BTreeSet::from([path]), false)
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
            return Vec::new();
        };
        open.source = candidate;
        open.desynced = false;
        self.generation += 1;
        open.updated = self.generation;
        let path = open.path.clone();
        self.refresh(BTreeSet::from([path]), false)
    }

    pub(crate) fn close(&mut self, uri: Uri) -> Vec<Publication> {
        let Some(open) = self.open.remove(&uri) else {
            return Vec::new();
        };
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
        let dirty: BTreeSet<_> = uris
            .iter()
            .filter_map(raw_file_path)
            .filter(|path| is_source(path) || lock_path(path))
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
            .collect();
        if dirty.is_empty() {
            return Vec::new();
        }
        let reset = dirty.iter().any(|path| lock_path(path));
        self.refresh(dirty, reset)
    }

    fn refresh(&mut self, dirty: BTreeSet<PathBuf>, reset: bool) -> Vec<Publication> {
        if reset {
            self.projects.clear();
        }
        let mut active = BTreeMap::<PathBuf, Vec<_>>::new();
        let mut results = Vec::new();
        for (uri, document) in &self.open {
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
            let project = self
                .projects
                .entry(root.clone())
                .or_insert_with(|| Project::new(root, self.builtin_sources.clone()));
            let (affected, changed) = project.refresh(&overlays, &dirty, initial);
            for (client_uri, open) in docs {
                let Some(uri) = project.files.logical(&open.path).filter(|_| !open.desynced) else {
                    continue;
                };
                let traced = self
                    .published
                    .get(client_uri)
                    .is_some_and(|report| !report.dependencies.is_disjoint(&changed));
                if !initial && !affected.contains(&uri) && !traced {
                    continue;
                }
                let (issues, dependencies) =
                    project.inspect(&uri, &open.source, &overlays, &self.tags);
                let mut diagnostics = Vec::new();
                let mut fixes = Vec::new();
                self.generation += 1;
                for issue in issues {
                    let mut diagnostic = convert_diagnostic(project, &uri, &open.source, &issue);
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
                let (issues, _) = project.inspect(&entry, &source, &overlays, &self.tags);
                issues
                    .into_iter()
                    .filter_map(|issue| {
                        if issue.uri != entry.as_str() || issue.edits.is_empty() {
                            return None;
                        }
                        let diagnostic = report
                            .fixes
                            .iter()
                            .find(|(_, cached)| *cached == issue)
                            .map_or_else(
                                || convert_diagnostic(project, &entry, &source, &issue),
                                |(diagnostic, _)| diagnostic.clone(),
                            );
                        Some((diagnostic, issue))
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
                    || apply_fixes(&source, std::slice::from_ref(issue)).ok()? == source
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
                        is_preferred: Some(true),
                        ..CodeAction::default()
                    }
                    .into(),
                )
            })
            .collect()
    }

    pub(crate) fn prepare(&self, params: &TextDocumentPositionParams) -> Option<Range> {
        let (project, uri, source, byte) = self.at(params)?;
        let prepared = project.index.prepare_rename(&uri, byte)?;
        let refs = project.index.references(&uri, byte, true);
        let targets: BTreeSet<_> = refs.iter().map(|location| &location.uri).collect();
        for target in targets {
            let (path, _, snapshot) = writable(project, target).ok()?;
            self.validated_version(project, target, &path, snapshot)
                .ok()?;
        }
        if !self.capabilities.rename_files
            && refs
                .iter()
                .any(|location| location.span == ByteSpan::default())
        {
            return None;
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
        let plan = project
            .index
            .rename(&uri, byte, name)
            .map_err(|error| Error::invalid_params(error.to_string()))?;
        let mut edits = Vec::new();
        for (target, edits_for_file) in plan.edits {
            let (path, target_uri, source) = writable(project, &target)?;
            let version = self.validated_version(project, &target, &path, source)?;
            edits.push(
                document_edit(source, target_uri, version, &edits_for_file)
                    .ok_or_else(Error::content_modified)?,
            );
        }
        let changes = if let Some((from, to)) = plan.moved_file {
            if !self.capabilities.rename_files {
                return Err(Error::invalid_params(
                    "this client does not support file renames",
                ));
            }
            let (path, _, source) = writable(project, &from)?;
            self.validated_version(project, &from, &path, source)?;
            let destination = project
                .files
                .disk_path(&to)
                .ok_or_else(|| Error::invalid_params("invalid rename destination"))?;
            if !path.is_file()
                || project.files.disk_path(&from).as_ref() != Some(&path)
                || destination.symlink_metadata().is_ok()
                || self.open.values().any(|open| open.path == destination)
                || from.package_id().is_some()
            {
                return Err(Error::invalid_params(
                    "cannot move this source to the requested filename",
                ));
            }
            let old_uri = Uri::from_file_path(path).ok_or_else(Error::content_modified)?;
            let new_uri = Uri::from_file_path(destination)
                .ok_or_else(|| Error::invalid_params("invalid rename destination"))?;
            let mut operations: Vec<_> = edits
                .into_iter()
                .map(DocumentChangeOperation::Edit)
                .collect();
            operations.push(DocumentChangeOperation::Op(ResourceOp::Rename(
                RenameFile {
                    old_uri,
                    new_uri,
                    options: None,
                    annotation_id: None,
                },
            )));
            DocumentChanges::Operations(operations)
        } else if self.capabilities.document_changes {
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

fn convert_diagnostic(
    project: &Project,
    uri: &AssetUri,
    source: &Source,
    issue: &Issue,
) -> Diagnostic {
    let foreign = (issue.uri != uri.as_str())
        .then(|| project.files.package_roots().resolve(&issue.uri).ok())
        .flatten();
    let related_information = foreign.as_ref().and_then(|uri| {
        let location = lsp_location(
            project,
            SymbolLocation {
                uri: uri.clone(),
                span: issue.span,
            },
        )?;
        Some(vec![DiagnosticRelatedInformation {
            location,
            message: issue.message.clone(),
        }])
    });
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
    if let Some(fix) = &issue.fix {
        message.push_str(&format!("\nFix: {fix}"));
    }
    Diagnostic {
        range,
        severity: Some(match issue.severity {
            Severity::Error => DiagnosticSeverity::ERROR,
            Severity::Warning => DiagnosticSeverity::WARNING,
        }),
        code: Some(NumberOrString::String(issue.code.to_owned())),
        source: Some("fret".to_owned()),
        message,
        related_information,
        ..Diagnostic::default()
    }
}
