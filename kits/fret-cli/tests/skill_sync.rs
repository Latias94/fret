use std::{
    fs,
    io::Write,
    path::Path,
    process::{Command, Output, Stdio},
};

use fret_tooling::syntax::{
    ast::{self, AstNode},
    parse,
};
use serde_json::{Value, json};

const SKILL: &str = include_str!("../../../.agents/skills/fret-authoring/SKILL.md");
const BEST_PRACTICES: &str =
    include_str!("../../../.agents/skills/fret-authoring/references/best-practices.md");
const QUICKREF: &str =
    include_str!("../../../.agents/skills/fret-authoring/references/ebnf-quickref.md");
const CLI_README: &str = include_str!("../README.md");
const ROUTING_SNIPPET: &str = include_str!("../../../docs/ai/AGENTS-snippet.md");
const COOKBOOK: &str = include_str!("../../../docs/custom-controls-cookbook.md");

fn fenced_blocks(markdown: &str, language: &str) -> Vec<String> {
    let mut lines = markdown.lines();
    let mut blocks = Vec::new();
    while let Some(line) = lines.next() {
        let opening = line.trim_start_matches(' ');
        let indent = line.len() - opening.len();
        let Some(marker) = opening.chars().next().filter(|ch| matches!(ch, '`' | '~')) else {
            continue;
        };
        let info = opening.trim_start_matches(marker);
        let markers = opening.len() - info.len();
        if indent > 3 || markers < 3 || marker == '`' && info.contains('`') {
            continue;
        }
        let selected = info
            .split_whitespace()
            .next()
            .is_some_and(|name| name.trim_start_matches('.') == language);
        let mut source = String::new();
        let mut closed = false;
        for line in lines.by_ref() {
            let closing = line.trim_start_matches(' ');
            let rest = closing.trim_start_matches(marker);
            if line.len() - closing.len() <= 3
                && closing.len() - rest.len() >= markers
                && rest.trim().is_empty()
            {
                closed = true;
                break;
            }
            if selected {
                let spaces = line.len() - closing.len();
                source.push_str(&line[indent.min(spaces)..]);
                source.push('\n');
            }
        }
        if selected {
            assert!(closed, "unterminated {language} code block in the skill");
            blocks.push(source);
        }
    }
    blocks
}

fn fret(dir: &Path, args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_fret"));
    command.current_dir(dir).args(args);
    command
}

fn stdout<'a>(output: &'a Output, args: &[&str]) -> &'a str {
    assert!(
        output.status.success(),
        "fret {args:?} exited with {}\n{}\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    std::str::from_utf8(&output.stdout).unwrap()
}

fn fret_json(dir: &Path, args: &[&str]) -> Value {
    let output = fret(dir, args).output().unwrap();
    serde_json::from_str(stdout(&output, args)).unwrap()
}

fn check(dir: &Path, file: &str) {
    let args = ["check", file, "--builtin", "--deny-warnings"];
    let output = fret(dir, &args).output().unwrap();
    stdout(&output, &args);
}

fn preview(dir: &Path, file: &str) -> Value {
    fret_json(
        dir,
        &[
            "preview",
            file,
            "--builtin",
            "--check",
            "--backend",
            "cpu",
            "--format",
            "json",
        ],
    )
}

fn assert_clean_preview(report: &Value) {
    assert_eq!(report["backend"], "cpu", "{report}");
    assert_eq!(report["issues"], json!([]), "{report}");
    for phase in ["static", "mount", "layout", "semantics", "pixels"] {
        assert_eq!(report["phases"][phase], "passed", "{phase}: {report}");
    }
}

#[test]
fn skill_is_under_300_lines_and_cli_examples_preview_cleanly() {
    let lines = SKILL.lines().count();
    assert!(lines < 300, "the authoring skill has {lines} lines");
    let examples = fenced_blocks(CLI_README, "fret");
    assert!(!examples.is_empty());

    for (index, source) in examples.iter().enumerate() {
        let dir = tempfile::tempdir().unwrap();
        let file = format!("example_{}.fret", index + 1);
        fs::write(dir.path().join(&file), source).unwrap();
        check(dir.path(), &file);
        let report = preview(dir.path(), &file);
        assert_clean_preview(&report);
    }
}

fn exported_entry(source: &str) -> Option<String> {
    let parsed = parse(source);
    let module = ast::Module::cast(parsed.root())?;
    module.components().find_map(|component| {
        if component.visibility()?.is_package() {
            return None;
        }
        Some(component.name()?.segments().next()?.text().to_owned())
    })
}

