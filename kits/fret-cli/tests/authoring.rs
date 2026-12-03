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
fn fix_uses_precise_versioned_byte_edits_and_rechecks_the_compiler() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("entry.fret");
    let original =
        "// 🦊\ntemplate Entry { box aria-hidden=false bg=#18181b flex-wrap=no-wrap; }\n";
    fs::write(&path, original).unwrap();
    let output = fret(temp.path(), &["check", "entry.fret", "--format=json"]);
    assert!(!output.status.success());
    let items = diagnostics(&output);
    assert_eq!(items[0]["code"], "E001_KDL_BARE_BOOL");
    assert_eq!(items[0]["uri"], "entry.fret");
    assert_eq!(items[0]["severity"], "error");
    assert_eq!(
        items[0]["version"],
        fret_tooling::sha256(original.as_bytes())
    );
    let span = &items[0]["span"];
    assert_eq!(
        &original[span["start"].as_u64().unwrap() as usize..span["end"].as_u64().unwrap() as usize],
        "false"
    );
    assert_eq!(items[0]["edits"][0]["replacement"], "#false");
    assert_eq!(items[1]["code"], "E002_KDL_HEX_COLOR");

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
        "// 🦊\ntemplate Entry { box aria-hidden=#false bg=\"#18181b\" flex-wrap=nowrap; }\n"
    );
}

#[test]
fn fix_leaves_the_original_source_when_the_candidate_does_not_compile() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("entry.fret");
    let original = "template true { box aria-hidden=false; }\n";
    fs::write(&path, original).unwrap();

    let output = fret(
        temp.path(),
        &["check", "entry.fret", "--fix", "--format=json"],
    );
    assert!(!output.status.success());
    let items = diagnostics(&output);
    assert_eq!(items[0]["code"], "E001_KDL_BARE_BOOL");
    assert_eq!(
        items[0]["version"],
        fret_tooling::sha256(original.as_bytes())
    );
    assert_eq!(fs::read_to_string(path).unwrap(), original);
}

