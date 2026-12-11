use std::{
    fs,
    io::Write,
    path::Path,
    process::{Command, Output, Stdio},
};

use serde_json::{Value, json};

const ENTRY: &str = "// pinned\n@fret(1)\n\nimport \"./skin.fret\"\nstate name: String = \"Old\"\n// keep\nexport component Entry() {\n    Screen(name: name)\n}\n";
const SKIN: &str = "// keep skin\n@fret(1)\n\nexport component Screen(name: String) {\n    text &title(name, a11y_label: name)\n}\n";

fn project(root: &Path) {
    fs::write(root.join("entry.fret"), ENTRY).unwrap();
    fs::write(root.join("skin.fret"), SKIN).unwrap();
}

fn command(root: &Path, args: &[&str], stdin: &[u8]) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_fret"))
        .current_dir(root)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(stdin).unwrap();
    child.wait_with_output().unwrap()
}

fn output_json(output: &Output) -> Value {
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

fn state_op(document: &str, name: &str, old: &str, new: &str) -> Value {
    let declaration = |value: &str| format!("state {name}: String = {value:?}");
    json!({"op":"UpdateState", "target":{"document":document, "owner":"$module", "kind":"module"},
        "name":name, "expect":{"presence":"present", "declaration":declaration(old)},
        "replacement":declaration(new)})
}

fn batch(baseline: &Value, operation: Value) -> Value {
    json!({"protocol":2, "baseline":baseline, "ops":[operation]})
}

fn cli_baseline(root: &Path, more: &[&str]) -> Value {
    let args = [["patch", "entry.fret", "--format=json"].as_slice(), more].concat();
    output_json(&command(root, &args, &[]))["baseline"].clone()
}

#[test]
fn patch_and_mcp_preview_restrict_actions_in_loose_files() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let source = r#"@fret(1)
action save() = "host.save"
export component Entry() {
    row(w: 50dp, h: 30dp, role: .button, a11y_label: "Save") {
        on press => emit save()
    }
}
"#;
    fs::write(root.join("entry.fret"), source).unwrap();
    let output = command(
        root,
        &["patch", "entry.fret", "--sandbox", "--format=json"],
        &[],
    );
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let report: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(report["approval"].is_null());
    let replies = session(
        root,
        false,
        &[
            json!({"jsonrpc":"2.0", "id":"init", "method":"initialize", "params":{"protocolVersion":"2025-06-18"}}),
            json!({"jsonrpc":"2.0", "method":"notifications/initialized"}),
            tool(1, "preview_check", json!({"entry":"entry.fret"})),
        ],
    );
    assert_eq!(replies[1]["result"]["isError"], true);
    for issues in [
        &report["preview"]["issues"],
        &replies[1]["result"]["structuredContent"]["issues"],
    ] {
        assert!(
            issues
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item["kind"] == "draft_validation"
                    && item["message"]
                        .as_str()
                        .unwrap()
                        .contains("action is not allowed")),
            "{issues}"
        );
    }
    assert_eq!(fs::read_to_string(root.join("entry.fret")).unwrap(), source);
}

#[test]
fn patch_reports_a_change_to_the_generated_nominal_type() {
    let temp = tempfile::tempdir().unwrap();
    let declaration = "export enum Mode { Idle, Running(u64) }";
    let source = format!(
        "@fret(1)\n{declaration}\nextern readonly mode: Mode = \"host.mode\"\nexport component Entry() {{ row &root() {{\n    if mode == Mode::Idle {{ row() }}\n}} }}\n"
    );
    fs::write(temp.path().join("entry.fret"), &source).unwrap();
    let baseline = cli_baseline(temp.path(), &[]);
    let operation = json!({
        "op": "Replace",
        "target": {"document": "entry.fret", "owner": "Mode", "kind": "enum-decl"},
        "expect": {"kind": "enum-decl", "digest": fret_tooling::sha256(declaration.as_bytes())},
        "replacement": "export enum Mode { Idle, Running(u64), Paused }"
    });
    let request = serde_json::to_vec(&batch(&baseline, operation)).unwrap();
    let output = command(
        temp.path(),
        &["patch", "entry.fret", "--ops", "-", "--format=json"],
        &request,
    );
    let report = output_json(&output);
    let abi = &report["impact"]["bindgen_abi"];
    let changed = abi
        .as_array()
        .unwrap_or_else(|| panic!("{}", report["impact"]));
    let change = changed
        .iter()
        .find(|change| change["symbol"] == "type:Mode")
        .unwrap_or_else(|| panic!("{changed:?}"));
    assert!(
        change["change"]["after"]
            .as_str()
            .unwrap()
            .contains("Paused")
    );
    assert_eq!(
        fs::read_to_string(temp.path().join("entry.fret")).unwrap(),
        source
    );
}

