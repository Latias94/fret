use std::{fs, path::Path, process::Command};

use fret_tooling::{context_pack::estimate_tokens, sha256};
use serde_json::{Value, json};

const MAIN: &str = r##"@fret(1)
import "./helper.fret" as helper
export component Main() {
    col(w: 320dp, h: 120dp, bg: #fff) {
        text("Title", color: #000)
        helper::Message()
    }
}
"##;
const HELPER: &str = r##"@fret(1)
export component Message() {
    text("Original", color: #000)
}
"##;

fn run(root: &Path, args: &[&str], success: bool) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_fret"))
        .current_dir(root)
        .args(args)
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(i32::from(!success)),
        "{args:?}\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

fn report(root: &Path, args: &[&str], success: bool) -> Value {
    serde_json::from_str(&run(root, args, success)).unwrap()
}

fn replacement(uri: &str, old: &str, find: &str, insert: &str) -> Value {
    let start = old.find(find).unwrap();
    json!({
        "uri": uri,
        "version": sha256(old.as_bytes()),
        "edits": [{ "start": start, "end": start + find.len(), "replacement": insert }]
    })
}

fn edit(root: &Path, files: Vec<Value>, success: bool) -> Value {
    fs::write(root.join("edits.json"), json!({"files": files}).to_string()).unwrap();
    report(
        root,
        &[
            "apply-and-verify",
            "main.fret",
            "--size=320x120",
            "--edits=edits.json",
            "--format=json",
        ],
        success,
    )
}

#[test]
fn validates_all_touched_sources_and_only_publishes_a_verified_set() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let main = root.join("main.fret");
    let helper = root.join("helper.fret");
    fs::write(&main, MAIN).unwrap();
    fs::write(&helper, HELPER).unwrap();
    let title = replacement("main.fret", MAIN, "Title", "New title");

    for (candidate, expected) in [("text(", "compile"), ("color: #aaa", "text_contrast")] {
        let (find, insert) = match expected {
            "compile" => ("text(\"Original\", color: #000)", candidate.to_owned()),
            _ => ("color: #000", candidate.to_owned()),
        };
        let result = edit(
            root,
            vec![
                title.clone(),
                replacement("helper.fret", HELPER, find, &insert),
            ],
            false,
        );
        assert_eq!(result["status"], "rolled_back", "{result}");
        let candidate = &result["verification"][0];
        if expected == "compile" {
            assert_eq!(candidate["phases"]["static"], "failed", "{candidate}");
            assert_eq!(candidate["diagnostics"][0]["uri"], "helper.fret");
        } else {
            assert!(
                candidate["oracle"]["findings"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|item| { item["rule_id"] == expected && item["verdict"] == "fail" })
            );
        }
        assert_eq!(fs::read_to_string(&main).unwrap(), MAIN);
        assert_eq!(fs::read_to_string(&helper).unwrap(), HELPER);
    }

    let valid = vec![
        title,
        replacement("helper.fret", HELPER, "Original", "New message"),
    ];
    let result = edit(root, valid.clone(), true);
    assert_eq!(result["status"], "applied", "{result}");
    assert_eq!(result["files"], json!(["helper.fret", "main.fret"]));
    assert_eq!(
        fs::read_to_string(&main).unwrap(),
        MAIN.replace("Title", "New title")
    );
    assert_eq!(
        fs::read_to_string(&helper).unwrap(),
        HELPER.replace("Original", "New message")
    );
    assert_eq!(edit(root, valid, false)["status"], "rejected");
    assert_eq!(edit(root, vec![], true)["status"], "no_op");
}

#[test]
fn apply_and_verify_rejects_a_candidate_action_without_a_sandbox_grant() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let source = "@fret(1)\nexport component Main() { row(w: 50dp, h: 30dp) }\n";
    let proposed = r#"@fret(1)
action save() = "host.save"
export component Main() {
    row(w: 50dp, h: 30dp, role: .button, a11y_label: "Save") {
        on press => emit save()
    }
}
"#;
    fs::write(root.join("main.fret"), source).unwrap();
    let result = edit(
        root,
        vec![replacement("main.fret", source, source, proposed)],
        false,
    );
    assert_eq!(result["status"], "rolled_back", "{result}");
    assert!(
        result["verification"][0]["issues"]
            .as_array()
            .unwrap()
            .iter()
            .any(|issue| issue["kind"] == "draft_validation"
                && issue["message"]
                    .as_str()
                    .unwrap()
                    .contains("action is not allowed")),
        "{result}"
    );
    assert_eq!(fs::read_to_string(root.join("main.fret")).unwrap(), source);
}

#[test]
fn applies_a_protocol_two_patch_through_the_same_verifier() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let source = r##"@fret(1)
state title: String = "Old"
export component Main() {
    col(bg: #fff) {
        text(title, selectable: false)
    }
}
"##;
    fs::write(root.join("main.fret"), source).unwrap();
    let current = report(root, &["patch", "main.fret", "--format=json"], true);
    let batch = json!({"protocol":2,"baseline":current["baseline"],"ops":[{
        "op":"UpdateState","target":{"document":"main.fret","owner":"$module","kind":"module"},
        "name":"title","expect":{"presence":"present","declaration":"state title: String = \"Old\""},
        "replacement":"state title: String = \"New\""
    }]});
    fs::write(root.join("ops.json"), batch.to_string()).unwrap();
    let result = report(
        root,
        &[
            "apply-and-verify",
            "main.fret",
            "--ops=ops.json",
            "--format=json",
        ],
        true,
    );
    assert_eq!(result["status"], "applied", "{result}");
    assert_eq!(
        fs::read_to_string(root.join("main.fret")).unwrap(),
        source.replace("Old", "New")
    );
}

