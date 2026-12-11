use std::{fs, path::Path, process::Command};

use fret_tooling::{
    DocumentIndex, Severity,
    catalog::{TagScope, standard_descriptor_catalog},
    source_diagnostics,
};
use serde_json::Value;

const NAMING_SOURCE: &str = "@fret(1)\nexport enum Direction { Self, Other }\naction choose(Direction)\ncomponent UIButton() { let value = 0; box }\n";

fn fret(args: &[&str]) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_fret"))
        .current_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn builtin_docs_show_the_canonical_story_source() {
    let docs = fret(&["docs", "number_field"]);
    assert!(docs.contains("@fret_ui/stories/src/app/workspace.fret"));
    let source = include_str!("../../../../registries/stories/src/app/workspace.fret");
    let snippet = docs
        .split_once("```fret\n")
        .unwrap()
        .1
        .split_once("\n```")
        .unwrap()
        .0;
    assert!(snippet.contains("NumberField(") || snippet.contains("NumberField &"));
    assert!(source.contains(snippet));
    let unknown = Command::new(env!("CARGO_BIN_EXE_fret"))
        .args(["docs", "missing::NumberField"])
        .output()
        .unwrap();
    assert!(!unknown.status.success());
}

#[test]
fn fmt_output_replaces_a_file_without_truncating_its_other_links() {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("main.fret");
    let output = root.path().join("out.fret");
    let other = root.path().join("previous.fret");
    let original = "@fret(1)\nexport component Main(){row()}\n";
    fs::write(&source, original).unwrap();
    fs::write(&output, "previous output").unwrap();
    fs::hard_link(&output, &other).unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_fret"))
        .current_dir(root.path())
        .args(["fmt", "main.fret", "--output", "out.fret"])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    assert_eq!(fs::read_to_string(source).unwrap(), original);
    assert_eq!(fs::read_to_string(other).unwrap(), "previous output");
    assert_eq!(
        fs::read_to_string(output).unwrap(),
        fret_tooling::format_source(original).unwrap()
    );
}

#[test]
fn disk_and_package_entries_have_the_same_identity() {
    let root = tempfile::tempdir().unwrap();
    let app = root.path().join("app");
    fs::create_dir_all(app.join("src")).unwrap();
    fs::write(
        app.join("fret.toml"),
        "[package]\nname = '@sample/app'\nversion = '1.0.0'\nrole = 'app'\nentry = 'src/main.fret'\n",
    )
    .unwrap();
    fs::write(
        app.join("src/main.fret"),
        "@fret(1)\nexport tokens Palette { base: Color = #123 }\nexport component Main() { row(bg: $Palette.base) }\n",
    )
    .unwrap();
    for (command, tail) in [
        ("bindgen", &["--entry", "Main"][..]),
        ("check", &["--entry", "Main", "--schema-json"][..]),
        ("tokens", &["fret-to-dtcg"][..]),
    ] {
        let mut args = vec![command];
        if command == "tokens" {
            args.extend(tail);
        }
        args.extend(["--root", ".", "--package", "@sample/app=app"]);
        let run = |entry| {
            let mut args = args.clone();
            args.push(entry);
            if command != "tokens" {
                args.extend(tail);
            }
            let output = Command::new(env!("CARGO_BIN_EXE_fret"))
                .current_dir(root.path())
                .args(&args)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{args:?}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            output.stdout
        };
        let output = run("app/src/main.fret");
        assert!(!output.is_empty());
        assert_eq!(output, run("@sample/app/src/main.fret"), "{command}");
    }
}

#[test]
fn checks_official_registry_directories_with_their_palette_contract() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../registries")
        .canonicalize()
        .unwrap();
    for registry in [
        "fret-ui-app",
        "fret-ui-studio",
        "fret-ui-game",
        "fret-ui-icons",
    ] {
        let (status, diagnostics) = check(&root, &[registry, "--builtin"]);
        assert!(
            status == 0
                && diagnostics.iter().all(|item| {
                    item["severity"] == "warning"
                        && matches!(
                            item["code"].as_str().unwrap(),
                            "unused_binding"
                                | "unused_asset_glob"
                                | "unused_font_family"
                                | "non_snake_module_filename"
                        )
                }),
            "{registry}: exit {status}, diagnostics {diagnostics:?}"
        );
    }
}

