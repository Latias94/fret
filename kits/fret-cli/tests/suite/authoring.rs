use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

use serde_json::Value;

fn fret(root: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_fret"))
        .current_dir(root)
        .args(args)
        .output()
        .unwrap()
}

fn assert_success(output: &Output) {
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn diagnostics(output: &Output) -> Vec<Value> {
    serde_json::from_slice(&output.stdout).unwrap()
}

#[test]
fn check_reports_damaged_sibling_and_transitive_imports_once() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    fs::create_dir(root.join("nested")).unwrap();
    let first = "@fret(9)\n";
    let second = "@fret(1)\nstyle (::part (option)) { opacity: 0.5 }\n";
    for (path, source) in [
        (
            "entry.fret",
            "@fret(1)\nimport \"first.fret\" as first\nimport \"nested/bridge.fret\" as bridge\nimport \"first.fret\" as again\n",
        ),
        ("first.fret", first),
        ("nested/bridge.fret", "@fret(1)\nimport \"second.fret\"\n"),
        ("nested/second.fret", second),
    ] {
        fs::write(root.join(path), source).unwrap();
    }
    let output = fret(root, &["check", "entry.fret", "--format=json"]);
    assert!(!output.status.success());
    let items = diagnostics(&output);
    assert_eq!(items.len(), 2, "{items:?}");
    for (item, (uri, code, source, marked)) in items.iter().zip([
        (
            "first.fret",
            "syntax.unsupported-grammar-revision",
            first,
            "9",
        ),
        ("nested/second.fret", "syntax.invalid-selector", second, "("),
    ]) {
        assert_eq!(item["uri"], uri);
        assert_eq!(item["code"], code);
        assert_eq!(item["severity"], "error");
        assert_eq!(item["version"], fret_tooling::sha256(source.as_bytes()));
        let span = item["span"]["start"].as_u64().unwrap() as usize
            ..item["span"]["end"].as_u64().unwrap() as usize;
        assert_eq!(&source[span], marked);
    }
}

#[test]
fn check_preserves_loader_errors_after_a_damaged_import() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    fs::write(root.join("damaged.fret"), "@fret(9)\n").unwrap();
    fs::write(root.join("invalid-utf8.fret"), [0xff]).unwrap();
    for (import, message) in [
        ("missing.fret", "asset `missing.fret` not found"),
        ("invalid-utf8.fret", "invalid utf-8 sequence"),
        ("entry.fret", "import cycle"),
    ] {
        fs::write(
            root.join("entry.fret"),
            format!("@fret(1)\nimport \"damaged.fret\"\nimport \"{import}\"\n"),
        )
        .unwrap();
        let output = fret(root, &["check", "entry.fret", "--format=json"]);
        assert!(!output.status.success());
        let items = diagnostics(&output);
        assert_eq!(items.len(), 2, "{items:?}");
        assert!(items.iter().any(|item| item["uri"] == "damaged.fret"
            && item["code"] == "syntax.unsupported-grammar-revision"));
        assert!(
            items
                .iter()
                .any(|item| item["message"].as_str().unwrap().contains(message)),
            "{items:?}"
        );
    }
}

#[test]
fn check_keeps_loader_graph_limits_during_syntax_recovery() {
    for (limit, count) in [("depth", 32), ("file", 256), ("projection", 512)] {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        fs::write(root.join("damaged.fret"), "@fret(9)\n").unwrap();
        let mut entry = "@fret(1)\nimport \"damaged.fret\"\n".to_owned();
        match limit {
            "depth" => {
                entry.push_str("import \"node0.fret\"\n");
                for i in 0..count {
                    fs::write(
                        root.join(format!("node{i}.fret")),
                        format!("@fret(1)\nimport \"node{}.fret\"\n", i + 1),
                    )
                    .unwrap();
                }
            }
            "file" => {
                for i in 0..count {
                    fs::write(root.join(format!("node{i}.fret")), "@fret(1)\n").unwrap();
                    entry.push_str(&format!("import \"node{i}.fret\"\n"));
                }
            }
            "projection" => {
                for i in 0..count {
                    entry.push_str(&format!("import \"damaged.fret\" as alias{i}\n"));
                }
            }
            _ => unreachable!(),
        }
        fs::write(root.join("entry.fret"), entry).unwrap();
        let output = fret(root, &["check", "entry.fret", "--format=json"]);
        assert!(!output.status.success());
        let items = diagnostics(&output);
        assert_eq!(items.len(), 2, "{items:?}");
        assert!(
            items
                .iter()
                .any(|item| item["code"] == "syntax.unsupported-grammar-revision")
        );
        assert!(
            items.iter().any(|item| item["message"]
                .as_str()
                .unwrap()
                .contains(&format!("import {limit}"))),
            "{items:?}"
        );
    }
}

