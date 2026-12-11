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
    let second = "@fret(1)\nexport component Child() { row(bg: #bogus) }\n";
    for (path, source) in [
        (
            "entry.fret",
            "@fret(1)\nimport \"./first.fret\" as first\nimport \"./nested/bridge.fret\" as bridge\nimport \"./first.fret\" as again\n",
        ),
        ("first.fret", first),
        ("nested/bridge.fret", "@fret(1)\nimport \"./second.fret\"\n"),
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
        (
            "nested/second.fret",
            "syntax.invalid-color",
            second,
            "#bogus",
        ),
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
        ("missing.fret", "source module `missing.fret` is missing"),
        ("invalid-utf8.fret", "source contains invalid UTF-8"),
    ] {
        fs::write(
            root.join("entry.fret"),
            format!("@fret(1)\nimport \"./damaged.fret\"\nimport \"./{import}\"\n"),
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
fn check_keeps_the_source_file_limit_during_syntax_recovery() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    fs::write(root.join("damaged.fret"), "@fret(9)\n").unwrap();
    let mut entry = "@fret(1)\nimport \"./damaged.fret\"\n".to_owned();
    for index in 0..256 {
        let file = format!("node_{index}.fret");
        fs::write(root.join(&file), "@fret(1)\n").unwrap();
        entry.push_str(&format!("import \"./{file}\"\n"));
    }
    fs::write(root.join("entry.fret"), entry).unwrap();
    let output = fret(root, &["check", "entry.fret", "--format=json"]);
    assert!(!output.status.success());
    let items = diagnostics(&output);
    assert_eq!(items.len(), 2, "{items:?}");
    assert_eq!(items[0]["code"], "syntax.unsupported-grammar-revision");
    assert_eq!(items[1]["message"], "source file limit exceeded");
}

fn minimal_skin(docs: &str) -> Option<&str> {
    let (_, block) = docs.split_once("## Minimal Skin\n\n```fret\n")?;
    block.split_once("```").map(|(source, _)| source)
}

#[test]
fn fix_uses_precise_versioned_byte_edits_and_rechecks_the_compiler() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("entry.fret");
    let original = "@fret(1)\nexport component Entry() wraps headless::Toggle { row() { /* 🦊 */ row() as part trigge {} } }\n";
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
        original.replace("as part trigge", "as part trigger")
    );
}

#[test]
fn fix_leaves_the_original_source_when_the_candidate_does_not_compile() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("entry.fret");
    let original = "@fret(1)\nexport component Entry() wraps headless::Toggle { row(bogus: true) { row() as part trigge {} } }\n";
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
            "@fret(1)\nexport component Entry() { row(bg: #oops) }\n",
            "syntax.invalid-color",
            &[][..],
        ),
        (
            "@fret(1)\nexport component Entry() { row(w: 32) }\n",
            "E205",
            &["expression type"],
        ),
        (
            "@fret(1)\nexport component Entry() { row(w: 16p) }\n",
            "syntax.invalid-number-suffix",
            &[],
        ),
        (
            "@fret(1)\nexport component Entry() { text(\"Sample\", font_siz: \"not a length\") }\n",
            "descriptor.unknown-property",
            &["font_size"],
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
fn check_rejects_a_future_revision_and_fmt_preserves_it() {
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
    assert_success(&formatted);
    assert_eq!(fs::read_to_string(path).unwrap(), source);
}

#[test]
fn typed_skins_use_the_controller_part_and_key_contracts() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("entry.fret");
    fs::write(
        &path,
        r#"@fret(1)
skin OptionPaint {
    when .active && !.disabled { opacity: 0.6 }
}
export component Entry() wraps headless::Select {
    col {
        row() as part trigger { text("Choose") }
        col() as part content {
            text("One", item_key: "one", skin: OptionPaint) as part option
        }
    }
}
"#,
    )
    .unwrap();
    let args = ["check", "entry.fret", "--deny-warnings", "--format=json"];
    assert_success(&fret(temp.path(), &args));
    let source = fs::read_to_string(&path).unwrap();
    fs::write(&path, source.replace("as part option", "as part optio")).unwrap();
    let output = fret(temp.path(), &args);
    assert!(!output.status.success());
    let items = diagnostics(&output);
    assert!(
        items.iter().any(|item| {
            item["code"] == "descriptor.unknown-part" && item["edits"][0]["replacement"] == "option"
        }),
        "{items:?}"
    );
    fs::write(&path, source.replace("item_key: \"one\", ", "")).unwrap();
    let output = fret(temp.path(), &args);
    assert!(!output.status.success());
    assert!(
        diagnostics(&output)
            .iter()
            .any(|item| { item["message"].as_str().unwrap().contains("item_key") }),
        "{output:?}"
    );
}