#[test]
fn patch_approval_pins_imports_introduced_by_the_candidate() {
    use fret_tooling::{
        patch::patch_declaration_digest,
        syntax::{SyntaxKind, parse},
    };

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let entry = "@fret(1)\nimport \"./skin.fret\"\nexport component Entry() { Screen() }\n";
    let skin = "@fret(1)\nexport component Screen() { row(w: 20dp, h: 20dp) }\n";
    fs::write(root.join("entry.fret"), entry).unwrap();
    fs::write(root.join("skin.fret"), skin).unwrap();
    fs::write(root.join("new_skin.fret"), skin).unwrap();
    let baseline = cli_baseline(root, &[]);
    let (index, import) = parse(entry)
        .root()
        .children()
        .enumerate()
        .find(|(_, node)| node.kind() == SyntaxKind::Import)
        .unwrap();
    let operation = json!({
        "op": "Replace",
        "target": {"document": "entry.fret", "owner": "$module", "kind": "import", "path": [index]},
        "expect": {"kind": "import", "digest": patch_declaration_digest(&import)},
        "replacement": "import \"./new_skin.fret\""
    });
    let body = serde_json::to_vec(&batch(&baseline, operation)).unwrap();
    let common = ["patch", "entry.fret", "--ops", "-", "--format=json"];
    let approved = output_json(&command(root, &common, &body));
    let commit = [
        common.as_slice(),
        &[
            "--commit",
            "--writable",
            "entry.fret",
            "--approval",
            approved["approval"].as_str().unwrap(),
        ],
    ]
    .concat();
    fs::write(root.join("new_skin.fret"), skin.replace("20dp", "40dp")).unwrap();
    let stale = command(root, &commit, &body);
    assert!(!stale.status.success(), "{stale:?}");
    assert!(
        String::from_utf8_lossy(&stale.stderr).contains("verified candidate read-set"),
        "{stale:?}"
    );
    assert_eq!(fs::read_to_string(root.join("entry.fret")).unwrap(), entry);
    fs::write(root.join("new_skin.fret"), skin).unwrap();
    assert_eq!(
        output_json(&command(root, &commit, &body))["status"],
        "committed"
    );
}