fn minimal_skin(docs: &str) -> Option<&str> {
    let (_, block) = docs.split_once("## Minimal Skin\n\n```fret\n")?;
    block.split_once("```").map(|(source, _)| source)
}

#[test]
fn fix_uses_precise_versioned_byte_edits_and_rechecks_the_compiler() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("entry.fret");
    let original = "@fret(1)\ntemplate Entry { toggle { value: true; /* 🦊 */ text @part(trigge) { value: \"Relay\"; } } }\n";
    fs::write(&path, original).unwrap();
    let output = fret(temp.path(), &["check", "entry.fret", "--format=json"]);
    assert!(!output.status.success());
    let items = diagnostics(&output);
    let item = items
        .iter()
        .find(|item| item["code"] == "descriptor.unknown-part")
        .unwrap();
    assert_eq!(item["uri"], "entry.fret");
    assert_eq!(item["severity"], "error");
    assert_eq!(item["version"], fret_tooling::sha256(original.as_bytes()));
    let span = &item["span"];
    assert_eq!(
        &original[span["start"].as_u64().unwrap() as usize..span["end"].as_u64().unwrap() as usize],
        "trigge"
    );
    assert_eq!(item["edits"][0]["replacement"], "trigger");

    let output = fret(
        temp.path(),
        &[
            "check",
            "entry.fret",
            "--fix",
            "--deny-warnings",
            "--format=json",
        ],
    );
    assert_success(&output);
    assert!(diagnostics(&output).is_empty());
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        original.replace("@part(trigge)", "@part(trigger)")
    );
}

#[test]
fn fix_leaves_the_original_source_when_the_candidate_does_not_compile() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("entry.fret");
    let original = "@fret(1)\ntemplate Entry { toggle { value: true; text @part(trigge) { value: \"Relay\"; } } box { bogus: true; } }\n";
    fs::write(&path, original).unwrap();

    let output = fret(
        temp.path(),
        &["check", "entry.fret", "--fix", "--format=json"],
    );
    assert!(!output.status.success());
    let items = diagnostics(&output);
    assert!(
        items
            .iter()
            .any(|item| item["code"] == "descriptor.unknown-part"
                && !item["edits"].as_array().unwrap().is_empty()),
        "{items:?}"
    );
    assert_eq!(
        items[0]["version"],
        fret_tooling::sha256(original.as_bytes())
    );
    assert_eq!(fs::read_to_string(path).unwrap(), original);
}

