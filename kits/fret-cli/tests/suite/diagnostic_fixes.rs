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
            "template Main { box { widht /* keep */: 48px } }",
            "widht",
            "width",
        ),
        (
            "descriptor.unknown-property",
            "style (box) { opcaity /* keep */: 0.5 }\ntemplate Main { box }",
            "opcaity",
            "opacity",
        ),
        (
            "E012_INVALID_ENUM",
            r#"template Main { box { align-items: /* keep */ "cetner" } }"#,
            r#""cetner""#,
            r#""center""#,
        ),
        (
            "authoring.unquoted-enum",
            "template Main { box { align-items: /* keep */ center } }",
            "*/ center",
            "*/ \"center\"",
        ),
        (
            "authoring.unknown-enum-case",
            "enum Tone { Quiet, Strong }\ntemplate Chip { param tone: Tone; box }\ntemplate Main { Chip(tone: /* keep */ Qiuet) }",
            "Qiuet",
            "Quiet",
        ),
        (
            "authoring.unknown-enum-case",
            "enum Tone { Quiet, Strong }\ntemplate Chip { param tone: Tone; box }\ntemplate Main { Chip(tone: Tone::Qiuet) }",
            "::Qiuet",
            "::Quiet",
        ),
        (
            "authoring.unknown-enum-case",
            "enum Tone { Quiet, Strong }\ntemplate Chip { param tone: Tone; box }\ntemplate Main { Chip(tone: \"Qiuet\") }",
            "\"Qiuet\"",
            "\"Quiet\"",
        ),
        (
            "authoring.unknown-enum-case",
            "enum Tone { Quiet, Strong }\ntemplate Chip { param tone: Tone = /* keep */ Qiuet; box }\ntemplate Main { Chip }",
            "Qiuet",
            "Quiet",
        ),
        (
            "syntax.unexpected-token",
            "template Main { text('你好') /* keep */ }",
            "'你好'",
            "\"你好\"",
        ),
        (
            "syntax.unterminated-string",
            "template Main {\n    text { label: \"Hello\n    }\n}",
            "\"Hello",
            "\"Hello\"",
        ),
        (
            "syntax.unexpected-token",
            "import /* keep */ panel.fret\ntemplate Main { Panel }",
            "panel.fret",
            "\"panel.fret\"",
        ),
        (
            "syntax.unexpected-token",
            "extern readonly caption: String = /* keep */ ui.caption\ntemplate Main { text(caption) }",
            "ui.caption",
            "\"ui.caption\"",
        ),
        (
            "W121_UNDECLARED_EXTERN",
            "import \"panel.fret\"\nextern readonly caption: String\ntemplate Main { col { Panel; text(captoin) } }",
            "captoin",
            "caption",
        ),
        (
            "authoring.missing-inout-forwarding",
            "template Inner { param inout! active: Bool; toggle { value <=>? active; box @part(trigger) } }\nexport template Main { param inout! enabled: Bool; Inner(active: /* keep */ enabled) }",
            "active: /* keep */ enabled",
            "active <=>? /* keep */ enabled",
        ),
        (
            "authoring.missing-inout-forwarding",
            "template Inner { param inout! active: Bool; toggle { value <=>? active; box @part(trigger) } }\ntemplate Main { state enabled: Bool = false; Inner(active:enabled) }",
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
                        "@fret(1)\nexport template Panel { box }\n",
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
            "authoring.invalid-clip-polygon",
            "template Main { box { clip-path: polygon([0%, 0%], [100%, 0%], [50%, 35%], [100%, 100%], [0%, 100%]) } }",
            "convex",
        ),
        (
            "authoring.invalid-clip-polygon",
            r#"template Main { box { clip-path: "polygon(0% 0%, 100% 0%, 50% 35%, 100% 100%, 0% 100%)" } }"#,
            "convex",
        ),
        (
            "W121_UNDECLARED_EXTERN",
            "template Main { text(caption) }",
            "extern readonly caption",
        ),
        (
            "W121_UNDECLARED_EXTERN",
            "template Main { toggle { value <=> enabled; box @part(trigger) } }",
            "extern enabled",
        ),
        (
            "W121_UNDECLARED_EXTERN",
            "template Main { text(\"Hello \" + profile.title) }",
            "extern readonly name: Type = \"profile.title\"",
        ),
        (
            "authoring.missing-inout-forwarding",
            "export template Main { param inout enabled: Bool; toggle { value: enabled; box @part(trigger) } }",
            "<=>?",
        ),
        (
            "descriptor.unknown-property",
            "template Main { box { widht: 32px; width: 48px } }",
            "fret docs",
        ),
        (
            "descriptor.unknown-property",
            "template Main { box { widht: 32px; wdith: 48px } }",
            "fret docs",
        ),
        (
            "authoring.unknown-enum-case",
            "enum Tone { On, In }\ntemplate Chip { param tone: Tone; box }\ntemplate Main { Chip(tone: An) }",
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
fn valid_paths_clips_and_controlled_reads_keep_their_authored_meaning() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("main.fret");
    for body in [
        r#"
extern readonly caption: String = "ui.caption"
extern readonly alignment: String = "start"
state local: String = "one"
computed derived: String = local
template Main {
    col {
        text(caption)
        text(ui.caption)
        text(local)
        text(derived)
        box { align-items: start }
    }
}"#,
        r#"
fn polygon(x: Int) -> String = x > 0 ? "none" : "none"
template Main { box { clip-path: polygon(1) } }"#,
        r#"
extern readonly inset: Length
template Main { box { clip-path: polygon([inset, 0%], [100%, 0%], [0%, 100%]) } }"#,
        r#"
export template Main {
    param inout enabled: Bool
    toggle { value: enabled; disabled: true; box @part(trigger) }
}"#,
    ] {
        let original = format!("@fret(1)\n{body}\n");
        fs::write(&path, &original).unwrap();
        let (success, issues) = check(directory.path(), true);
        assert!(success && issues.is_empty(), "{body}\n{issues:?}");
        assert_eq!(fs::read_to_string(&path).unwrap(), original);
    }
}
