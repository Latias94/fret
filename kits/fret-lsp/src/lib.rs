#![doc = include_str!("../README.md")]
#![forbid(unsafe_code)]

mod files;
mod positions;
mod project;
mod workspace;

use std::{
    process::ExitCode,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

use fret_tooling::{ByteSpan, format_source, semantic::CompletionKind};
use tokio::io::{AsyncRead, AsyncWrite};
use tower_lsp_server::{
    Client, LanguageServer, LspService, Server,
    jsonrpc::{Error, Result},
    ls_types::*,
};

use crate::{
    positions::range,
    workspace::{EditCapabilities, Publication, Workspace, lsp_location},
};

/// Serves the Fret language protocol over a pair of `Content-Length` framed streams.
/// Returns the process status based on whether the client completed shutdown.
pub async fn serve(input: impl AsyncRead + Unpin, output: impl AsyncWrite) -> ExitCode {
    let shutdown = Arc::new(AtomicBool::new(false));
    let (service, socket) = LspService::new(|client| Backend::new(client, shutdown.clone()));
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
    shutdown: Arc<AtomicBool>,
}

impl Backend {
    fn new(client: Client, shutdown: Arc<AtomicBool>) -> Self {
        Self {
            client,
            workspace: Arc::new(Mutex::new(Workspace::new())),
            watch_files: false.into(),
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
        self.work(move |workspace| workspace.configure(folders, edit_capabilities))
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
                    trigger_characters: Some(["=", "$", "{", ":", "."].map(str::to_owned).into()),
                    ..CompletionOptions::default()
                }),
                hover_provider: Some(HoverProviderCapability::Simple(true)),
                definition_provider: Some(OneOf::Left(true)),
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
            tokio::spawn(async move {
                let watchers = ["**/*.fret".to_owned()]
                    .into_iter()
                    .chain(files::LOCKS.map(|lock| format!("**/{lock}")))
                    .map(|pattern| FileSystemWatcher {
                        glob_pattern: pattern.into(),
                        kind: None,
                    })
                    .collect();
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
            let items = project
                .index
                .completions(&uri, byte, &workspace.tags)
                .into_iter()
                .filter_map(|item| {
                    let range = range(source, item.replace)?;
                    if range.start.line != range.end.line
                        || position.position < range.start
                        || position.position > range.end
                    {
                        return None;
                    }
                    let kind = match item.kind {
                        CompletionKind::Tag => CompletionItemKind::KEYWORD,
                        CompletionKind::Property => CompletionItemKind::PROPERTY,
                        CompletionKind::Value => CompletionItemKind::VALUE,
                        CompletionKind::Template => CompletionItemKind::CLASS,
                        CompletionKind::Variable => CompletionItemKind::VARIABLE,
                        CompletionKind::Slot => CompletionItemKind::FIELD,
                    };
                    Some(CompletionItem {
                        label: item.label.clone(),
                        kind: Some(kind),
                        text_edit: Some(CompletionTextEdit::Edit(TextEdit {
                            range,
                            new_text: item.label,
                        })),
                        ..CompletionItem::default()
                    })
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
            let hover = project
                .index
                .hover(&uri, byte, &workspace.schema, &workspace.tags)?;
            Some(Hover {
                contents: HoverContents::Markup(MarkupContent {
                    kind: MarkupKind::PlainText,
                    value: hover.text,
                }),
                range: range(source, hover.span),
            })
        })
        .await
    }

    async fn goto_definition(
        &self,
        params: GotoDefinitionParams,
    ) -> Result<Option<GotoDefinitionResponse>> {
        self.work(move |workspace| {
            let (project, uri, _, byte) = workspace.at(&params.text_document_position_params)?;
            let locations: Vec<_> = project
                .index
                .definitions(&uri, byte)
                .into_iter()
                .filter_map(|location| lsp_location(project, location))
                .collect();
            (!locations.is_empty()).then_some(GotoDefinitionResponse::Array(locations))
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
            let formatted = format_source(source.text()).ok()?;
            if formatted == source.text() {
                return Some(Vec::new());
            }
            Some(vec![TextEdit {
                range: range(
                    source,
                    ByteSpan {
                        start: 0,
                        end: source.text().len(),
                    },
                )?,
                new_text: formatted,
            }])
        })
        .await
    }
}