#[test]
fn css_hints_are_compact_and_are_not_applied_as_source_edits() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("entry.fret");
    for (text, code, hints) in [
        (
            "style \".box > text\" { width 1; }\n",
            "E031_DISALLOWED_CSS_COMBINATOR",
            &["provide", "consume", ":checked", "data-*", "ControlSpec"][..],
        ),
        (
            "style \".box + text\" { width 1; }\n",
            "E031_DISALLOWED_CSS_COMBINATOR",
            &["provide", "consume", ":checked", "data-*", "ControlSpec"],
        ),
        (
            "style \".box ~ text\" { width 1; }\n",
            "E031_DISALLOWED_CSS_COMBINATOR",
            &["provide", "consume", ":checked", "data-*", "ControlSpec"],
        ),
        (
            "style \".box::before\" { width 1; }\n",
            "E031_DISALLOWED_CSS_COMBINATOR",
            &["authored node"],
        ),
        (
            "template Entry { box pointer-events=none; }\n",
            "E021_UNKNOWN_PROP",
            &["pointer-filter"],
        ),
        (
            "template Entry { box overflow=hidden; }\n",
            "E021_UNKNOWN_PROP",
            &["clip-children #true"],
        ),
        (
            "template Entry { box align-items=bottom-left; }\n",
            "E012_INVALID_ENUM",
            &["end", "baseline"],
        ),
        (
            "template Entry { box width=16px; }\n",
            "E003_KDL_UNIT",
            &["use `16`", "\"16px\""],
        ),
        (
            "template Entry { text font-siz=10; }\n",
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
        assert_eq!(compact.lines().count(), 1, "{compact}");
        assert!(
            compact.starts_with("entry.fret:1:") && !compact.contains('\x1b'),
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
fn skin_lints_use_the_controller_contract_and_keep_working_drag_editors() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("entry.fret");
    fs::write(
        &path,
        r#"
style "::part(option):focus-visible:not(:disabled)" { width 60; }
style ".number:indeterminate" { opacity 0.5; }
template Entry {
    box {
        select {
            button part=trigger label="Choose"
            box part=content { text "One" part=option item-key=one; }
        }
        tabs on-close=close-tab { button part=tab item-key=one label="One"; }
        drag_number { box part=input; }
        drag_number { text part=input class=number; }
        drag_number { text part=input id=plain-text; }
    }
}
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
        "use `::part(option)[data-active=\"true\"]:not(:disabled)`"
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
        r#"
import "skin.fret"
style "::part(option):focus-visible" { opacity 0.3; }
style "::part(option)[data-active='true']" { opacity 0.5; }
template Entry { use Skin; }
"#,
    )
    .unwrap();
    let skin = temp.path().join("skin.fret");
    let source = r#"
import "style.fret"
style "::part(option):not(:focus-visible)" { opacity 0.2; }
export template Skin {
    select {
        button part=trigger label="Choose"
        box part=content { text "One" part=option item-key=one; }
    }
}
"#;
    let rules = temp.path().join("style.fret");
    fs::write(&rules, "// shared rules\n").unwrap();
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
        "export style \"::part(option):focus-visible\" { opacity 0.5; }\n",
    )
    .unwrap();
    let output = check();
    assert_success(&output);
    let items = focus_warnings(&output);
    assert_eq!(items.len(), 1, "{items:?}");
    assert_eq!(items[0]["uri"], "style.fret");

    let active = r#"style "::part(option)[data-active='true']" { opacity 0.5; }"#;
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
    let source = r#"
extern caption string
template Row {
    box part=item {
        text_input part=input bind:value="{caption}"
    }
}
template Entry {
    tree_view row-template=Row {
        scroll_view scroll-axis=vertical { host_slot id=rows part=content; }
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

    fs::write(path, source.replace("bind:value", "value")).unwrap();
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
    fs::write(&path, "// authored\nextern name string read-only=#true\ntemplate Entry { text value=\"{name}\" /- height=900; /* keep */ }\n").unwrap();
    assert!(
        !fret(temp.path(), &["fmt", "entry.fret", "--check"])
            .status
            .success()
    );
    assert_success(&fret(temp.path(), &["fmt", "entry.fret"]));
    let formatted = fs::read_to_string(&path).unwrap();
    assert!(
        formatted.contains("// authored")
            && formatted.contains("/- height=900")
            && formatted.contains("/* keep */")
    );
    assert_success(&fret(temp.path(), &["fmt", "entry.fret", "--check"]));
    let docs = fret(temp.path(), &["docs", "name", "--entry", "entry.fret"]);
    assert_success(&docs);
    assert_eq!(
        String::from_utf8_lossy(&docs.stdout),
        "extern name: string (read-only)\n"
    );
    let docs = fret(temp.path(), &["docs", "select"]);
    assert_success(&docs);
    let docs = String::from_utf8_lossy(&docs.stdout);
    assert!(docs.contains("data-active") && docs.contains("Projected states"));
    fs::write(
        temp.path().join("skin.fret"),
        docs.split_once("Minimal skin\n\n").unwrap().1,
    )
    .unwrap();
    assert_success(&fret(
        temp.path(),
        &["check", "skin.fret", "--deny-warnings"],
    ));
}

#[test]
fn every_documented_control_skin_passes_check_and_cpu_preview() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("skin.fret");
    fs::write(&path, "template Skin { box; }\n").unwrap();
    let output = fret(temp.path(), &["check", "skin.fret", "--schema-json"]);
    assert_success(&output);
    let schema: Value = serde_json::from_slice(&output.stdout).unwrap();
    let mut checked = 0;
    for tag in schema["tags"].as_array().unwrap() {
        let tag = tag["name"].as_str().unwrap();
        let docs = fret(temp.path(), &["docs", tag]);
        assert_success(&docs);
        let docs = std::str::from_utf8(&docs.stdout).unwrap();
        let Some((_, source)) = docs.split_once("Minimal skin\n\n") else {
            continue;
        };
        fs::write(&path, source).unwrap();
        for args in [
            &["check", "skin.fret", "--deny-warnings"][..],
            &[
                "preview",
                "skin.fret",
                "--entry",
                "Skin",
                "--check",
                "--size",
                "240x180",
            ][..],
        ] {
            let output = fret(temp.path(), args);
            assert!(
                output.status.success(),
                "{tag}: {source}\n{}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }
        checked += 1;
    }
    assert!(checked >= fret_base::CONTROL_TAGS.len());
}
