use std::{collections::BTreeMap, fs, path::Path};

use fret_compiler::{
    CompileOptions, CompileOutput, MemoryPackageFs, Severity, compile_package, format_source,
};
use fret_loader::{BundleRole, blake3_128_domain, verify_fretb_envelope};

const CASES: &str = include_str!("../../../docs/ai-authoring-eval/cases.json");
const COOKBOOK: &str = include_str!("../../../docs/custom-controls-cookbook.md");
const TASKS: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../docs/ai-authoring-eval/tasks"
);
const SOURCE: &str = "src/reference.fret";
const APP_MANIFEST: &str = r#"
[package]
name = "ai_eval"
version = "1.0.0"
role = "app"
entry = "src/reference.fret"
"#;
const I18N_MANIFEST: &str = r#"
[i18n]
canonical = "en.ftl"
locales = ["ja"]

[fonts.lang_overrides]
ja = ["Noto Sans CJK JP"]
"#;

#[derive(Debug)]
struct Rejection {
    code: &'static str,
    message: &'static str,
    line: &'static str,
    expression: &'static str,
}

const REJECTIONS: [(&str, Rejection); 4] = [
    (
        "secret-action-control",
        Rejection {
            code: "E501",
            message: "a secret value cannot flow into a control-flow condition",
            line: "if has_backup {",
            expression: "has_backup",
        },
    ),
    (
        "secret-public-write",
        Rejection {
            code: "E501",
            message: "expression type does not match its destination",
            line: "set has_code = present",
            expression: "present",
        },
    ),
    (
        "wire-missing-payload",
        Rejection {
            code: "E205",
            message: "missing action or event payload argument",
            line: "on press => emit note()",
            expression: "emit note()",
        },
    ),
    (
        "wire-wrong-field",
        Rejection {
            code: "E205",
            message: "unknown action or event payload argument",
            line: r#"on press => emit rename(asset: 7u64, label: "Intro")"#,
            expression: r#"label: "Intro""#,
        },
    ),
];

#[test]
fn references_conform_to_frozen_v1() {
    let mut rejections = BTreeMap::from(REJECTIONS);
    let mut ids = case_ids();
    ids.sort_unstable();
    assert_eq!(ids.len(), 15, "expected all 15 indexed eval tasks");

    let mut directories = fs::read_dir(TASKS)
        .expect("read eval tasks")
        .map(|entry| entry.expect("read eval task directory entry"))
        .filter(|entry| {
            entry
                .file_type()
                .expect("read eval task file type")
                .is_dir()
        })
        .map(|entry| {
            entry
                .file_name()
                .into_string()
                .expect("eval task has a UTF-8 ID")
        })
        .collect::<Vec<_>>();
    directories.sort_unstable();
    assert_eq!(
        ids, directories,
        "cases.json IDs must match task directories"
    );

    let failures = ids
        .into_iter()
        .filter_map(|id| {
            check_reference(&Path::new(TASKS).join(id), rejections.remove(id))
                .err()
                .map(|error| format!("{id}: {error}"))
        })
        .collect::<Vec<_>>();
    assert!(
        rejections.is_empty(),
        "missing rejection tasks: {rejections:?}"
    );
    assert!(failures.is_empty(), "\n{}", failures.join("\n\n"));
}

#[test]
fn cookbook_fret_examples_compile_and_verify() {
    let mut lines = COOKBOOK.lines();
    let mut count = 0;
    while lines.by_ref().any(|line| line.trim() == "```fret") {
        count += 1;
        let mut source = String::new();
        loop {
            let line = lines.next().expect("unterminated cookbook Fret fence");
            if line.trim() == "```" {
                break;
            }
            source.push_str(line);
            source.push('\n');
        }
        check_cookbook_example(&source)
            .unwrap_or_else(|error| panic!("cookbook example {count}: {error}"));
    }
    assert!(count >= 2, "expected both cookbook Fret examples");
}

fn check_cookbook_example(source: &str) -> Result<(), String> {
    let mut package = MemoryPackageFs::new();
    let mut manifest = APP_MANIFEST.to_owned();
    if source.contains(r#""@fret_ui/app""#) {
        manifest.push_str("\n[dependencies]\n\"@fret_ui/app\" = { path = '../app' }\n");
        package.insert_text(
            "app/fret.toml",
            r#"
[package]
name = "@fret_ui/app"
version = "1.0.0"
role = "library"

[exports]
"." = "src/button.fret"
"#,
        );
        package.insert_text(
            "app/src/button.fret",
            r#"@fret(1)

export component Button(label: String) {
    event activate()

    row(role: .button, a11y_label: label) {
        on press => emit self::activate()
        text(label, selectable: false)
    }
}
"#,
        );
    }
    package.insert_text("cookbook/fret.toml", manifest);
    let formatted = format_source(source).map_err(|error| format!("formatting: {error}"))?;
    let options = CompileOptions::default();
    let changed = (formatted != source).then_some(formatted.as_str());
    for example in std::iter::once(source).chain(changed) {
        package.insert_text("cookbook/src/reference.fret", example);
        check_app_bundle(
            compile_package(&package, "cookbook", None, &options),
            &options,
        )?;
    }
    Ok(())
}