fn check(root: &Path, args: &[&str]) -> (i32, Vec<Value>) {
    let output = Command::new(env!("CARGO_BIN_EXE_fret"))
        .current_dir(root)
        .args(["check", "--root", ".", "--format=json"])
        .args(args)
        .output()
        .unwrap();
    let diagnostics = serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
        panic!(
            "{args:?}: {error}: {}",
            String::from_utf8_lossy(&output.stderr)
        )
    });
    (output.status.code().unwrap(), diagnostics)
}

#[test]
fn check_publishes_the_five_machine_fixes_and_rechecks_the_result() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("main.fret");
    let source = r#"@fret(1)
enum Axis { Horizontal, Vertical }
export component Main() wraps headless::Toggle {
    let unused = 2
    let axis: Axis = .Horizonta
    row &host {
        row() as part trigge {
            text(axis == .Horizontal ? "Wide" : "Tall", font_siz: 14px)
            frame(curso: .row_resize) {}
        }
    }
}
"#;
    fs::write(&path, source).unwrap();
    let (status, diagnostics) = check(root.path(), &["main.fret"]);
    assert_eq!(status, 1, "{diagnostics:?}");
    for (code, replacement) in [
        ("unused_binding", "_unused"),
        ("authoring.unknown-enum-case", "Horizontal"),
        ("descriptor.unknown-part", "trigger"),
        ("descriptor.unknown-property", "font_size"),
        ("descriptor.unknown-property", "cursor"),
    ] {
        let item = diagnostics
            .iter()
            .find(|item| item["code"] == code && item["edits"][0]["replacement"] == replacement)
            .unwrap_or_else(|| panic!("{code}: {diagnostics:?}"));
        assert_eq!(item["applicability"], "machine_applicable", "{item}");
    }
    let (status, diagnostics) = check(root.path(), &["main.fret", "--fix", "--deny-warnings"]);
    assert_eq!(status, 0, "{diagnostics:?}");
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    let fixed = fs::read_to_string(path).unwrap();
    for text in [
        "let _unused",
        "let axis: Axis = .Horizontal",
        "as part trigger",
        "font_size: 14px",
        "cursor: .row_resize",
    ] {
        assert!(fixed.contains(text), "{fixed}");
    }
    assert!(!fixed.contains("rotation:"));
    assert_eq!(
        check(root.path(), &["main.fret", "--deny-warnings"]),
        (0, Vec::new())
    );
}

#[test]
fn check_fix_preserves_nominal_cases_in_matches_on_function_results() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("main.fret");
    let source = r#"@fret(1)
enum Status { Ready, Done }
fn status() -> Status = Status::Ready
fn code() -> Int = match status() { .Ready => 1, .Done => 2 }
export component Main() { text(f"{code()}") }
"#;
    fs::write(&path, source).unwrap();
    assert_eq!(
        check(root.path(), &["main.fret", "--fix", "--deny-warnings"]),
        (0, Vec::new())
    );
    assert_eq!(fs::read_to_string(path).unwrap(), source);
}

#[test]
fn check_fix_preserves_a_shared_splitter_skin_with_different_axes() {
    let root = tempfile::tempdir().unwrap();
    let handle_path = root.path().join("handle.fret");
    let handle = r#"@fret(1)
export skin Grip(vertical: Bool) {
    cursor: .col_resize
    when vertical { cursor: .row_resize }
}
"#;
    let entry = |panes: &str| {
        format!(
            r#"@fret(1)
import {{ Grip }} from "./handle.fret"
component Pane(vertical: Bool) wraps headless::SplitPane {{
    flow(dir: vertical ? .col : .row, orientation: vertical ? .vertical : .horizontal) {{
        box as part first
        frame(skin: Grip(vertical: vertical)) as part handle {{}}
        box as part second
    }}
}}
export component Main() {{ row {{ {panes} }} }}
"#
        )
    };
    let horizontal = "Pane(vertical: false)";
    let vertical = "Pane(vertical: true)";
    fs::write(&handle_path, handle).unwrap();
    let path = root.path().join("main.fret");
    let unchanged = |target| {
        let (status, diagnostics) = check(root.path(), &[target, "--fix"]);
        assert_eq!(status, 0, "{diagnostics:?}");
        assert!(diagnostics.is_empty(), "{diagnostics:?}");
        assert_eq!(fs::read_to_string(&handle_path).unwrap(), handle);
    };
    fs::write(&path, entry(&format!("{horizontal}; {vertical}"))).unwrap();
    unchanged("main.fret");

    fs::write(&path, entry(horizontal)).unwrap();
    fs::write(root.path().join("vertical.fret"), entry(vertical)).unwrap();
    unchanged(".");

    fs::write(&path, entry(vertical)).unwrap();
    assert_eq!(
        check(root.path(), &[".", "--fix", "--deny-warnings"]),
        (0, Vec::new())
    );
    assert_eq!(fs::read_to_string(handle_path).unwrap(), handle);
}

