use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, DuplexStream};
use tower_lsp_server::ls_types::Uri;

mod wire;

pub fn uri(path: &std::path::Path) -> Uri {
    Uri::from_file_path(path).unwrap()
}

pub fn position(source: &str, byte: usize) -> Value {
    let before = &source[..byte];
    let line = before.bytes().filter(|&byte| byte == b'\n').count();
    let character = before.rsplit('\n').next().unwrap().encode_utf16().count();
    json!({"line": line, "character": character})
}

pub fn at(uri: &Uri, text: &str, byte: usize) -> Value {
    json!({"textDocument": {"uri": uri}, "position": position(text, byte)})
}

pub struct Session {
    io: BufReader<DuplexStream>,
    id: u64,
    pending: Vec<Value>,
    message_timeout: Duration,
}

impl Session {
    pub async fn new(root: &std::path::Path) -> Self {
        Self::with_capabilities(
            root,
            json!({
                "textDocument": {"publishDiagnostics": {"dataSupport": true}},
                "workspace": {"workspaceEdit": {
                    "documentChanges": true, "resourceOperations": ["rename"]
                }}
            }),
        )
        .await
    }

    pub async fn with_capabilities(root: &std::path::Path, capabilities: Value) -> Self {
        Self::with_options(root, capabilities, Value::Null).await
    }

    pub async fn with_options(root: &std::path::Path, capabilities: Value, options: Value) -> Self {
        Self::with_catalog(root, capabilities, options, None).await
    }

    pub async fn with_catalog(
        root: &std::path::Path,
        capabilities: Value,
        options: Value,
        catalog: Option<std::path::PathBuf>,
    ) -> Self {
        let (client, server) = tokio::io::duplex(32 * 1024);
        let (input, output) = tokio::io::split(server);
        tokio::spawn(fret_lsp::serve_with_catalog(input, output, catalog));
        let mut session = Self {
            io: BufReader::new(client),
            id: 0,
            pending: Vec::new(),
            message_timeout: Duration::from_secs(10),
        };
        let init = session
            .request(
                "initialize",
                json!({
                    "rootUri": Uri::from_file_path(root).unwrap(),
                    "capabilities": capabilities,
                    "initializationOptions": options
                }),
            )
            .await;
        assert_eq!(init["capabilities"]["positionEncoding"], "utf-16");
        session.notify("initialized", json!({})).await;
        session
    }

    pub fn with_message_timeout(mut self, timeout: Duration) -> Self {
        self.message_timeout = timeout;
        self
    }

    async fn send(&mut self, value: Value) {
        self.io.write_all(&wire::frame(&value)).await.unwrap();
    }

    async fn read(&mut self) -> Value {
        tokio::time::timeout(self.message_timeout, async {
            let mut len = None;
            loop {
                let mut header = String::new();
                assert_ne!(self.io.read_line(&mut header).await.unwrap(), 0);
                if header == "\r\n" {
                    break;
                }
                if let Some(value) = header.strip_prefix("Content-Length: ") {
                    len = Some(value.trim().parse::<usize>().unwrap());
                }
            }
            let mut body = vec![0; len.unwrap()];
            self.io.read_exact(&mut body).await.unwrap();
            serde_json::from_slice(&body).unwrap()
        })
        .await
        .expect("timed out waiting for an LSP message")
    }

    pub async fn notify(&mut self, method: &str, params: Value) {
        self.send(json!({"jsonrpc": "2.0", "method": method, "params": params}))
            .await;
    }

    pub async fn response(&mut self, method: &str, params: Value) -> Value {
        self.id += 1;
        let id = self.id;
        self.send(json!({"jsonrpc": "2.0", "method": method, "params": params, "id": id}))
            .await;
        loop {
            let message = self.read().await;
            if message["id"] == id {
                return message;
            }
            self.pending.push(message);
        }
    }

    pub async fn request(&mut self, method: &str, params: Value) -> Value {
        let response = self.response(method, params).await;
        assert!(response.get("error").is_none(), "{method}: {response}");
        response["result"].clone()
    }

    pub async fn accept_registration(&mut self) -> Value {
        let request = self.read().await;
        assert_eq!(request["method"], "client/registerCapability");
        self.send(json!({"jsonrpc": "2.0", "id": request["id"], "result": null}))
            .await;
        request["params"]["registrations"].clone()
    }

    pub async fn open(&mut self, uri: &Uri, version: i32, text: &str) {
        self.notify(
            "textDocument/didOpen",
            json!({"textDocument": {
                "uri": uri, "version": version, "languageId": "fret", "text": text
            }}),
        )
        .await;
    }

    pub async fn change(&mut self, uri: &Uri, version: i32, changes: Value) {
        self.notify(
            "textDocument/didChange",
            json!({
                "textDocument": {"uri": uri, "version": version}, "contentChanges": changes
            }),
        )
        .await;
    }

    pub async fn diagnostics(&mut self, uri: &Uri, version: Option<i32>) -> Vec<Value> {
        self.diagnostics_matching(uri, version, |_| true).await
    }

    pub async fn diagnostics_matching(
        &mut self,
        uri: &Uri,
        version: Option<i32>,
        accept: impl Fn(&[Value]) -> bool,
    ) -> Vec<Value> {
        let matches = |message: &Value| {
            let params = &message["params"];
            message["method"] == "textDocument/publishDiagnostics"
                && params["uri"] == uri.as_str()
                && params["version"] == json!(version)
        };
        loop {
            if let Some(index) = self.pending.iter().position(matches) {
                let diagnostics = self.pending.remove(index)["params"]["diagnostics"]
                    .as_array()
                    .unwrap()
                    .clone();
                if accept(&diagnostics) {
                    return diagnostics;
                }
                continue;
            }
            let message = self.read().await;
            self.pending.push(message);
        }
    }
}