#[test]
fn syntax_errors_and_property_hints_do_not_rewrite_source() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("entry.fret");
    for (text, code, hints) in [
        (
            "@fret(1)\nstyle (.box > text) { width: 1px; }\n",
            "syntax.unexpected-token",
            &[][..],
        ),
        (
            "@fret(1)\n\ntemplate Entry {\n    box {\n        pointer-events: \"none\"\n    }\n}\n",
            "E021_UNKNOWN_PROP",
            &["pointer-filter"],
        ),
        (
            "@fret(1)\n\ntemplate Entry {\n    box {\n        overflow: \"hidden\"\n    }\n}\n",
            "E021_UNKNOWN_PROP",
            &["clip-children"],
        ),
        (
            "@fret(1)\n\ntemplate Entry {\n    box {\n        align-items: \"bottom-left\"\n    }\n}\n",
            "E012_INVALID_ENUM",
            &["end", "baseline"],
        ),
        (
            "@fret(1)\ntemplate Entry { box { width: 16p; } }\n",
            "syntax.invalid-number-suffix",
            &[],
        ),
        (
            "@fret(1)\n\ntemplate Entry {\n    text {\n        font-siz: \"not a length\"\n    }\n}\n",
            "E021_UNKNOWN_PROP",
            &["did you mean `font-size`?"],
        ),
    ] {
        fs::write(&path, text).unwrap();
        let output = fret(
            temp.path(),
            &["check", "entry.fret", "--fix", "--format=compact"],
        );
        assert!(!output.status.success(), "{text}");
        let compact = std::str::from_utf8(&output.stdout).unwrap();
        assert!(
            compact.lines().all(|line| line.starts_with("entry.fret:"))
                && !compact.contains('\x1b'),
            "{compact}"
        );
        assert!(compact.contains(code), "{compact}");
        for hint in hints {
            assert!(compact.contains(hint), "{compact}");
        }
        assert_eq!(fs::read_to_string(&path).unwrap(), text);
    }
}

#[test]
fn check_and_fmt_report_the_same_unsupported_revision_code() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("entry.fret");
    let source = "@fret(999999999999999999999999)\nfuture [item { here }]\n";
    fs::write(&path, source).unwrap();
    let code = "syntax.unsupported-grammar-revision";

    let checked = fret(temp.path(), &["check", "entry.fret", "--format=json"]);
    assert!(!checked.status.success());
    let items = diagnostics(&checked);
    assert!(items.iter().any(|item| item["code"] == code), "{items:?}");

    let formatted = fret(temp.path(), &["fmt", "entry.fret"]);
    assert!(!formatted.status.success());
    assert!(String::from_utf8_lossy(&formatted.stderr).contains(code));
    assert_eq!(fs::read_to_string(path).unwrap(), source);
}

#[test]
fn skin_lints_use_the_controller_contract_and_keep_working_drag_editors() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("entry.fret");
    fs::write(
        &path,
        r#"@fret(1)
style (.option:focus-visible:not(:disabled)) { opacity: 0.6; }
style (.number:indeterminate) { opacity: 0.5; }
template Entry {
    box {
        select {
            button @part(trigger) { label: "Choose"; }
            box @part(content) { text @part(option) { class: "option"; value: "One"; item-key: "one"; } }
        }
        tabs { on close(request) => emit close_tab(request.key); button @part(tab) { item-key: "one"; label: "One"; } }
        drag_number { box @part(input); }
        drag_number { text @part(input) { class: "number"; } }
        drag_number { text &plain_text @part(input); }
    }
}
action close_tab(Value) = "close-tab"
"#,
    )
    .unwrap();
    let output = fret(
        temp.path(),
        &["check", "entry.fret", "--deny-warnings", "--format=json"],
    );
    assert!(!output.status.success());
    let items = diagnostics(&output);
    let codes: Vec<_> = items
        .iter()
        .map(|item| item["code"].as_str().unwrap())
        .collect();
    assert_eq!(
        codes,
        [
            "W101_UNSTYLED_CONTROL_STATE",
            "W103_CONTROL_PART_AFFORDANCE",
        ]
    );
    assert_eq!(
        items[0]["fix"],
        "use `.option[data-active=\"true\"]:not(:disabled)`"
    );
    assert!(items[1]["fix"].as_str().unwrap().contains("placeholder"));
    assert!(
        items
            .iter()
            .all(|item| item["edits"].as_array().unwrap().is_empty())
    );
}

