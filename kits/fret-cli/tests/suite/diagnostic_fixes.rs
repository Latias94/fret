use std::{fs, path::Path, process::Command};

use serde_json::Value;

fn check(directory: &Path, fix: bool) -> (bool, Vec<Value>) {
    let mut command = Command::new(env!("CARGO_BIN_EXE_fret"));
    command
        .current_dir(directory)
        .args(["check", "main.fret", "--format", "json"]);
    if fix {
        command.arg("--fix");
    }
    let output = command.output().unwrap();
    let issues = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|error| panic!("{error}: {}", String::from_utf8_lossy(&output.stderr)));
    (output.status.success(), issues)
}

#[test]
fn beginner_fixes_replace_only_the_authored_site() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let directory = tempfile::tempdir().unwrap();
    let cases = [
        (
            "descriptor.unknown-property",
            "export component Main() { row(opcaity /* keep */: 0.5) }",
            "opcaity",
            "opacity",
        ),
        (
            "authoring.unknown-enum-case",
            "enum Tone { Quiet, Strong }\ncomponent Chip(tone: Tone) { row() }\nexport component Main() { Chip(tone: /* keep */ .Qiuet) }",
            "Qiuet",
            "Quiet",
        ),
        (
            "authoring.unknown-enum-case",
            "enum Tone { Quiet, Strong }\ncomponent Chip(tone: Tone) { row() }\nexport component Main() { Chip(tone: Tone::Qiuet) }",
            "::Qiuet",
            "::Quiet",
        ),
        (
            "authoring.unknown-enum-case",
            "enum Tone { Quiet, Strong }\ncomponent Chip(tone: Tone = /* keep */ .Qiuet) { row() }\nexport component Main() { Chip() }",
            "Qiuet",
            "Quiet",
        ),
        (
            "syntax.unexpected-token",
            "export component Main() { text('你好') /* keep */ }",
            "'你好'",
            "\"你好\"",
        ),
        (
            "syntax.unterminated-string",
            "export component Main() {\n    text(\"Hello\n    )\n}",
            "\"Hello",
            "\"Hello\"",
        ),
        (
            "syntax.unexpected-token",
            "import /* keep */ ./panel.fret\nexport component Main() { Panel() }",
            "./panel.fret",
            "\"./panel.fret\"",
        ),
        (
            "syntax.unexpected-token",
            "extern readonly caption: String = /* keep */ ui.caption\nexport component Main() { text(caption) }",
            "ui.caption",
            "\"ui.caption\"",
        ),
        (
            "authoring.missing-inout-forwarding",
            "component Inner(inout active: Bool = false) { text(f\"{active}\") }\nexport component Main(inout! enabled: Bool) { Inner(active: /* keep */ enabled) }",
            "active: /* keep */ enabled",
            "active <=>? /* keep */ enabled",
        ),
        (
            "authoring.missing-inout-forwarding",
            "component Inner(inout! active: Bool) { text(f\"{active}\") }\nexport component Main() { state enabled: Bool = false; Inner(active:enabled) }",
            "active:enabled",
            "active <=> enabled",
        ),
    ];
    let next = AtomicUsize::new(0);
    let workers = std::thread::available_parallelism()
        .map_or(4, |count| count.get().min(8))
        .min(cases.len());
    std::thread::scope(|scope| {
        for _ in 0..workers {
            let root = directory.path();
            let cases = &cases;
            let next = &next;
            scope.spawn(move || {
                while let Some((index, &(code, body, before, after))) = {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    cases.get(index).map(|case| (index, case))
                } {
                    let work = root.join(format!("case_{index}"));
                    fs::create_dir_all(&work).unwrap();
                    fs::write(
                        work.join("panel.fret"),
                        "@fret(1)\nexport component Panel() { row() }\n",
                    )
                    .unwrap();
                    let path = work.join("main.fret");
                    let original = format!("@fret(1)\n// π\n{body}\n");
                    fs::write(&path, &original).unwrap();
                    let (_, issues) = check(&work, false);
                    assert!(
                        issues.iter().any(|issue| {
                            issue["code"] == code
                                && issue["applicability"] == "machine_applicable"
                                && issue["fix"].is_string()
                                && !issue["edits"].as_array().unwrap().is_empty()
                        }),
                        "{code}: {body}\n{issues:?}"
                    );
                    let (success, issues) = check(&work, true);
                    assert!(success, "{body}\n{issues:?}");
                    let fixed = original.replacen(before, after, 1);
                    assert_eq!(fs::read_to_string(&path).unwrap(), fixed, "{body}");
                    assert!(check(&work, true).0, "{fixed}");
                    assert_eq!(fs::read_to_string(&path).unwrap(), fixed, "{body}");
                }
            });
        }
    });
}