// Read the task objects' plain string IDs without adding a JSON dependency.
fn case_ids() -> Vec<&'static str> {
    let mut rest = CASES;
    let mut depth = 0;
    let mut in_tasks = false;
    let mut task_id = None;
    let mut ids = Vec::new();
    while let Some(offset) = rest.find(['{', '}', '[', ']', '"']) {
        let (token, tail) = rest[offset..].split_at(1);
        rest = tail;
        match token {
            "\"" => {
                let (text, tail) = json_string_body(rest);
                rest = tail;
                if let Some(value) = tail.trim_start().strip_prefix(':') {
                    let value = value.trim_start();
                    if depth == 1 && text == "tasks" {
                        rest = value.strip_prefix('[').expect("tasks must be an array");
                        in_tasks = true;
                        depth += 1;
                    } else if in_tasks && depth == 3 && text == "id" {
                        let (id, tail) = json_string_body(
                            value.strip_prefix('"').expect("task ID must be a string"),
                        );
                        assert!(task_id.replace(id).is_none(), "duplicate task ID field");
                        rest = tail;
                    }
                }
            }
            "{" | "[" => depth += 1,
            "}" | "]" => {
                if in_tasks && depth == 3 {
                    assert_eq!(token, "}", "expected a task object");
                    ids.push(task_id.take().expect("missing task ID field"));
                }
                if in_tasks && depth == 2 {
                    assert_eq!(token, "]", "expected the end of the tasks array");
                    return ids;
                }
                depth -= 1;
            }
            _ => unreachable!(),
        }
    }
    panic!("missing or unterminated tasks array in cases.json");
}

fn json_string_body(source: &str) -> (&str, &str) {
    let mut chars = source.char_indices();
    while let Some((index, ch)) = chars.next() {
        match ch {
            '"' => return (&source[..index], &source[index + 1..]),
            '\\' => {
                chars.next();
            }
            _ => {}
        }
    }
    panic!("unterminated JSON string in cases.json");
}

fn check_reference(task: &Path, expected_error: Option<Rejection>) -> Result<(), String> {
    if !task.join("prompt.md").is_file() {
        return Err("missing prompt.md".into());
    }
    let source = fs::read_to_string(task.join("reference.fret"))
        .map_err(|error| format!("reading reference.fret: {error}"))?;
    let formatted = format_source(&source).map_err(|error| format!("formatting: {error}"))?;
    if formatted != source {
        return Err("reference.fret differs from format_source output".into());
    }

    let mut package = MemoryPackageFs::new();
    let mut manifest = APP_MANIFEST.to_owned();
    if task.ends_with("i18n-rich-shortcut") {
        manifest.push_str(I18N_MANIFEST);
        for catalog in ["en.ftl", "ja.ftl"] {
            let contents = fs::read_to_string(task.join(catalog))
                .map_err(|error| format!("reading {catalog}: {error}"))?;
            package.insert_text(catalog, contents);
        }
    }
    package.insert_text("fret.toml", manifest);
    let options = CompileOptions::default();
    package.insert_text(SOURCE, &source);
    let output = compile_package(&package, "", None, &options);
    match expected_error {
        Some(rejection) => check_rejection(&output, &source, rejection),
        None => check_app_bundle(output, &options),
    }
}

fn check_rejection(
    output: &CompileOutput,
    source: &str,
    Rejection {
        code,
        message,
        line,
        expression,
    }: Rejection,
) -> Result<(), String> {
    let start = source
        .find(line)
        .ok_or_else(|| format!("missing expected diagnostic line {line:?}"))?
        + line
            .find(expression)
            .expect("expression is on the expected line");
    let end = start + expression.len();
    if let [diagnostic] = output.diagnostics.as_slice()
        && diagnostic.severity == Severity::Error
        && diagnostic.code == code
        && diagnostic.message == message
        && diagnostic.path == SOURCE
        && diagnostic
            .span
            .map(|(start, end)| (start as usize, end as usize))
            == Some((start, end))
        && output.fretb.is_none()
        && output.fretpak.is_none()
    {
        return Ok(());
    }
    Err(format!(
        "expected only {code} ({message}) on {expression:?} at bytes {start}..{end} and no bundle: {:#?}",
        output.diagnostics
    ))
}

fn check_app_bundle(output: CompileOutput, options: &CompileOptions) -> Result<(), String> {
    if !output.diagnostics.is_empty() {
        return Err(format!("unexpected diagnostics: {:#?}", output.diagnostics));
    }
    let bytes = output.fretb.ok_or("missing .fretb output")?;
    let (header, _) = verify_fretb_envelope(
        &bytes,
        None,
        &options.mount_profile,
        blake3_128_domain,
        |_, _| false,
    )
    .map_err(|error| format!("verifying .fretb: {error}"))?;
    if header.role != BundleRole::App {
        return Err(format!("expected App bundle, got {:?}", header.role));
    }
    Ok(())
}