#[test]
fn check_fix_keeps_inline_values_when_another_entry_supplies_a_skin() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("library.fret");
    let library = r#"@fret(1)
export component Result(...root: Props<Layout, Paint>) {
    frame(...root, w: 32px, h: 120px, bg: #fff) {}
}
"#;
    fs::write(&path, library).unwrap();
    let entry = "@fret(1)\nimport { Result } from \"./library.fret\"\nexport component Main() { Result() }\n";
    fs::write(root.path().join("plain.fret"), entry).unwrap();
    fs::write(
        root.path().join("styled.fret"),
        r#"@fret(1)
import { Result } from "./library.fret"
skin Tinted { bg: #345 }
export component Main() { Result(skin: Tinted) }
"#,
    )
    .unwrap();
    let (status, diagnostics) = check(root.path(), &[".", "--fix"]);
    assert_eq!(status, 0, "{diagnostics:?}");
    assert!(diagnostics.is_empty(), "{diagnostics:?}");
    assert_eq!(fs::read_to_string(path).unwrap(), library);
}

#[test]
fn check_fix_moves_a_handle_and_repairs_the_first_typed_property() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("main.fret");
    let source = r#"@fret(1)
export component Main() {
    row(h: 24px) &separator {
        frame(curso: .row_resize, role: .separator, focusable: true) {}
    }
}
"#;
    fs::write(&path, source).unwrap();
    let (status, diagnostics) = check(root.path(), &["main.fret"]);
    assert_eq!(status, 1, "{diagnostics:?}");
    assert!(diagnostics.iter().any(|item| {
        item["code"] == "syntax.unexpected-token" && item["applicability"] == "machine_applicable"
    }));

    assert_eq!(
        check(root.path(), &["main.fret", "--fix", "--deny-warnings"]),
        (0, Vec::new())
    );
    let fixed = fs::read_to_string(path).unwrap();
    assert!(fixed.contains("row &separator(h: 24px)"), "{fixed}");
    assert!(fixed.contains("frame(cursor: .row_resize"), "{fixed}");
}

#[test]
fn check_and_mcp_share_deprecation_warnings_from_imported_sources() {
    use std::{io::Write, process::Stdio};

    let root = tempfile::tempdir().unwrap();
    let shared = "@fret(1)\nexport const old: Int = 1 @deprecated(note: \"Use the new value\")\nexport component View() { text(f\"🐈 {old}\") }\n";
    fs::write(root.path().join("shared.fret"), shared).unwrap();
    fs::write(root.path().join("main.fret"), "@fret(1)\nimport \"./shared.fret\" as a\nimport \"./shared.fret\" as b\nexport component Main() { a::View; b::View }\n").unwrap();
    let (status, diagnostics) = check(root.path(), &["main.fret", "--deny-warnings"]);
    assert_eq!(status, 1, "{diagnostics:?}");
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    let warning = &diagnostics[0];
    let start = shared.find("{old}").unwrap() + 1;
    assert_eq!(warning["uri"], "shared.fret");
    assert_eq!(
        warning["span"],
        serde_json::json!({"start": start, "end": start + "old".len()})
    );
    assert_eq!(warning["code"], "W002_DEPRECATED");
    assert_eq!(warning["severity"], "warning");
    assert_eq!(warning["tags"], serde_json::json!(["deprecated"]));
    let mut child = Command::new(env!("CARGO_BIN_EXE_fret"))
        .current_dir(root.path())
        .args(["mcp", "--workspace", "."])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    writeln!(
        child.stdin.take().unwrap(),
        "{}",
        serde_json::json!({
            "jsonrpc":"2.0", "id":1, "method":"tools/call", "params":{
                "name":"check", "arguments":{"path":"main.fret", "deny_warnings":true}
            }
        })
    )
    .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    let response: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(
        response["result"]["structuredContent"]["diagnostics"],
        serde_json::json!(diagnostics),
        "{response}"
    );
}