#[test]
fn patch_pins_import_revisions_and_commits_localized_source_only() {
    let temp = tempfile::tempdir().unwrap();
    project(temp.path());
    let baseline = cli_baseline(temp.path(), &[]);
    let json = serde_json::to_vec(&batch(
        &baseline,
        state_op("entry.fret", "name", "Old", "New"),
    ))
    .unwrap();
    let preview = command(
        temp.path(),
        &[
            "patch",
            "entry.fret",
            "--ops",
            "-",
            "--sandbox",
            "--format=json",
            "--preview-out",
            "preview.png",
        ],
        &json,
    );
    let report = output_json(&preview);
    assert_eq!(report["status"], "sandboxed");
    assert!(!report["diff"]["semantics"].as_array().unwrap().is_empty());
    let impact = &report["impact"];
    let survivors = impact["survivors"]
        .as_array()
        .unwrap_or_else(|| panic!("missing patch impact: {impact}"));
    assert!(survivors.iter().any(|node| node["decision"] == "preserve"));
    assert_eq!(impact["bindgen_abi"], json!([]));
    assert!(temp.path().join("preview.png").is_file());
    assert_eq!(
        fs::read_to_string(temp.path().join("entry.fret")).unwrap(),
        ENTRY
    );
    let baseline = report["baseline"].as_str().unwrap();
    let commit = [
        "patch",
        "entry.fret",
        "--ops",
        "-",
        "--commit",
        "--baseline",
        baseline,
        "--approval",
        report["approval"].as_str().unwrap(),
        "--writable",
        "entry.fret",
        "--format=json",
    ];
    fs::write(
        temp.path().join("skin.fret"),
        format!("{SKIN}// external change\n"),
    )
    .unwrap();
    let stale = command(temp.path(), &commit, &json);
    assert!(!stale.status.success());
    assert!(String::from_utf8_lossy(&stale.stderr).contains("stale patch baseline"));
    assert_eq!(
        fs::read_to_string(temp.path().join("entry.fret")).unwrap(),
        ENTRY
    );
    fs::write(temp.path().join("skin.fret"), SKIN).unwrap();
    fs::create_dir(temp.path().join("unwritable.png")).unwrap();
    let mut invalid_output = commit.to_vec();
    invalid_output.extend(["--preview-out", "unwritable.png"]);
    assert!(
        !command(temp.path(), &invalid_output, &json)
            .status
            .success()
    );
    assert_eq!(
        fs::read_to_string(temp.path().join("entry.fret")).unwrap(),
        ENTRY
    );
    assert_eq!(
        output_json(&command(temp.path(), &commit, &json))["status"],
        "committed"
    );
    assert_eq!(
        fs::read_to_string(temp.path().join("entry.fret")).unwrap(),
        ENTRY.replace("\"Old\"", "\"New\"")
    );
    assert_eq!(
        fs::read_to_string(temp.path().join("skin.fret")).unwrap(),
        SKIN
    );
}

#[test]
fn patch_rejects_remapped_imports_and_keeps_mock_data_out_of_source() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    fs::create_dir(root.join("src")).unwrap();
    let entry = root.join("src/entry.fret");
    let manifest = root.join("fret.toml");
    let app = "[package]\nname = 'demo'\nversion = '1.0.0'\nrole = 'app'\nentry = 'src/entry.fret'\n[dependencies]\n'@demo/skin' = { path = 'skin-a' }\n";
    fs::write(&manifest, app).unwrap();
    let source = r#"@fret(1)

import { Screen } from "@demo/skin"
extern readonly greeting: String = "greeting"
state name: String = "Old"
export component Entry() {
    Screen(name: f"{greeting}, {name}")
}
"#;
    fs::write(&entry, source).unwrap();
    fs::write(root.join("mock.json"), r#"{"greeting":"Fixture"}"#).unwrap();
    for directory in ["skin-a", "skin-b"] {
        fs::create_dir_all(root.join(directory).join("src")).unwrap();
        fs::write(
            root.join(directory).join("fret.toml"),
            "[package]\nname = '@demo/skin'\nversion = '1.0.0'\nrole = 'library'\n[exports]\n'.' = 'src/index.fret'\n",
        )
        .unwrap();
        fs::write(root.join(directory).join("src/index.fret"), SKIN).unwrap();
    }
    let baseline = output_json(&command(
        root,
        &[
            "patch",
            "src/entry.fret",
            "--format=json",
            "--data",
            "mock.json",
        ],
        &[],
    ))["baseline"]
        .clone();
    let batch = serde_json::to_vec(&batch(
        &baseline,
        state_op("src/entry.fret", "name", "Old", "New"),
    ))
    .unwrap();
    let common = [
        "patch",
        "src/entry.fret",
        "--ops",
        "-",
        "--format=json",
        "--data",
        "mock.json",
    ];
    let preview = [common.as_slice(), &["--sandbox"]].concat();
    let report = output_json(&command(root, &preview, &batch));
    assert!(
        report["preview"]["semantics"]
            .to_string()
            .contains("Fixture, New")
    );
    let commit = [
        "--commit",
        "--baseline",
        report["baseline"].as_str().unwrap(),
        "--approval",
        report["approval"].as_str().unwrap(),
        "--writable",
        entry.to_str().unwrap(),
    ];
    let commit = [common.as_slice(), &commit].concat();
    fs::write(&manifest, app.replace("skin-a", "skin-b")).unwrap();
    let stale = command(root, &commit, &batch);
    assert!(!stale.status.success());
    assert!(String::from_utf8_lossy(&stale.stderr).contains("stale patch baseline"));
    assert_eq!(fs::read_to_string(&entry).unwrap(), source);
    fs::write(&manifest, app).unwrap();
    assert_eq!(
        output_json(&command(root, &commit, &batch))["status"],
        "committed"
    );
    assert_eq!(
        fs::read_to_string(entry).unwrap(),
        source.replace("\"Old\"", "\"New\"")
    );
}