#[test]
fn authoring_skill_and_best_practices_fret_blocks_check_and_preview_cleanly() {
    for (doc_name, doc) in [("SKILL.md", SKILL), ("best-practices.md", BEST_PRACTICES)] {
        let blocks = fenced_blocks(doc, "fret");
        assert!(
            !blocks.is_empty(),
            "expected runnable fret blocks in {doc_name}"
        );
        for (index, source) in blocks.iter().enumerate() {
            let dir = tempfile::tempdir().unwrap();
            let stem = doc_name.to_ascii_lowercase().replace(['.', '-'], "_");
            let file = format!("{stem}_{}.fret", index + 1);
            fs::write(dir.path().join(&file), source).unwrap();
            let entry = exported_entry(source);
            let mut check_args = vec!["check", &file, "--builtin", "--deny-warnings"];
            let mut preview_args = vec![
                "preview",
                &file,
                "--builtin",
                "--check",
                "--backend",
                "cpu",
                "--format",
                "json",
            ];
            if let Some(entry) = entry.as_deref() {
                check_args.extend(["--entry", entry]);
                preview_args.extend(["--entry", entry]);
            }
            let output = fret(dir.path(), &check_args).output().unwrap();
            stdout(&output, &check_args);
            let report = fret_json(dir.path(), &preview_args);
            assert_clean_preview(&report);
        }
    }
}

#[test]
fn cookbook_fret_blocks_compile_with_the_builtin_packages() {
    assert!(COOKBOOK.lines().count() <= 180);
    let blocks = fenced_blocks(COOKBOOK, "fret");
    assert!(!blocks.is_empty());
    for (index, source) in blocks.into_iter().enumerate() {
        let dir = tempfile::tempdir().unwrap();
        let file = format!("src/cookbook_{}.fret", index + 1);
        fs::create_dir(dir.path().join("src")).unwrap();
        let module = ast::Module::cast(parse(&source).root()).unwrap();
        let imports_app = module.items().any(|item| {
            ast::Import::cast(item.syntax().clone())
                .and_then(|import| import.source())
                .and_then(|token| fret_tooling::syntax::decode_string_literal(token.text()))
                .is_some_and(|path| path == "@fret_ui/app" || path.starts_with("@fret_ui/app/"))
        });
        let dependencies = if imports_app {
            "\n[dependencies]\n\"@fret_ui/app\" = \"1.0.0\"\n"
        } else {
            ""
        };
        fs::write(
            dir.path().join("fret.toml"),
            format!(
                r#"[package]
name = "cookbook"
version = "1.0.0"
role = "app"
entry = "{file}"
{dependencies}
"#
            ),
        )
        .unwrap();
        fs::write(dir.path().join(&file), source).unwrap();
        check(dir.path(), &file);
    }
}

#[test]
fn quick_reference_matches_the_live_schema() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("main.fret"),
        "@fret(1)\nexport component Main() { row() }\n",
    )
    .unwrap();
    let schema = fret_json(
        dir.path(),
        &["check", "main.fret", "--deny-warnings", "--schema-json"],
    );
    assert_eq!(schema["schema_version"], 1);
    let (_, section) = QUICKREF
        .split_once("## Six Layout Topologies & Single-Slot `Size`")
        .unwrap();
    let (table, _) = section.split_once("\n## ").unwrap();
    let topologies: Vec<_> = table
        .lines()
        .filter_map(|line| {
            line.strip_prefix("| `")?
                .split_once('`')
                .map(|(name, _)| name)
        })
        .collect();
    assert_eq!(topologies, ["row", "col", "flow", "grid", "stack", "frame"]);
    for topology in topologies {
        assert_eq!(named(&schema["tags"], topology)["package"], "fret-data");
    }
}

fn named<'a>(items: &'a Value, name: &str) -> &'a Value {
    items
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["name"] == name)
        .unwrap_or_else(|| panic!("schema has no descriptor for {name}"))
}

fn assert_boost_name(report: &Value, name: &str) {
    assert_clean_preview(report);
    assert!(
        report["semantics"]
            .as_object()
            .unwrap()
            .values()
            .any(|node| { node["role"] == "Button" && node["name"] == name }),
        "expected a button named {name:?} in {report}",
    );
}

fn assert_sandbox(report: &Value) -> &str {
    assert_eq!(report["status"], "sandboxed", "{report}");
    assert_boost_name(&report["preview"], "Boost armed");
    let semantics = report["diff"]["semantics"].as_array().unwrap();
    assert!(
        semantics.iter().any(|change| {
            change["before"]["name"] == "Arm boost" && change["after"]["name"] == "Boost armed"
        }),
        "{report}"
    );
    let baseline = report["baseline"].as_str().unwrap();
    assert!(!baseline.is_empty());
    baseline
}