#[test]
fn select_focus_lint_checks_styles_visible_to_the_option() {
    let temp = tempfile::tempdir().unwrap();
    fs::write(
        temp.path().join("entry.fret"),
        r#"@fret(1)
import "skin.fret"
style (.option:focus-visible) { opacity: 0.3; }
style (.option[data-active="true"]) { opacity: 0.5; }
template Entry { Skin(); }
"#,
    )
    .unwrap();
    let skin = temp.path().join("skin.fret");
    let source = r#"@fret(1)
import "style.fret"
style (.option:not(:focus-visible)) { opacity: 0.2; }
export template Skin {
    select {
        button @part(trigger) { label: "Choose"; }
        box @part(content) { text @part(option) { class: "option"; value: "One"; item-key: "one"; } }
    }
}
"#;
    let rules = temp.path().join("style.fret");
    fs::write(&rules, "@fret(1)\n// shared rules\n").unwrap();
    fs::write(&skin, source).unwrap();
    let check = || fret(temp.path(), &["check", "entry.fret", "--format=json"]);
    let focus_warnings = |output: &Output| {
        diagnostics(output)
            .into_iter()
            .filter(|item| item["code"] == "W101_UNSTYLED_CONTROL_STATE")
            .collect::<Vec<_>>()
    };
    let output = check();
    assert_success(&output);
    assert!(
        focus_warnings(&output).is_empty(),
        "{:?}",
        diagnostics(&output)
    );

    fs::write(
        &rules,
        "@fret(1)\nexport style (.option:focus-visible) { opacity: 0.5; }\n",
    )
    .unwrap();
    let output = check();
    assert_success(&output);
    let items = focus_warnings(&output);
    assert_eq!(items.len(), 1, "{items:?}");
    assert_eq!(items[0]["uri"], "style.fret");

    let active = r#"style (.option[data-active="true"]) { opacity: 0.5; }"#;
    fs::write(&skin, format!("{source}\n{active}\n")).unwrap();
    let output = check();
    assert_success(&output);
    assert!(
        focus_warnings(&output).is_empty(),
        "{:?}",
        diagnostics(&output)
    );
}

#[test]
fn tree_row_rename_reports_a_write_bound_editor() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("entry.fret");
    let source = r#"@fret(1)

extern caption: String = "caption"
template Row {
    box @part(item) {
        text_input @part(input) {
            value <=> caption
        }
    }
}
template Entry {
    tree_view {
        row-template: "Row"
        scroll_view {
            scroll-axis: "vertical"
            host_slot &rows @part(content) { key: "rows" }
        }
    }
}
"#;
    fs::write(&path, source).unwrap();
    let check = || {
        fret(
            temp.path(),
            &["check", "entry.fret", "--entry", "Entry", "--format=json"],
        )
    };
    let output = check();
    assert_success(&output);
    let items = diagnostics(&output);
    assert_eq!(items.len(), 1, "{items:?}");
    assert_eq!(items[0]["code"], "W103_CONTROL_PART_AFFORDANCE");
    assert!(items[0]["fix"].as_str().unwrap().contains("bind:value"));

    fs::write(path, source.replace("value <=> caption", "value: caption")).unwrap();
    let output = check();
    assert_success(&output);
    assert!(
        diagnostics(&output).is_empty(),
        "{:?}",
        diagnostics(&output)
    );
}

#[test]
fn docs_and_fmt_use_the_compiler_contract() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("entry.fret");
    fs::write(&path, "// authored\n@fret(1)\nextern readonly name: String\ntemplate Entry { text { value: name; } /* keep */ }\n").unwrap();
    assert!(
        !fret(temp.path(), &["fmt", "entry.fret", "--check"])
            .status
            .success()
    );
    assert_success(&fret(temp.path(), &["fmt", "entry.fret"]));
    let formatted = fs::read_to_string(&path).unwrap();
    assert!(formatted.contains("// authored") && formatted.contains("/* keep */"));
    assert_success(&fret(temp.path(), &["fmt", "entry.fret", "--check"]));
    let docs = fret(temp.path(), &["docs", "name", "--entry", "entry.fret"]);
    assert_success(&docs);
    assert_eq!(
        String::from_utf8_lossy(&docs.stdout),
        "extern name: String (read-only)\n"
    );
    let docs = fret(temp.path(), &["docs", "select"]);
    assert_success(&docs);
    let docs = String::from_utf8_lossy(&docs.stdout);
    assert!(docs.contains("data-active") && docs.contains("## Outputs"));
    fs::write(temp.path().join("skin.fret"), minimal_skin(&docs).unwrap()).unwrap();
    assert_success(&fret(
        temp.path(),
        &["check", "skin.fret", "--deny-warnings"],
    ));
}