#[test]
fn patch_rejects_one_package_loaded_under_two_identities() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let entry = r#"@fret(1)

import "@demo/a" as a
import "@demo/b" as b
export component Entry() {
    box {
        a::Screen()
        b::Screen()
    }
}
"#;
    let skin = "@fret(1)\nstate caption: String = \"Original\"\nexport component Screen() { text(caption) }\n";
    fs::create_dir(root.join("src")).unwrap();
    fs::create_dir_all(root.join("skin/src")).unwrap();
    fs::write(
        root.join("fret.toml"),
        "[package]\nname = 'demo'\nversion = '1.0.0'\nrole = 'app'\nentry = 'src/entry.fret'\n[dependencies]\n'@demo/a' = { path = 'skin' }\n'@demo/b' = { path = 'skin' }\n",
    )
    .unwrap();
    fs::write(
        root.join("skin/fret.toml"),
        "[package]\nname = '@demo/a'\nversion = '1.0.0'\nrole = 'library'\n[exports]\n'.' = 'src/skin.fret'\n",
    )
    .unwrap();
    let path = root.join("skin/src/skin.fret");
    fs::write(&path, skin).unwrap();
    fs::write(root.join("src/entry.fret"), entry).unwrap();
    let output = command(
        root,
        &["patch", "src/entry.fret", "--format=json", "--sandbox"],
        &[],
    );
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{output:?}");
    assert!(
        error.contains("@demo/a") && error.contains("@demo/b"),
        "{error}"
    );
    assert_eq!(fs::read_to_string(path).unwrap(), skin);
}

fn tool(id: u64, name: &str, args: Value) -> Value {
    json!({"jsonrpc":"2.0", "id":id, "method":"tools/call", "params":{"name":name,"arguments":args}})
}

