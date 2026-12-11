#![doc = include_str!("../README.md")]
#![forbid(unsafe_code)]

mod actions;
mod assist;
mod bindings;
mod files;
mod index;
mod inlay;
mod positions;
mod project;
mod syntax;
mod workspace;

use std::{
    path::PathBuf,
    process::ExitCode,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

use fret_tooling::{
    ByteSpan,
    catalog::CONTROL_CATALOG_SUFFIX,
    format::format_edits,
    project::MANIFEST_FILENAME,
    registry_lock::FRET_LOCK_FILE,
    semantic::{CompletionKind, complete, hover_projection},
};
use tokio::io::{AsyncRead, AsyncWrite};
use tower_lsp_server::{
    Client, LanguageServer, LspService, Server,
    jsonrpc::{Error, Result},
    ls_types::*,
};

use crate::{
    assist::{Assist, Candidate, completion_kind},
    positions::{range, text_edit},
    workspace::{EditCapabilities, Publication, Workspace, lsp_location},
};

/// Serves the Fret language protocol over a pair of `Content-Length` framed streams.
/// Returns the process status based on whether the client completed shutdown.
pub async fn serve(input: impl AsyncRead + Unpin, output: impl AsyncWrite) -> ExitCode {
    serve_with_catalog(input, output, None).await
}

/// Serves the language protocol with a host-selected descriptor file for all opened projects.
pub async fn serve_with_catalog(
    input: impl AsyncRead + Unpin,
    output: impl AsyncWrite,
    catalog: Option<PathBuf>,
) -> ExitCode {
    let shutdown = Arc::new(AtomicBool::new(false));
    let (service, socket) =
        LspService::new(|client| Backend::new(client, shutdown.clone(), catalog));
    Server::new(input, output, socket)
        .concurrency_level(1)
        .serve(service)
        .await;
    if shutdown.load(Ordering::Relaxed) {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

#[derive(Debug)]
struct Backend {
    client: Client,
    workspace: Arc<Mutex<Workspace>>,
    watch_files: AtomicBool,
    catalog: Option<PathBuf>,
    shutdown: Arc<AtomicBool>,
}

impl Backend {
    fn new(client: Client, shutdown: Arc<AtomicBool>, catalog: Option<PathBuf>) -> Self {
        Self {
            client,
            workspace: Arc::new(Mutex::new(Workspace::new(catalog.clone()))),
            watch_files: false.into(),
            catalog,
            shutdown,
        }
    }

    async fn work<T: Send + 'static>(
        &self,
        run: impl FnOnce(&mut Workspace) -> T + Send + 'static,
    ) -> Result<T> {
        let workspace = self.workspace.clone();
        tokio::task::spawn_blocking(move || {
            let mut workspace = workspace.lock().map_err(|_| Error::internal_error())?;
            Ok(run(&mut workspace))
        })
        .await
        .map_err(|_| Error::internal_error())?
    }

    async fn update(&self, run: impl FnOnce(&mut Workspace) -> Vec<Publication> + Send + 'static) {
        if let Ok(results) = self.work(run).await {
            for publication in results {
                self.client
                    .publish_diagnostics(
                        publication.uri,
                        publication.diagnostics,
                        publication.version,
                    )
                    .await;
            }
        }
    }
}

impl LanguageServer for Backend {
    #[allow(deprecated)]
    async fn initialize(&self, params: InitializeParams) -> Result<InitializeResult> {
        let manifest = params
            .initialization_options
            .as_ref()
            .and_then(|options| options.get("engineSchemaManifest"))
            .map(|manifest| {
                fret_data::schema::EngineSchemaManifest::from_json(&manifest.to_string())
            })
            .transpose()
            .map_err(|error| Error::invalid_params(error.to_string()))?;
        let workspace = params.capabilities.workspace.unwrap_or_default();
        self.watch_files.store(
            workspace
                .did_change_watched_files
                .and_then(|capability| capability.dynamic_registration)
                .unwrap_or(false),
            Ordering::Relaxed,
        );
        let edits = workspace.workspace_edit.unwrap_or_default();
        let text = params.capabilities.text_document.unwrap_or_default();
        let diagnostic_data = text
            .publish_diagnostics
            .and_then(|capability| capability.data_support)
            .or_else(|| {
                text.diagnostic
                    .and_then(|capability| capability.data_support)
            })
            .unwrap_or(false);
        let document_changes = edits.document_changes.unwrap_or(false);
        let edit_capabilities = EditCapabilities {
            diagnostic_data,
            document_changes,
            rename_files: document_changes
                && edits
                    .resource_operations
                    .is_some_and(|operations| operations.contains(&ResourceOperationKind::Rename)),
        };
        let folders = params.workspace_folders.map_or_else(
            || {
                params
                    .root_uri
                    .or_else(|| params.root_path.and_then(Uri::from_file_path))
                    .into_iter()
                    .collect()
            },
            |folders| folders.into_iter().map(|folder| folder.uri).collect(),
        );
        self.work(move |workspace| workspace.configure(folders, edit_capabilities, manifest))
            .await?;
        Ok(InitializeResult {
            offset_encoding: None,
            server_info: Some(ServerInfo {
                name: "fret-lsp".to_owned(),
                version: Some(env!("CARGO_PKG_VERSION").to_owned()),
            }),
            capabilities: ServerCapabilities {
                position_encoding: Some(PositionEncodingKind::UTF16),
                text_document_sync: Some(TextDocumentSyncCapability::Options(
                    TextDocumentSyncOptions {
                        open_close: Some(true),
                        change: Some(TextDocumentSyncKind::INCREMENTAL),
                        save: Some(TextDocumentSyncSaveOptions::Supported(true)),
                        ..TextDocumentSyncOptions::default()
                    },
                )),
                workspace: Some(WorkspaceServerCapabilities {
                    workspace_folders: Some(WorkspaceFoldersServerCapabilities {
                        supported: Some(true),
                        change_notifications: Some(OneOf::Left(true)),
                    }),
                    file_operations: None,
                }),
                completion_provider: Some(CompletionOptions {
                    trigger_characters: Some(
                        ["@", "&", "(", ":", ".", "["].map(str::to_owned).into(),
                    ),
                    ..CompletionOptions::default()
                }),
                hover_provider: Some(HoverProviderCapability::Simple(true)),
                document_symbol_provider: Some(OneOf::Left(true)),
                definition_provider: Some(OneOf::Left(true)),
                inlay_hint_provider: Some(OneOf::Left(true)),
                references_provider: Some(OneOf::Left(true)),
                rename_provider: Some(OneOf::Right(RenameOptions {
                    prepare_provider: Some(true),
                    work_done_progress_options: WorkDoneProgressOptions::default(),
                })),
                code_action_provider: Some(
                    CodeActionOptions {
                        code_action_kinds: Some(vec![CodeActionKind::QUICKFIX]),
                        ..CodeActionOptions::default()
                    }
                    .into(),
                ),
                document_formatting_provider: Some(OneOf::Left(true)),
                ..ServerCapabilities::default()
            },
        })
    }

    async fn initialized(&self, _: InitializedParams) {
        if self.watch_files.load(Ordering::Relaxed) {
            let client = self.client.clone();
            let catalog = self.catalog.clone();
            tokio::spawn(async move {
                let mut watchers: Vec<_> = [
                    "**/*.fret".to_owned(),
                    format!("**/{FRET_LOCK_FILE}"),
                    "**/fret.lock".to_owned(),
                    format!("**/{MANIFEST_FILENAME}"),
                    format!("**/*{CONTROL_CATALOG_SUFFIX}"),
                ]
                .into_iter()
                .map(|pattern| FileSystemWatcher {
                    glob_pattern: pattern.into(),
                    kind: None,
                })
                .collect();
                if let Some(path) = catalog.and_then(|path| std::path::absolute(path).ok())
                    && let Some(parent) = path.parent().and_then(Uri::from_file_path)
                    && let Some(name) = path.file_name().and_then(|name| name.to_str())
                {
                    let pattern = name
                        .chars()
                        .map(|character| {
                            if "[]*?{}".contains(character) {
                                format!("[{character}]")
                            } else {
                                character.to_string()
                            }
                        })
                        .collect::<String>();
                    watchers.push(FileSystemWatcher {
                        glob_pattern: GlobPattern::Relative(RelativePattern {
                            base_uri: OneOf::Right(parent),
                            pattern,
                        }),
                        kind: None,
                    });
                }
                let registration = Registration {
                    id: "fret-workspace-sources".to_owned(),
                    method: "workspace/didChangeWatchedFiles".to_owned(),
                    register_options: serde_json::to_value(
                        DidChangeWatchedFilesRegistrationOptions { watchers },
                    )
                    .ok(),
                };
                let _ = client.register_capability(vec![registration]).await;
            });
        }
    }

    async fn shutdown(&self) -> Result<()> {
        self.shutdown.store(true, Ordering::Relaxed);
        Ok(())
    }

    async fn did_open(&self, params: DidOpenTextDocumentParams) {
        self.update(move |workspace| workspace.open(params.text_document))
            .await;
    }

    async fn did_change(&self, params: DidChangeTextDocumentParams) {
        self.update(move |workspace| {
            workspace.change(
                params.text_document.uri,
                params.text_document.version,
                params.content_changes,
            )
        })
        .await;
    }

    async fn did_save(&self, params: DidSaveTextDocumentParams) {
        self.update(move |workspace| workspace.disk_changed(vec![params.text_document.uri]))
            .await;
    }

    async fn did_close(&self, params: DidCloseTextDocumentParams) {
        self.update(move |workspace| workspace.close(params.text_document.uri))
            .await;
    }

    async fn did_change_watched_files(&self, params: DidChangeWatchedFilesParams) {
        self.update(move |workspace| {
            workspace.disk_changed(params.changes.into_iter().map(|event| event.uri).collect())
        })
        .await;
    }

    async fn did_change_workspace_folders(&self, params: DidChangeWorkspaceFoldersParams) {
        self.update(move |workspace| {
            workspace.folders(
                params
                    .event
                    .added
                    .into_iter()
                    .map(|folder| folder.uri)
                    .collect(),
                params
                    .event
                    .removed
                    .into_iter()
                    .map(|folder| folder.uri)
                    .collect(),
            )
        })
        .await;
    }

    async fn code_action(&self, params: CodeActionParams) -> Result<Option<CodeActionResponse>> {
        self.work(move |workspace| Some(workspace.code_actions(params)))
            .await
    }

    async fn completion(&self, params: CompletionParams) -> Result<Option<CompletionResponse>> {
        self.work(move |workspace| {
            let position = &params.text_document_position;
            let (project, uri, source, byte) = workspace.at(position)?;
            let index = project.index.semantic(&uri)?;
            let scope = project.index.scope(&uri, project.catalog());
            let assist = Assist {
                index: &project.index,
                uri: &uri,
                document: index,
                catalog: project.catalog(),
                scope: &scope,
                linked: project.linked(&uri),
            };
            let replace = completion_span(source.text(), byte);
            let (replace, mut candidates) = if let Some(context) = assist.completions(byte, replace)
            {
                context
            } else {
                let mut candidates =
                    complete(index, project.catalog(), &scope, index.position(byte)?)
                        .into_iter()
                        .filter(|item| !matches!(item.kind, CompletionKind::Symbol(_)))
                        .map(|item| {
                            let label = if item.kind == CompletionKind::Directive
                                && source.text()[replace.start..byte].starts_with('@')
                            {
                                format!("@{}", item.label)
                            } else {
                                item.label
                            };
                            Candidate::new(label, completion_kind(item.kind), item.detail)
                        })
                        .collect::<Vec<_>>();
                candidates.extend(assist.general_completions(byte, replace));
                (replace, candidates)
            };
            candidates.sort_by(|left, right| left.label.cmp(&right.label));
            candidates.dedup_by(|left, right| left.label == right.label);
            let range = range(source, replace)?;
            let prefix = &source.text()[replace.start..byte];
            let items = candidates
                .into_iter()
                .filter(|item| item.label.starts_with(prefix))
                .map(|item| CompletionItem {
                    label: item.label.clone(),
                    kind: Some(item.kind),
                    detail: Some(item.detail),
                    documentation: item.documentation.map(|value| {
                        Documentation::MarkupContent(MarkupContent {
                            kind: MarkupKind::Markdown,
                            value,
                        })
                    }),
                    tags: item.deprecated.then(|| vec![CompletionItemTag::DEPRECATED]),
                    text_edit: Some(CompletionTextEdit::Edit(TextEdit {
                        range,
                        new_text: format!("{}{}", item.label, item.suffix),
                    })),
                    ..CompletionItem::default()
                })
                .collect();
            Some(CompletionResponse::Array(items))
        })
        .await
    }

    async fn hover(&self, params: HoverParams) -> Result<Option<Hover>> {
        self.work(move |workspace| {
            let (project, uri, source, byte) =
                workspace.at(&params.text_document_position_params)?;
            let index = project.index.semantic(&uri)?;
            let projection = project.index.projection(&uri)?;
            let scope = project.index.scope(&uri, project.catalog());
            let assist = Assist {
                index: &project.index,
                uri: &uri,
                document: index,
                catalog: project.catalog(),
                scope: &scope,
                linked: project.linked(&uri),
            };
            let (span, contents) = if let Some(hover) = assist.hover(byte) {
                hover
            } else {
                let documents = project
                    .index
                    .dependencies(&uri)
                    .iter()
                    .filter_map(|uri| project.index.projection(uri))
                    .collect::<Vec<_>>();
                let hover = hover_projection(
                    &projection,
                    &documents,
                    project.catalog(),
                    &scope,
                    index.position(byte)?,
                )?;
                (hover.span.bytes, hover.contents)
            };
            Some(Hover {
                contents: HoverContents::Markup(MarkupContent {
                    kind: MarkupKind::Markdown,
                    value: contents,
                }),
                range: range(source, span),
            })
        })
        .await
    }

    async fn document_symbol(
        &self,
        params: DocumentSymbolParams,
    ) -> Result<Option<DocumentSymbolResponse>> {
        self.work(move |workspace| {
            let (project, uri, source) = workspace.document(&params.text_document.uri)?;
            let index = project.index.document(&uri)?;
            Some(DocumentSymbolResponse::Nested(syntax::outline(
                index, source,
            )))
        })
        .await
    }

    async fn goto_definition(
        &self,
        params: GotoDefinitionParams,
    ) -> Result<Option<GotoDefinitionResponse>> {
        self.work(move |workspace| {
            let locations = workspace.definitions(&params.text_document_position_params);
            (!locations.is_empty()).then_some(GotoDefinitionResponse::Array(locations))
        })
        .await
    }

    async fn inlay_hint(&self, params: InlayHintParams) -> Result<Option<Vec<InlayHint>>> {
        self.work(move |workspace| {
            let (project, uri, source) = workspace.document(&params.text_document.uri)?;
            let index = project.index.semantic(&uri)?;
            let visible = positions::span(source, params.range)?;
            Some(inlay::hints(index, source, visible))
        })
        .await
    }

    async fn references(&self, params: ReferenceParams) -> Result<Option<Vec<Location>>> {
        self.work(move |workspace| {
            let (project, uri, _, byte) = workspace.at(&params.text_document_position)?;
            Some(
                project
                    .index
                    .references(&uri, byte, params.context.include_declaration)
                    .into_iter()
                    .filter_map(|location| lsp_location(project, location))
                    .collect(),
            )
        })
        .await
    }

    async fn prepare_rename(
        &self,
        params: TextDocumentPositionParams,
    ) -> Result<Option<PrepareRenameResponse>> {
        self.work(move |workspace| workspace.prepare(&params).map(PrepareRenameResponse::Range))
            .await
    }

    async fn rename(&self, params: RenameParams) -> Result<Option<WorkspaceEdit>> {
        self.work(move |workspace| {
            workspace
                .rename(&params.text_document_position, &params.new_name)
                .map(Some)
        })
        .await?
    }

    async fn formatting(&self, params: DocumentFormattingParams) -> Result<Option<Vec<TextEdit>>> {
        self.work(move |workspace| {
            let (_, _, source) = workspace.document(&params.text_document.uri)?;
            format_edits(source.text())
                .ok()?
                .iter()
                .map(|edit| text_edit(source, edit))
                .collect()
        })
        .await
    }
}

fn completion_span(source: &str, byte: usize) -> ByteSpan {
    let name =
        |character: char| character.is_ascii_alphanumeric() || matches!(character, '_' | '-');
    let mut start = source[..byte].trim_end_matches(name).len();
    while let Some(qualified) = source[..start].strip_suffix("::") {
        start = qualified.trim_end_matches(name).len();
    }
    let start = if source[..start].ends_with('@') {
        start - 1
    } else {
        start
    };
    let mut end = source.len() - source[byte..].trim_start_matches(name).len();
    while let Some(qualified) = source[end..].strip_prefix("::") {
        end = source.len() - qualified.trim_start_matches(name).len();
    }
    ByteSpan { start, end }
}