#[test]
fn docs_show_examples_from_the_original_story_helper() {
    let temp = tempfile::tempdir().unwrap();
    for (symbol, title, file, template, usage, source) in [
        (
            "Drawer",
            "Control craft and overlays",
            "_craft_page.fret",
            "CraftPage",
            "Drawer &bottom_drawer(",
            include_str!("../../../../registries/stories/app/_craft_page.fret"),
        ),
        (
            "DataGrid",
            "Exports and preview assets",
            "_collections_page.fret",
            "CollectionsPage",
            "DataGrid &preview_grid(",
            include_str!("../../../../registries/stories/app/_collections_page.fret"),
        ),
    ] {
        let output = fret(temp.path(), &["docs", symbol]);
        assert_success(&output);
        let docs = std::str::from_utf8(&output.stdout).unwrap();
        let heading = format!("{title} (@fret-ui/stories/app/{file})\n\n```fret\n");
        let (_, example) = docs.split_once(&heading).expect(docs);
        let (snippet, _) = example.split_once("\n```").unwrap();
        assert!(snippet.starts_with(&format!("export template {template} {{")));
        assert!(snippet.contains(usage), "{snippet}");
        assert!(source.contains(snippet), "{snippet}");
    }
}

#[test]
fn docs_and_check_index_module_exports_visible_through_an_import_alias() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    for (path, source) in [
        (
            "entry.fret",
            "@fret(1)\nimport \"barrel.fret\" as ui\ntemplate Main { box }\n",
        ),
        (
            "barrel.fret",
            "@fret(1)\nexport import \"helpers.fret\"\nimport \"internal.fret\" as internal\n",
        ),
        (
            "internal.fret",
            "@fret(1)\nexport enum TransitiveOnly { Idle }\n",
        ),
        (
            "helpers.fret",
            r#"@fret(1)
export enum CaptionMode { Quiet, Named(String) }
export struct CaptionSpec { text: String = "Ready" }
struct PrivateSpec { text: String }
export theme caption_palette @theme(palette: "light") {
    @tokens { shade: #123 }
}
export keyframes caption_enter {
    from { opacity: 0 }
    to { opacity: 1 }
}
keyframes private_motion {
    from { opacity: 1 }
    to { opacity: 0 }
}
"#,
        ),
    ] {
        fs::write(root.join(path), source).unwrap();
    }

    let checked = fret(root, &["check", "entry.fret", "--schema-json"]);
    assert_success(&checked);
    let schema: Value = serde_json::from_slice(&checked.stdout).unwrap();
    assert_eq!(schema["schema_version"], 1);
    let docs = |name| {
        let output = fret(root, &["docs", name, "--entry", "entry.fret"]);
        assert_success(&output);
        serde_json::from_slice::<Vec<Value>>(&output.stdout).unwrap()
    };
    for (group, name) in [
        ("types", "ui::CaptionMode"),
        ("types", "ui::CaptionSpec"),
        ("themes", "ui::caption_palette"),
        ("keyframes", "ui::caption_enter"),
    ] {
        let entry = schema[group]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["name"] == name)
            .unwrap();
        assert_eq!(entry["source_uri"], "helpers.fret");
        assert_eq!(entry["namespace"], "ui");
        assert_eq!(entry["exported"], true);
        assert_eq!(docs(name), vec![entry.clone()]);
    }
    let modes = docs("CaptionMode");
    assert_eq!(modes[0]["kind"], "enum");
    assert_eq!(modes[0]["members"][1]["type"], "String");
    assert_eq!(
        docs("CaptionSpec")[0]["members"][0]["default"]["value"],
        "Ready"
    );
    assert_eq!(schema["themes"][0]["color_scheme"], "light");
    assert_eq!(schema["keyframes"][0]["frames"][1]["offset"], 1.0);
    for name in [
        "ui::PrivateSpec",
        "ui::private_motion",
        "ui::internal::TransitiveOnly",
    ] {
        let output = fret(root, &["docs", name, "--entry", "entry.fret"]);
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("unknown symbol"));
    }
    assert_eq!(schema["types"].as_array().unwrap().len(), 2);
    assert_eq!(schema["keyframes"].as_array().unwrap().len(), 1);
}

