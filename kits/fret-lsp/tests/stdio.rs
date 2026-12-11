#![forbid(unsafe_code)]

#[path = "support/wire.rs"]
mod wire;

use std::{
    fs,
    io::{self, BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, ExitStatus, Stdio},
    sync::mpsc::{self, Receiver},
    thread,
    time::{Duration, Instant},
};

use serde_json::{Value, json};
use tower_lsp_server::ls_types::Uri;

const TIMEOUT: Duration = Duration::from_secs(10);

struct Process {
    child: Child,
    input: ChildStdin,
    output: Receiver<io::Result<Value>>,
}

impl Process {
    fn launch(directory: &Path) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_fret-lsp"))
            .current_dir(directory)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let input = child.stdin.take().unwrap();
        let mut output = BufReader::new(child.stdout.take().unwrap());
        let (sender, receiver) = mpsc::channel();
        thread::spawn(move || {
            loop {
                match read_frame(&mut output) {
                    Ok(Some(message)) => {
                        if sender.send(Ok(message)).is_err() {
                            break;
                        }
                    }
                    Ok(None) => break,
                    Err(error) => {
                        let _ = sender.send(Err(error));
                        break;
                    }
                }
            }
        });
        Self {
            child,
            input,
            output: receiver,
        }
    }

    fn send(&mut self, value: Value) {
        self.input.write_all(&wire::frame(&value)).unwrap();
    }

    fn expect(&self, predicate: impl Fn(&Value) -> bool) -> Value {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            let message = self
                .output
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .expect("expected a framed response from fret-lsp")
                .unwrap();
            if predicate(&message) {
                return message;
            }
        }
    }

    fn exit(&mut self) -> ExitStatus {
        self.send(json!({"jsonrpc": "2.0", "method": "exit"}));
        let deadline = Instant::now() + TIMEOUT;
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                return status;
            }
            assert!(
                Instant::now() < deadline,
                "fret-lsp did not exit with stdin still open"
            );
            thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn read_frame(input: &mut impl BufRead) -> io::Result<Option<Value>> {
    let mut header = String::new();
    if input.read_line(&mut header)? == 0 {
        return Ok(None);
    }
    let length = header
        .trim_end()
        .strip_prefix("Content-Length: ")
        .and_then(|length| length.parse::<usize>().ok())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, header.clone()))?;
    header.clear();
    input.read_line(&mut header)?;
    if header != "\r\n" {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid header separator",
        ));
    }
    let mut body = vec![0; length];
    input.read_exact(&mut body)?;
    Ok(Some(serde_json::from_slice(&body)?))
}

#[test]
fn binary_runs_the_editor_stdio_lifecycle_without_arguments() {
    let directory = tempfile::tempdir().unwrap();
    let root = Uri::from_file_path(directory.path()).unwrap();
    let uri = Uri::from_file_path(directory.path().join("entry.fret")).unwrap();
    let mut server = Process::launch(directory.path());
    server.send(json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
        "rootUri": root, "capabilities": {}, "workspaceFolders": [{"uri": root, "name": "fixture"}]
    }}));
    let init = server.expect(|message| message["id"] == 1);
    assert_eq!(init["result"]["serverInfo"]["name"], "fret-lsp");
    assert_eq!(init["result"]["capabilities"]["positionEncoding"], "utf-16");
    assert_eq!(init["result"]["capabilities"]["inlayHintProvider"], true);
    server.send(json!({"jsonrpc": "2.0", "method": "initialized", "params": {}}));
    server.send(
        json!({"jsonrpc": "2.0", "method": "textDocument/didOpen", "params": {"textDocument": {
            "uri": uri, "languageId": "fret", "version": 1, "text": "@fret(1)\nexport component  Main() {row(); }"
        }}}),
    );
    let diagnostics =
        server.expect(|message| message["method"] == "textDocument/publishDiagnostics");
    assert_eq!(
        diagnostics["params"],
        json!({"uri": uri, "version": 1, "diagnostics": []})
    );
    server.send(
        json!({"jsonrpc": "2.0", "id": 2, "method": "textDocument/hover", "params": {
            "textDocument": {"uri": uri}, "position": {"line": 1, "character": 27}
        }}),
    );
    assert!(
        server.expect(|message| message["id"] == 2)["result"]["contents"]["value"]
            .as_str()
            .unwrap()
            .contains("row")
    );
    server.send(
        json!({"jsonrpc": "2.0", "id": 3, "method": "textDocument/formatting", "params": {
            "textDocument": {"uri": uri}, "options": {"tabSize": 4, "insertSpaces": true}
        }}),
    );
    let formatted = server.expect(|message| message["id"] == 3);
    assert!(formatted["result"][0]["newText"].as_str().is_some());
    assert_eq!(formatted["result"][0]["range"]["start"]["line"], 1);
    server.send(json!({"jsonrpc": "2.0", "id": 4, "method": "shutdown"}));
    let shutdown = server.expect(|message| message["id"] == 4);
    assert_eq!(shutdown.get("result"), Some(&Value::Null));
    assert_eq!(server.exit().code(), Some(0));
}