fn naming_warnings(uri: &str, source: &str) -> Vec<Value> {
    let index = DocumentIndex::new(uri, source);
    source_diagnostics(&index, &standard_descriptor_catalog(), &TagScope::default())
        .into_iter()
        .filter(|item| item.severity == Severity::Warning)
        .map(|item| serde_json::to_value(item.into_diagnostic()).unwrap())
        .collect()
}

#[test]
fn naming_diagnostics_and_exit_codes_match_for_disk_and_package_entries() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    fs::create_dir(root.join("lib")).unwrap();
    fs::write(root.join("lib/MyModule.fret"), NAMING_SOURCE).unwrap();
    let path = "lib/MyModule.fret";
    let uri = "@audit/lib/MyModule.fret";
    let mount = "@audit/lib=lib";
    let expected = naming_warnings(path, NAMING_SOURCE);
    assert_eq!(
        expected
            .iter()
            .map(|item| item["code"].as_str().unwrap())
            .collect::<Vec<_>>(),
        [
            "non_snake_module_filename",
            "rust_keyword_collision",
            "non_standard_acronym",
            "unused_binding"
        ]
    );
    assert!(expected[1]["message"].as_str().unwrap().contains("`Self`"));
    for (flags, status) in [(&[][..], 0), (&["--deny-warnings"][..], 1)] {
        let (disk_status, disk) = check(root, &[&[path][..], flags].concat());
        let (package_status, package) =
            check(root, &[&[uri, "--package", mount][..], flags].concat());
        assert_eq!((disk_status, package_status), (status, status));
        assert_eq!(disk, expected);
        assert_eq!(package, naming_warnings(uri, NAMING_SOURCE));
        assert_eq!(
            check(root, &[&[path, "--package", mount][..], flags].concat()),
            (status, package)
        );
    }
}

#[test]
fn check_caps_untargeted_package_warnings_but_keeps_errors_and_target_warnings() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    fs::create_dir(root.join("src")).unwrap();
    fs::create_dir_all(root.join("lib/src")).unwrap();
    fs::write(
        root.join("fret.toml"),
        "[package]\nname = 'audit'\nversion = '1.0.0'\nrole = 'app'\nentry = 'src/entry.fret'\n[dependencies]\n'@audit/lib' = { path = 'lib' }\n",
    )
    .unwrap();
    fs::write(
        root.join("lib/fret.toml"),
        "[package]\nname = '@audit/lib'\nversion = '1.0.0'\nrole = 'library'\n[exports]\n'.' = 'src/index.fret'\n'./panel.fret' = 'src/HotPanel.fret'\n",
    )
    .unwrap();
    fs::write(
        root.join("src/entry.fret"),
        "@fret(1)\nimport { Panel } from \"@audit/lib\"\nexport component Main() { Panel() }\n",
    )
    .unwrap();
    fs::write(
        root.join("lib/src/index.fret"),
        "@fret(1)\nexport import \"./HotPanel.fret\"\n",
    )
    .unwrap();
    let leaf = root.join("lib/src/HotPanel.fret");
    fs::write(&leaf, "@fret(1)\nexport component Panel() { box }\n").unwrap();
    let run = |entry| {
        check(
            root,
            &[entry, "--package", "@audit/lib=lib", "--deny-warnings"],
        )
    };
    assert_eq!(run("src/entry.fret"), (0, Vec::new()));
    for entry in ["@audit/lib/panel.fret", "@audit/lib/src/index.fret", "."] {
        let (status, diagnostics) = run(entry);
        assert_eq!(status, 1, "{entry}: {diagnostics:?}");
        assert_eq!(diagnostics.len(), 1, "{entry}: {diagnostics:?}");
        assert_eq!(diagnostics[0]["code"], "non_snake_module_filename");
        assert_eq!(diagnostics[0]["uri"], "@audit/lib/src/HotPanel.fret");
    }
    fs::write(
        &leaf,
        "@fret(1)\nexport component Panel() { box { disabled: #true } }\n",
    )
    .unwrap();
    let (status, diagnostics) = run("src/entry.fret");
    assert_eq!(status, 1);
    let (status, direct) = run("@audit/lib/panel.fret");
    assert_eq!(status, 1);
    assert!(direct.iter().any(|item| item["severity"] == "warning"));
    assert!(
        diagnostics
            .iter()
            .any(|item| item["code"] == "syntax.invalid-color"
                && item["uri"] == "@audit/lib/src/HotPanel.fret")
    );
    assert_eq!(
        diagnostics,
        direct
            .into_iter()
            .filter(|item| item["severity"] == "error")
            .collect::<Vec<_>>()
    );
}