#[test]
fn every_documented_control_skin_passes_check_and_cpu_preview() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("skin.fret");
    fs::write(&path, "@fret(1)\n\ntemplate Skin {\n    box\n}\n").unwrap();
    let output = fret(temp.path(), &["check", "skin.fret", "--schema-json"]);
    assert_success(&output);
    let schema: Value = serde_json::from_slice(&output.stdout).unwrap();
    let tags: Vec<&str> = schema["tags"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tag| tag["name"].as_str().unwrap())
        .collect();
    let next = AtomicUsize::new(0);
    let checked = AtomicUsize::new(0);
    let workers = std::thread::available_parallelism()
        .map_or(4, |count| count.get().min(8))
        .min(tags.len().max(1));
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                while let Some((index, tag)) = {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    tags.get(index).map(|&tag| (index, tag))
                } {
                    let work = temp.path().join(format!("tag_{index}"));
                    fs::create_dir_all(&work).unwrap();
                    let docs = fret(&work, &["docs", tag]);
                    assert_success(&docs);
                    let docs = std::str::from_utf8(&docs.stdout).unwrap();
                    let Some(source) = minimal_skin(docs) else {
                        continue;
                    };
                    let skin = work.join("skin.fret");
                    fs::write(&skin, source).unwrap();
                    for args in [
                        &["check", "skin.fret"][..],
                        &[
                            "preview",
                            "skin.fret",
                            "--entry",
                            "MinimalSkin",
                            "--format=json",
                            "--size",
                            "240x180",
                        ][..],
                    ] {
                        let output = fret(&work, args);
                        assert!(
                            output.status.success(),
                            "{tag}: {source}\n{}\n{}",
                            String::from_utf8_lossy(&output.stdout),
                            String::from_utf8_lossy(&output.stderr)
                        );
                        if args[0] == "preview" {
                            let report: Value = serde_json::from_slice(&output.stdout).unwrap();
                            assert_eq!(report["phases"]["mount"], "passed", "{tag}: {report}");
                            assert!(
                                matches!(
                                    report["phases"]["pixels"].as_str(),
                                    Some("passed" | "limited")
                                ),
                                "{tag}: {report}"
                            );
                        }
                    }
                    checked.fetch_add(1, Ordering::Relaxed);
                }
            });
        }
    });
    assert!(checked.load(Ordering::Relaxed) >= fret_base::CONTROL_TAGS.len());
}

#[test]
fn ineffective_scroll_warning_is_advisory_unless_denied() {
    let temp = tempfile::tempdir().unwrap();
    let source = "@fret(1)\ntemplate Main {\n    box { overscroll-behavior: \"contain\"; }\n}\n";
    fs::write(temp.path().join("entry.fret"), source).unwrap();
    let args = ["check", "entry.fret", "--format=json"];
    let output = fret(temp.path(), &args);
    assert_success(&output);
    let items = diagnostics(&output);
    assert_eq!(items.len(), 1, "{items:?}");
    assert_eq!(items[0]["code"], "W104_INEFFECTIVE_SCROLL_PROP");
    assert_eq!(items[0]["severity"], "warning");
    assert_eq!(
        items[0]["span"],
        serde_json::json!({"start": 56, "end": 65})
    );
    assert_eq!(
        items[0]["fix"],
        "switch the container to scroll_view or remove the no-op scroll property"
    );

    let denied = fret(temp.path(), &[&args[..], &["--deny-warnings"]].concat());
    assert!(!denied.status.success());
    assert_eq!(diagnostics(&denied), items);
}