#[test]
fn binary_exits_with_failure_without_shutdown() {
    let directory = tempfile::tempdir().unwrap();
    let mut server = Process::launch(directory.path());
    server.send(
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "capabilities": {}
        }}),
    );
    assert!(server.expect(|message| message["id"] == 1)["result"].is_object());
    server.send(json!({"jsonrpc": "2.0", "method": "initialized", "params": {}}));
    assert_eq!(server.exit().code(), Some(1));
}

#[test]
fn vscode_manifest_and_activation_launch_the_binary_over_stdio() {
    let vscode_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../editors/vscode");
    let vscode: Value =
        serde_json::from_slice(&fs::read(vscode_dir.join("package.json")).unwrap()).unwrap();
    assert_eq!(vscode["main"], "./extension.js");
    assert_eq!(vscode["contributes"]["languages"][0]["id"], "fret");
    let configuration = &vscode["contributes"]["configuration"]["properties"];
    assert_eq!(configuration["fret.lsp.enabled"]["default"], false);
    assert_eq!(configuration["fret.lsp.path"]["default"], "fret-lsp");
    assert_eq!(configuration["fret.lsp.args"]["default"], json!([]));
    let result = Command::new("node")
        .arg("--test")
        .arg(vscode_dir.join("extension.test.cjs"))
        .output();
    let result = match result {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return,
        result => result.unwrap(),
    };
    assert!(
        result.status.success(),
        "VS Code activation failed\n{}\n{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
}

#[test]
fn zed_manifest_and_extension_agree_on_the_stdio_launch_contract() {
    let zed_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../editors/zed");
    let zed: toml::Table = fs::read_to_string(zed_dir.join("extension.toml"))
        .unwrap()
        .parse()
        .unwrap();
    let server = &zed["language_servers"]["fret-lsp"];
    let fret = [toml::Value::String("Fret".into())];
    assert_eq!(server["languages"].as_array().unwrap().as_slice(), fret);
    assert_eq!(
        server["opt_in_languages"].as_array().unwrap().as_slice(),
        fret
    );
    assert_eq!(server["language_ids"]["Fret"].as_str(), Some("fret"));
    assert_eq!(
        zed["grammars"]["fret"]["path"].as_str(),
        Some("editors/tree-sitter-fret")
    );
    let language: toml::Table = fs::read_to_string(zed_dir.join("languages/fret/config.toml"))
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(language["grammar"].as_str(), Some("fret"));
    let launch = fs::read_to_string(zed_dir.join("src/lib.rs")).unwrap();
    for contract in [
        "const SERVER: &str = \"fret-lsp\";",
        "fn language_server_command(",
        "LspSettings::for_worktree(SERVER, worktree)",
        ".and_then(|binary| binary.path.clone())",
        ".or_else(|| worktree.which(SERVER))",
        "let mut env = worktree.shell_env();",
        "binary.map_or_else(Vec::new",
        "env.extend(binary.env.into_iter().flatten());",
        "binary.arguments.unwrap_or_default()",
        "Ok(zed::Command { command, args, env })",
        "zed::register_extension!(FretExtension)",
    ] {
        assert!(
            launch.contains(contract),
            "Zed launch contract missing {contract}"
        );
    }
}