#[test]
fn select_option_skin_is_resolved_in_the_declaring_module() {
    let temp = tempfile::tempdir().unwrap();
    fs::write(
        temp.path().join("entry.fret"),
        r#"@fret(1)
import "./skin.fret"
skin OptionPaint { when .focus_visible { opacity: 0.3 } }
export component Entry() { SelectSkin() }
"#,
    )
    .unwrap();
    let skin = temp.path().join("skin.fret");
    let source = r#"@fret(1)
export component SelectSkin() wraps headless::Select {
    col {
        row() as part trigger { text("Choose") }
        col() as part content {
            text("One", item_key: "one", skin: OptionPaint) as part option
        }
    }
}
"#;
    let rules = temp.path().join("style.fret");
    fs::write(&skin, source).unwrap();
    let check = || fret(temp.path(), &["check", "entry.fret", "--format=json"]);
    let output = check();
    assert!(!output.status.success());
    let items = diagnostics(&output);
    assert!(
        items.iter().any(|item| {
            item["uri"] == "skin.fret"
                && item["severity"] == "error"
                && item["message"].as_str().unwrap().contains("OptionPaint")
        }),
        "{items:?}"
    );
    fs::write(
        &rules,
        "@fret(1)\nexport skin OptionPaint { when .active && !.disabled { opacity: 0.5 } }\n",
    )
    .unwrap();
    fs::write(
        &skin,
        source.replacen(
            "@fret(1)\n",
            "@fret(1)\nimport { OptionPaint } from \"./style.fret\"\n",
            1,
        ),
    )
    .unwrap();
    let output = check();
    assert_success(&output);
    assert!(diagnostics(&output).is_empty());
}

#[test]
fn tree_row_rename_rejects_writes_through_a_read_only_extern() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("entry.fret");
    let source = r#"@fret(1)

extern readonly caption: String = "caption"
component Row() {
    text_input(value <=> caption, a11y_label: "Object name") as export part input
}
export component Entry() wraps headless::TreeView {
    col(row_template: "Row") {
        scroll_view(axis: .y, h: 120px) {
            host_slot &rows(key: "rows") as part content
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
    assert!(!output.status.success());
    let items = diagnostics(&output);
    assert!(
        items.iter().any(|item| {
            item["severity"] == "error" && item["message"].as_str().unwrap().contains("caption")
        }),
        "{items:?}"
    );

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
    let original = "// authored\n@fret(1)\nextern readonly name: String\nexport component Entry() { text(name) /* keep */ }\n";
    fs::write(&path, original).unwrap();
    assert!(
        !fret(temp.path(), &["fmt", "entry.fret", "--check"])
            .status
            .success()
    );
    assert_success(&fret(temp.path(), &["fmt", "entry.fret"]));
    let formatted = fs::read_to_string(&path).unwrap();
    assert_eq!(formatted, fret_tooling::format_source(original).unwrap());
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
            include_str!("../../../../registries/stories/src/app/_craft_page.fret"),
        ),
        (
            "DataGrid",
            "Exports and preview assets",
            "_collections_page.fret",
            "CollectionsPage",
            "DataGrid &preview_grid(",
            include_str!("../../../../registries/stories/src/app/_collections_page.fret"),
        ),
    ] {
        let output = fret(temp.path(), &["docs", symbol]);
        assert_success(&output);
        let docs = std::str::from_utf8(&output.stdout).unwrap();
        let heading = format!("{title} (@fret_ui/stories/src/app/{file})\n\n```fret\n");
        let (_, example) = docs.split_once(&heading).expect(docs);
        let (snippet, _) = example.split_once("\n```").unwrap();
        assert!(snippet.starts_with(&format!("export component {template}(")));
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
            "@fret(1)\nimport \"./barrel.fret\" as ui\nexport component Main() { row() }\n",
        ),
        (
            "barrel.fret",
            "@fret(1)\nexport import \"./helpers.fret\"\nimport \"./internal.fret\" as internal\n",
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
export tokens Captions as caption { shade: Color = #123 }
export theme caption_palette for Captions {
    shade = #eee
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
        "\"Ready\""
    );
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
    fs::write(&path, "@fret(1)\n\nexport component Skin() {\n    box\n}\n").unwrap();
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
                    let source = minimal_skin(docs).unwrap_or_else(|| panic!("{tag}: {docs}"));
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
    assert_eq!(checked.load(Ordering::Relaxed), tags.len());
}

#[test]
fn unbounded_scroll_warning_is_advisory_unless_denied() {
    let temp = tempfile::tempdir().unwrap();
    fs::create_dir(temp.path().join("src")).unwrap();
    fs::write(
        temp.path().join("fret.toml"),
        r#"[package]
name = "scroll_test"
version = "1.0.0"
role = "app"
entry = "src/entry.fret"
[lints]
unbounded_scroll_viewport = "warn"
"#,
    )
    .unwrap();
    let source = "@fret(1)\nexport component Main() { col(h: .fit) { scroll_view { row } } }\n";
    fs::write(temp.path().join("src/entry.fret"), source).unwrap();
    let args = ["check", "src/entry.fret", "--format=json"];
    let output = fret(temp.path(), &args);
    assert_success(&output);
    let items = diagnostics(&output);
    assert_eq!(items.len(), 1, "{items:?}");
    assert_eq!(items[0]["code"], "unbounded_scroll_viewport");
    assert_eq!(items[0]["severity"], "warning");
    let span = items[0]["span"]["start"].as_u64().unwrap() as usize
        ..items[0]["span"]["end"].as_u64().unwrap() as usize;
    assert!(source[span].contains("scroll_view"), "{items:?}");

    let denied = fret(temp.path(), &[&args[..], &["--deny-warnings"]].concat());
    assert!(!denied.status.success());
    assert_eq!(diagnostics(&denied), items);
}