fn mcp_session(dir: &Path, messages: &str) -> Vec<Value> {
    let args = ["mcp", "--workspace", "."];
    let mut child = fret(dir, &args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(messages.as_bytes())
        .unwrap();
    let output = child.wait_with_output().unwrap();
    stdout(&output, &args)
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn structured_content(response: &Value) -> &Value {
    let result = &response["result"];
    assert_eq!(result["isError"], false, "{response}");
    &result["structuredContent"]
}

#[test]
fn downstream_hud_patch_can_be_previewed_committed_and_rolled_back() {
    assert!(ROUTING_SNIPPET.contains("`.agents/skills/fret-authoring/SKILL.md`"));
    let hud = fenced_blocks(CLI_README, "fret")
        .into_iter()
        .find(|block| exported_entry(block).as_deref() == Some("GameHud"))
        .expect("the CLI README must include its Game HUD example");
    let workspace = tempfile::tempdir().unwrap();
    let dir = workspace.path();
    let source = dir.join("hud.fret");
    fs::write(&source, &hud).unwrap();

    let baseline = fret_json(dir, &["patch", "hud.fret", "--format=json"]);
    let baseline = baseline["baseline"].as_str().unwrap();
    let transcripts = fenced_blocks(CLI_README, "jsonl");
    let [transcript] = transcripts.as_slice() else {
        panic!("expected the documented MCP session");
    };
    let replies = mcp_session(dir, &transcript.replace("<baseline>", baseline));
    let [
        initialize,
        listed,
        docs,
        checked,
        staged,
        draft,
        rollback,
        reverted,
    ] = replies.as_slice()
    else {
        panic!("expected one MCP reply per request: {replies:#?}");
    };
    for (index, reply) in replies.iter().enumerate() {
        assert_eq!(reply["jsonrpc"], "2.0", "{reply}");
        assert_eq!(reply["id"], index + 1, "{reply}");
    }
    assert_eq!(initialize["result"]["protocolVersion"], "2025-06-18");
    assert_eq!(initialize["result"]["serverInfo"]["name"], "fret");
    let mut tools: Vec<_> = listed["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    tools.sort_unstable();
    assert_eq!(
        tools,
        [
            "add",
            "check",
            "docs",
            "fret_apply_and_verify",
            "fret_context_pack",
            "fret_fixes",
            "fret_stress",
            "patch_sandbox",
            "preview_check"
        ]
    );
    assert!(
        structured_content(docs)["text"]
            .as_str()
            .unwrap()
            .contains("row-template")
    );
    assert_eq!(structured_content(checked)["success"], true, "{checked}");
    assert_eq!(
        structured_content(checked)["diagnostics"],
        json!([]),
        "{checked}"
    );
    let mcp_baseline = assert_sandbox(structured_content(staged));
    assert_boost_name(structured_content(draft), "Boost armed");
    let rollback = structured_content(rollback);
    assert_eq!(rollback["status"], "rolled_back", "{rollback}");
    assert_eq!(rollback["baseline"], mcp_baseline, "{rollback}");
    assert_eq!(rollback["remaining"], 0, "{rollback}");
    assert_boost_name(structured_content(reverted), "Arm boost");
    assert_eq!(fs::read_to_string(&source).unwrap(), hud);

    check(dir, "hud.fret");
    let ops = fenced_blocks(CLI_README, "json");
    let [ops] = ops.as_slice() else {
        panic!("expected the documented CLI patch batch");
    };
    fs::write(dir.join("ops.json"), ops.replace("<baseline>", baseline)).unwrap();
    let sandbox = fret_json(
        dir,
        &[
            "patch",
            "hud.fret",
            "--ops",
            "ops.json",
            "--sandbox",
            "--format",
            "json",
        ],
    );
    let baseline = assert_sandbox(&sandbox);
    assert_eq!(baseline, mcp_baseline);
    assert_eq!(fs::read_to_string(&source).unwrap(), hud);

    let committed = fret_json(
        dir,
        &[
            "patch",
            "hud.fret",
            "--ops",
            "ops.json",
            "--commit",
            "--approval",
            sandbox["approval"].as_str().unwrap(),
            "--writable",
            "hud.fret",
            "--format",
            "json",
        ],
    );
    assert_eq!(committed["status"], "committed", "{committed}");
    let expected = hud.replacen(
        "state selected: Bool = false",
        "state selected: Bool = true",
        1,
    );
    assert_ne!(hud, expected, "the HUD must declare the authored default");
    assert_eq!(fs::read_to_string(&source).unwrap(), expected);
    check(dir, "hud.fret");
    assert_boost_name(&preview(dir, "hud.fret"), "Boost armed");
}