#[test]
fn ambiguous_beginner_mistakes_have_help_without_automatic_edits() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let directory = tempfile::tempdir().unwrap();
    let cases = [
        (
            "authoring.missing-inout-forwarding",
            "component Inner(inout active: Bool = false) { row() }\nexport component Main(inout enabled: Bool = false) { Inner(active: enabled) }",
            "<=>?",
        ),
        (
            "descriptor.unknown-property",
            "export component Main() { row(opaciy: 0.5, opacity: 0.6) }",
            "fret docs",
        ),
        (
            "descriptor.unknown-property",
            "export component Main() { row(opaciy: 0.5, opcaity: 0.6) }",
            "fret docs",
        ),
        (
            "authoring.unknown-enum-case",
            "enum Tone { On, In }\ncomponent Chip(tone: Tone) { row() }\nexport component Main() { Chip(tone: .An) }",
            "Tone",
        ),
    ];
    let next = AtomicUsize::new(0);
    let workers = std::thread::available_parallelism()
        .map_or(4, |count| count.get().min(8))
        .min(cases.len());
    std::thread::scope(|scope| {
        for _ in 0..workers {
            let root = directory.path();
            let cases = &cases;
            let next = &next;
            scope.spawn(move || {
                while let Some((index, &(code, body, help))) = {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    cases.get(index).map(|case| (index, case))
                } {
                    let work = root.join(format!("ambiguous_{index}"));
                    fs::create_dir_all(&work).unwrap();
                    let path = work.join("main.fret");
                    let original = format!("@fret(1)\n{body}\n");
                    fs::write(&path, &original).unwrap();
                    let (_, issues) = check(&work, false);
                    assert!(
                        issues.iter().any(|issue| {
                            issue["code"] == code
                                && issue["fix"].as_str().is_some_and(|fix| fix.contains(help))
                                && issue["edits"].as_array().is_some_and(Vec::is_empty)
                        }),
                        "{code}: {body}\n{issues:?}"
                    );
                    let output = Command::new(env!("CARGO_BIN_EXE_fret"))
                        .current_dir(&work)
                        .args(["check", "main.fret", "--format", "compact"])
                        .output()
                        .unwrap();
                    let compact = String::from_utf8(output.stdout).unwrap();
                    assert!(
                        compact
                            .lines()
                            .any(|line| line.contains(&format!("[{code}]"))
                                && line.contains(" | help: ")),
                        "{body}\n{compact}"
                    );
                    check(&work, true);
                    assert_eq!(fs::read_to_string(&path).unwrap(), original, "{body}");
                }
            });
        }
    });
}

#[test]
fn valid_paths_skins_and_controlled_reads_keep_their_authored_meaning() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("main.fret");
    for body in [
        r#"
extern readonly caption: String = "ui.caption"
state local: String = "one"
computed derived: String = local
export component Main() {
    col {
        text(caption)
        text(local)
        text(derived)
        row(align_x: .start)
    }
}"#,
        r#"
skin Quiet { opacity: 0.5 }
export component Main() { row(skin: Quiet()) }"#,
        r#"
component ReadOnly(active: Bool) {
    text(f"{active}")
}
export component Main(inout enabled: Bool = false) {
    ReadOnly(active: enabled)
}"#,
    ] {
        let original = format!("@fret(1)\n{body}\n");
        fs::write(&path, &original).unwrap();
        let (success, issues) = check(directory.path(), true);
        assert!(success && issues.is_empty(), "{body}\n{issues:?}");
        assert_eq!(fs::read_to_string(&path).unwrap(), original);
    }
}