#[test]
fn check_keeps_local_naming_warnings_when_imports_or_syntax_fail() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let path = "MyModule.fret";
    let missing = NAMING_SOURCE.replacen("@fret(1)\n", "@fret(1)\nimport \"./missing.fret\"\n", 1);
    let invalid = NAMING_SOURCE.replace("box }", "box { disabled: #true } }");
    for (source, error_match, warning_count) in
        [(missing, "missing.fret", 4), (invalid, "color", 1)]
    {
        fs::write(root.join(path), &source).unwrap();
        let (status, diagnostics) = check(root, &[path]);
        assert_eq!(status, 1);
        assert!(
            diagnostics.iter().any(|item| item["severity"] == "error"
                && item["message"].as_str().unwrap().contains(error_match)),
            "{diagnostics:?}"
        );
        let warnings: Vec<_> = diagnostics
            .into_iter()
            .filter(|item| item["severity"] == "warning")
            .collect();
        assert_eq!(warnings.len(), warning_count, "{warnings:?}");
        assert_eq!(warnings, naming_warnings(path, &source));
    }
}

#[test]
fn exports_coexisting_token_schemas_and_their_reexported_themes() {
    let body = fret(&[
        "tokens",
        "fret-to-dtcg",
        "@fret_ui/stories/coexistence.fret",
        "--theme",
        "app_dark",
        "--builtin",
    ]);
    let tokens: serde_json::Value = serde_json::from_str(&body).unwrap();
    let app = &tokens["app"];
    assert_eq!(app["slider"]["track"]["$value"]["hex"], "#6c6c6c");
    assert_eq!(app["control"]["disabled_fill_mix"]["$value"], 0.22);
    assert_eq!(app["status"]["danger_solid"]["$value"]["hex"], "#f87171");
    assert_eq!(app["font"]["line_height"]["$value"], 1.4);
    let studio = &tokens["studio"];
    assert_eq!(studio["scrub"]["fill"]["$value"]["hex"], "#252f3e");
    assert_eq!(studio["axis"]["x"]["base"]["$value"]["hex"], "#ef7676");
    assert_eq!(studio["axis"]["x"]["ink"]["$value"]["hex"], "#fe8786");
    let icon_catalog: serde_json::Value = serde_json::from_str(&fret(&[
        "tokens",
        "fret-to-dtcg",
        "@fret_ui/icons/index.fret",
        "--builtin",
    ]))
    .unwrap();
    assert_eq!(icon_catalog["check"]["$type"], "string");
    assert_eq!(icon_catalog["check"]["$value"], "assets/icons/check.svg");
    for (path, value) in icon_catalog.as_object().unwrap() {
        assert_eq!(&tokens[path], value, "{path}");
    }
    assert_eq!(
        tokens["studio"]["shadow"]["overlay"]["$value"]["alpha"],
        0.4
    );
    assert_eq!(
        tokens["studio"]["status"]["info_tint"]["$value"]["hex"],
        "#243144"
    );
}
