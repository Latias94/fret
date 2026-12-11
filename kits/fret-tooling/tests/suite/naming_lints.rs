use fret_tooling::{
    Applicability, Diagnostic, DocumentIndex, Severity, apply_fixes,
    catalog::{ProjectCatalog, TagScope},
    source_diagnostics,
};

fn naming(uri: &str, source: &str) -> Vec<Diagnostic> {
    let index = DocumentIndex::new(uri, source);
    let catalog = ProjectCatalog::default();
    source_diagnostics(&index, catalog.descriptors(), &TagScope::default())
        .into_iter()
        .map(|item| item.into_diagnostic())
        .collect()
}

fn subjects<'a>(source: &'a str, diagnostics: &[Diagnostic], code: &str) -> Vec<&'a str> {
    assert!(
        !diagnostics
            .iter()
            .any(|issue| issue.severity == Severity::Error),
        "{diagnostics:?}"
    );
    diagnostics
        .iter()
        .filter(|item| item.code == code)
        .map(|item| {
            assert!(item.version.is_some(), "{item:?}");
            &source[item.span.start..item.span.end]
        })
        .collect()
}

#[test]
fn acronyms_in_v1_declarations_are_reported_at_their_spelling() {
    let source = r#"@fret(1)
export component HUDPanel<IO>(value: IO) { box }
export skin UIButton { opacity: 0.8 }
export tokens HTMLTokens { size: Length = 12dp }
export enum SRGBColor { RGB, HDRHeadroom, Legacy }
export type RowID = u64
"#;
    let diagnostics = naming("naming.fret", source);
    let mut warnings = subjects(source, &diagnostics, "non_standard_acronym");
    warnings.sort_unstable();
    assert_eq!(
        warnings,
        [
            "HDRHeadroom",
            "HTMLTokens",
            "HUDPanel",
            "IO",
            "RGB",
            "RowID",
            "SRGBColor",
            "UIButton"
        ]
    );
}

#[test]
fn exported_and_reachable_rust_keywords_are_flagged() {
    let source = r#"@fret(1)
struct Private { type: String }
struct Payload { async: Bool }
action save(Payload)
export component Self(inout! dyn: Int) {
    event next(await: Int)
    out gen: Int = dyn
    row
}
"#;
    let diagnostics = naming("naming.fret", source);
    let mut warnings = subjects(source, &diagnostics, "rust_keyword_collision");
    warnings.sort_unstable();
    assert_eq!(warnings, ["Self", "async", "await", "dyn", "gen"]);
}

#[test]
fn canonical_module_filename_warnings_have_portable_suggestions() {
    let source = "@fret(1)\n";
    for (uri, expected) in [
        ("MyButton.fret", "my_button.fret"),
        ("@fret_ui/stories/src/app/nav-bar.fret", "nav_bar.fret"),
        ("file:///workspace/Nav%20Bar.fret#selection", "nav_bar.fret"),
        (r"C:\workspace\My_Page.fret", "my_page.fret"),
        ("pages/2fast.fret", "module_2fast.fret"),
    ] {
        let diagnostics = naming(uri, source);
        assert_eq!(diagnostics.len(), 1, "{uri}: {diagnostics:?}");
        assert_eq!(diagnostics[0].code, "non_snake_module_filename");
        assert!(diagnostics[0].message.contains(&format!("`{expected}`")));
        assert!(naming(expected, source).is_empty());
    }
}

#[test]
fn unused_binders_in_tuple_loops_and_fills_have_revisioned_fixes() {
    let source = r#"@fret(1)
fn select(pair: (Int, Int)) -> Int {
    let (used, spare) = pair
    used
}
component Panel() { slot body(value: 1) }
export component Main() {
    col {
        for item, index in [1, 2] key item { text(f"{item}") }
        Panel { fill body(value: ignored) { text("fixed") } }
    }
}
"#;
    let diagnostics = naming("naming.fret", source);
    assert_eq!(
        subjects(source, &diagnostics, "unused_binding"),
        ["spare", "index", "ignored"]
    );
    assert!(
        diagnostics
            .iter()
            .all(|issue| issue.applicability == Some(Applicability::MachineApplicable)),
        "{diagnostics:?}"
    );
    let source = fret_tooling::Source::new("naming.fret", source);
    let fixed = apply_fixes(&source, &diagnostics).unwrap();
    assert!(naming("naming.fret", fixed.text()).is_empty());
}

#[test]
fn references_respect_lexical_scope_and_labels_are_not_reads() {
    let source = r#"@fret(1)
state value: Int = 0
action report(Int)
export component Main() {
    let title = "outer"
    let w = 8dp
    col(w: 100dp) {
        if true {
            let title = "inner"
            text(f"{title}")
        }
        box {
            on click => {
                let next = 1
                set value = next
                emit report(next)
            }
        }
    }
}
"#;
    assert_eq!(
        subjects(source, &naming("main.fret", source), "unused_binding"),
        ["title", "w"]
    );
}

#[test]
fn dot_variant_and_tuple_patterns_track_payload_reads() {
    let source = r#"@fret(1)
enum Reply { Good(value: Int, extra: Int), Empty }
fn display(reply: Reply) -> Int = match reply {
    .Good(value: used, extra: spare) => used,
    .Empty => 0,
}
fn pair(value: (Int, Int)) -> Int = match value {
    (used, unused) => used,
}
"#;
    assert_eq!(
        subjects(source, &naming("main.fret", source), "unused_binding"),
        ["spare", "unused"]
    );
}

#[test]
fn theme_directive_reads_the_nearest_binding() {
    let source = r#"@fret(1)
export tokens Palette { color: Color = #ffffff }
export theme light for Palette {}
export component Main() {
    let choice = light
    col {
        let choice = light
        row @theme(apply: choice) { text("Themed") }
    }
}
"#;
    let diagnostics = naming("theme.fret", source);
    assert_eq!(subjects(source, &diagnostics, "unused_binding"), ["choice"]);
    let issue = diagnostics
        .iter()
        .find(|item| item.code == "unused_binding")
        .unwrap();
    assert_eq!(issue.span.start, source.find("choice").unwrap());
}