fn session(root: &Path, allow_add: bool, messages: &[Value]) -> Vec<Value> {
    let mut args = vec!["mcp", "--workspace", "."];
    if allow_add {
        args.push("--allow-add");
    }
    let mut input = String::new();
    for message in messages {
        input.push_str(&message.to_string());
        input.push('\n');
    }
    let result = command(root, &args, input.as_bytes());
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    String::from_utf8(result.stdout)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[test]
fn mcp_docs_include_the_number_field_story_usage() {
    let root = tempfile::tempdir().unwrap();
    let replies = session(
        root.path(),
        false,
        &[
            json!({"jsonrpc":"2.0", "id":"init", "method":"initialize", "params":{"protocolVersion":"2025-06-18"}}),
            json!({"jsonrpc":"2.0", "method":"notifications/initialized"}),
            tool(1, "docs", json!({"symbol":"number_field"})),
        ],
    );
    let text = replies[1]["result"]["structuredContent"]["text"]
        .as_str()
        .unwrap();
    assert!(text.contains("@fret_ui/stories/src/app/workspace.fret"));
    let snippet = text
        .split_once("```fret\n")
        .unwrap()
        .1
        .split_once("\n```")
        .unwrap()
        .0;
    assert!(snippet.contains("NumberField(") || snippet.contains("NumberField &"));
    let source = include_str!("../../../../registries/stories/src/app/workspace.fret");
    assert!(source.contains(snippet), "{snippet}");
}

#[test]
fn mcp_exposes_authoring_tools_and_rolls_back_sequential_draft_batches() {
    let temp = tempfile::tempdir().unwrap();
    project(temp.path());
    let baseline = cli_baseline(temp.path(), &[]);
    let first = batch(&baseline, state_op("entry.fret", "name", "Old", "First"));
    let preview = output_json(&command(
        temp.path(),
        &["patch", "entry.fret", "--ops", "-", "--format=json"],
        &serde_json::to_vec(&first).unwrap(),
    ));
    let second = batch(
        &preview["draft_baseline"],
        state_op("entry.fret", "name", "First", "Second"),
    );
    let responses = session(
        temp.path(),
        false,
        &[
            json!({"jsonrpc":"2.0", "id":"init", "method":"initialize", "params":{"protocolVersion":"2025-06-18"}}),
            json!({"jsonrpc":"2.0", "method":"notifications/initialized"}),
            json!({"jsonrpc":"2.0", "id":1, "method":"tools/list"}),
            tool(
                2,
                "patch_sandbox",
                json!({"entry":"entry.fret", "ops":first}),
            ),
            tool(
                3,
                "patch_sandbox",
                json!({"entry":"entry.fret", "ops":second}),
            ),
            tool(4, "preview_check", json!({"entry":"entry.fret"})),
            tool(
                5,
                "patch_sandbox",
                json!({"entry":"entry.fret", "rollback":true}),
            ),
            tool(6, "preview_check", json!({"entry":"entry.fret"})),
            tool(7, "add", json!({"recipe":"@fret_ui/icons"})),
        ],
    );
    assert_eq!(responses.len(), 8);
    assert_eq!(responses[0]["id"], "init");
    assert_eq!(responses[0]["result"]["protocolVersion"], "2025-06-18");
    let names: Vec<_> = responses[1]["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        [
            "check",
            "docs",
            "fret_context_pack",
            "fret_apply_and_verify",
            "fret_fixes",
            "fret_stress",
            "patch_sandbox",
            "preview_check",
            "add",
        ]
    );
    for result in &responses[2..7] {
        assert_eq!(result["result"]["isError"], false, "{result}");
    }
    assert_eq!(
        responses[3]["result"]["structuredContent"]["audit"]["depth"],
        2
    );
    let second_preview = &responses[4]["result"]["structuredContent"];
    assert!(second_preview["semantics"].to_string().contains("Second"));
    assert_eq!(second_preview["oracle"]["schema_version"], 1);
    assert!(
        second_preview["oracle"]["findings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["rule_id"] == "FRT-RT-008")
    );
    assert_eq!(
        responses[5]["result"]["structuredContent"]["status"],
        "rolled_back"
    );
    let history = responses[5]["result"]["structuredContent"]["audit_history"]
        .as_array()
        .unwrap();
    assert_eq!(history.len(), 3);
    assert_eq!(history[2]["operation"], "rollback");
    assert_ne!(history[0]["batch_sha256"], history[2]["batch_sha256"]);
    assert_eq!(history[1]["batch_sha256"], history[2]["batch_sha256"]);
    let first_preview = &responses[6]["result"]["structuredContent"];
    assert!(first_preview["semantics"].to_string().contains("First"));
    assert_eq!(responses[7]["result"]["isError"], true);
    assert!(!temp.path().join("fret-lock.json").exists());
    assert_eq!(
        fs::read_to_string(temp.path().join("entry.fret")).unwrap(),
        ENTRY
    );
}

#[test]
fn mcp_rejects_paths_outside_its_workspace_before_reading_or_writing() {
    let temp = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    project(temp.path());
    project(outside.path());
    let absolute = outside.path().join("entry.fret");
    #[cfg(unix)]
    std::os::unix::fs::symlink(outside.path(), temp.path().join("escape")).unwrap();
    let mut calls = vec![
        tool(1, "check", json!({"path":"sub/../entry.fret"})),
        tool(2, "docs", json!({"symbol":"select", "entry":absolute})),
        tool(
            3,
            "patch_sandbox",
            json!({"entry":"entry.fret", "ops":batch(&json!(""), state_op("entry.fret", "name", "Old", "No")), "writable":["../entry.fret"]}),
        ),
        tool(
            4,
            "add",
            json!({"recipe":"@fret_ui/icons", "dest":outside.path()}),
        ),
    ];
    if cfg!(unix) {
        calls.push(tool(
            5,
            "preview_check",
            json!({"entry":"escape/entry.fret"}),
        ));
        calls.push(tool(6, "add", json!({"recipe":"demo", "from":"escape"})));
    }
    let responses = session(temp.path(), true, &calls);
    assert_eq!(responses.len(), calls.len());
    for result in responses {
        assert_eq!(result["result"]["isError"], true, "{result}");
    }
    assert_eq!(
        fs::read_to_string(outside.path().join("entry.fret")).unwrap(),
        ENTRY
    );
    assert!(!temp.path().join("fret-lock.json").exists());
}

#[test]
fn mcp_local_registry_needs_a_directory_strictly_inside_the_workspace() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    fs::write(root.join("catalog.json"), "malformed registry bytes").unwrap();
    let nested = root.join("local");
    fs::create_dir(&nested).unwrap();
    let source = "@fret(1)\n\nexport component Main() {\n    row(w: 20px)\n}\n";
    fs::write(nested.join("main.fret"), source).unwrap();
    fs::write(nested.join("fret-registry.json"), json!({"schema_version": 1, "recipes": [{
        "id": "@local/demo", "version": "1.0.0", "license": "MIT", "entry": "src/main.fret",
        "files": [{"path": "src/main.fret", "uri": "main.fret", "sha256": fret_tooling::sha256(source.as_bytes())}]
    }]}).to_string()).unwrap();
    let call = |id, from: &Path| tool(id, "add", json!({"recipe":"demo", "from": from}));
    let responses = session(
        &root,
        true,
        &[
            call(1, Path::new(".")),
            call(2, Path::new("catalog.json")),
            call(3, &nested.join("fret-registry.json")),
        ],
    );
    for response in &responses[..2] {
        assert_eq!(response["result"]["isError"], true, "{response}");
        assert!(
            response["result"]["structuredContent"]["error"]
                .as_str()
                .unwrap()
                .contains("inside"),
            "{response}"
        );
    }
    assert_eq!(
        responses[2]["result"]["isError"], false,
        "{:?}",
        responses[2]
    );
    assert_eq!(
        fs::read_to_string(root.join("ui/local/demo/src/main.fret")).unwrap(),
        source
    );
}

#[cfg(unix)]
#[test]
fn mcp_rejects_a_replaced_workspace_with_the_same_path() {
    use std::io::{BufRead as _, BufReader};

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("workspace");
    fs::create_dir(&root).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_fret"))
        .args(["mcp", "--workspace"])
        .arg(&root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    writeln!(
        input,
        "{}",
        json!({"jsonrpc":"2.0", "id":1, "method":"initialize"})
    )
    .unwrap();
    let mut line = String::new();
    output.read_line(&mut line).unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&line).unwrap()["result"]["serverInfo"]["name"],
        "fret"
    );

    fs::rename(&root, temp.path().join("previous")).unwrap();
    fs::create_dir(&root).unwrap();
    writeln!(input, "{}", tool(2, "docs", json!({"symbol":"select"}))).unwrap();
    drop(input);
    line.clear();
    output.read_line(&mut line).unwrap();
    assert!(child.wait().unwrap().success());
    let response: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(response["result"]["isError"], true, "{response}");
    assert!(
        response["result"]["structuredContent"]["error"]
            .as_str()
            .unwrap()
            .contains("workspace root changed"),
        "{response}"
    );
}