#[test]
fn budgeted_context_and_machine_fix_can_drive_the_transaction() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let source = r##"@fret(1)
export component Main() {
    row(bg: #fff) {
        text("Fret", color: #000, selectable: false)
    }
}
"##;
    fs::write(root.join("main.fret"), source).unwrap();
    let args = ["context-pack", "text_input", "select", "--format=json"];
    let first = run(root, &args, true);
    assert_eq!(run(root, &args, true), first);
    assert!(estimate_tokens(first.trim_end()) <= 1_200);
    let pack: Value = serde_json::from_str(&first).unwrap();
    assert!(pack["targets"].to_string().contains("text_input"));
    assert!(pack["contracts"].to_string().contains("<=>"));

    let source = source.replace("row(bg: #fff)", "row() &panel");
    fs::write(root.join("main.fret"), &source).unwrap();
    let fixes = report(root, &["check", "main.fret", "--format=json"], false);
    let records = fixes.as_array().unwrap();
    let fix = records
        .iter()
        .find(|record| {
            record["code"] == "syntax.unexpected-token"
                && !record["edits"].as_array().unwrap().is_empty()
        })
        .unwrap();
    assert_eq!(fix["applicability"], "machine_applicable");
    assert_eq!(fix["version"], sha256(source.as_bytes()));
    assert_eq!(fix["edits"][0]["replacement"], " &panel");
    let result = edit(
        root,
        vec![json!({"uri":fix["uri"], "version":fix["version"], "edits":fix["edits"]})],
        true,
    );
    assert_eq!(result["status"], "applied", "{result}");
    let fixed = report(root, &["fixes", "main.fret", "--format=json"], true);
    assert_eq!(fixed["diagnostics"], json!([]));
}

#[test]
fn zero_config_stress_mounts_real_rows_and_checks_all_six_variants() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let source = r##"@fret(1)
struct Item { id: String; label: String }
extern items: List<Item>
export component Main() {
    col(w: 100%, h: 100%, bg: #fff) {
        for item in items key item.id {
            text(item.label, h: 25dp, color: #000, selectable: false)
        }
    }
}
"##;
    fs::write(root.join("main.fret"), source).unwrap();
    let args = ["stress", "main.fret", "--size=320x300", "--format=json"];
    let summary = report(root, &args, false);
    let cases = summary["fixtures"].as_array().unwrap();
    assert_eq!(
        cases
            .iter()
            .map(|case| case["variant"].as_str().unwrap())
            .collect::<Vec<_>>(),
        [
            "empty",
            "dense",
            "overflow",
            "rtl",
            "text-scale-2x",
            "high-contrast"
        ]
    );
    for case in cases {
        assert_eq!(case["preview"]["phases"]["mount"], "passed", "{case}");
        assert_eq!(case["preview"]["phases"]["pixels"], "passed", "{case}");
        assert_eq!(case["preview"]["synthesis"]["host_paths"], 1);
    }
    let nodes = |index: usize| cases[index]["preview"]["layout"].as_object().unwrap().len();
    assert!(nodes(0) < nodes(1) && nodes(1) < nodes(2), "{summary}");
    assert_eq!(cases[2]["status"], "failed");
    assert_eq!(cases[3]["preview"]["fixture"]["rtl"], true);
    assert_eq!(cases[4]["preview"]["fixture"]["text_scale"], 2.0);
    assert_eq!(cases[5]["preview"]["fixture"]["theme"], "high-contrast");
}

#[test]
fn zero_config_stress_supplies_parameters_in_the_imported_template_scope() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let entry = r##"@fret(1)
export struct Row { id: String; label: String }
export component Panel(rows: List<Row>, inout! caption: String) {
    col(bg: #fff) {
        text(caption, color: #aaa, selectable: false)
        for item in rows key item.id {
            text(item.label, selectable: false)
        }
    }
}
"##;
    fs::write(root.join("main.fret"), entry).unwrap();
    let result = report(
        root,
        &[
            "stress",
            "main.fret",
            "--entry=Panel",
            "--size=320x240",
            "--format=json",
        ],
        false,
    );
    let fixtures = result["fixtures"].as_array().unwrap();
    for fixture in fixtures {
        let preview = &fixture["preview"];
        assert_eq!(preview["entry"], "Panel", "{preview}");
        assert_eq!(preview["phases"]["mount"], "passed", "{preview}");
        assert_eq!(preview["phases"]["pixels"], "passed", "{preview}");
        assert_eq!(preview["synthesis"]["host_paths"], 2, "{preview}");
    }
    let nodes = |index: usize| {
        fixtures[index]["preview"]["layout"]
            .as_object()
            .unwrap()
            .len()
    };
    assert!(nodes(0) < nodes(1) && nodes(1) < nodes(2));
    assert_eq!(fs::read_to_string(root.join("main.fret")).unwrap(), entry);
}
