use fret_tooling::{
    Applicability, ByteSpan, Diagnostic, DocumentIndex, RelatedSpan, Source, TextEdit, apply_fixes,
    catalog::{ProjectCatalog, TagScope},
    source_diagnostics,
};
use serde_json::{Value, json};

#[test]
fn diagnostics_keep_the_previous_json_shape_without_optional_fields() {
    let diagnostic = Diagnostic::unresolved("skin.fret", "unavailable");
    assert_eq!(
        serde_json::to_value(&diagnostic).unwrap(),
        json!({
            "severity": "error",
            "code": "E000_COMPILER",
            "uri": "skin.fret",
            "version": null,
            "span": {"start": 0, "end": 0},
            "message": "unavailable",
            "fix": null,
            "edits": []
        })
    );
}

#[test]
fn applicability_and_related_spans_have_stable_wire_values() {
    let mut diagnostic = Diagnostic::unresolved("skin.fret", "unavailable");
    diagnostic.related_spans.push(RelatedSpan {
        uri: "library.fret".into(),
        span: ByteSpan { start: 13, end: 21 },
        message: "Declared here".into(),
    });
    for (applicability, name) in [
        (Applicability::MachineApplicable, "machine_applicable"),
        (Applicability::MaybeIncorrect, "maybe_incorrect"),
        (Applicability::HasPlaceholders, "has_placeholders"),
        (Applicability::Unspecified, "unspecified"),
    ] {
        diagnostic.applicability = Some(applicability);
        let encoded: Value = serde_json::to_value(&diagnostic).unwrap();
        assert_eq!(encoded["applicability"], name);
        assert_eq!(
            encoded["related_spans"],
            json!([{
                "uri": "library.fret",
                "span": {"start": 13, "end": 21},
                "message": "Declared here"
            }])
        );
        assert_eq!(
            serde_json::from_value::<Applicability>(encoded["applicability"].clone()).unwrap(),
            applicability
        );
        assert_eq!(
            serde_json::from_value::<Vec<RelatedSpan>>(encoded["related_spans"].clone()).unwrap(),
            diagnostic.related_spans
        );
    }
}

#[test]
fn diagnostic_spans_are_versioned_and_slice_the_authored_controller_name() {
    let source =
        "@fret(1)\n// Écran 🐿\nexport component Panel() wraps headless::MissingControl { box }\n";
    let index = DocumentIndex::new("panel.fret", source);
    let catalog = ProjectCatalog::default();
    let diagnostics = source_diagnostics(&index, catalog.descriptors(), &TagScope::default());
    let issue = diagnostics
        .into_iter()
        .find(|issue| issue.code.as_str() == "descriptor.unknown-controller")
        .unwrap()
        .into_diagnostic();
    assert_eq!(
        &source[issue.span.start..issue.span.end],
        "headless::MissingControl"
    );
    assert_eq!(issue.version.as_deref(), Some(index.revision()));
    assert!(issue.compact().starts_with("panel.fret:3:"));
}

#[test]
fn editor_diagnostics_classify_fill_syntax_at_the_conflicting_token() {
    let catalog = ProjectCatalog::default();
    for (fill, expected) in [
        ("fill editor()", Some(("E410", ")"))),
        ("fill editor(/* c */)", Some(("E410", ")"))),
        ("fill editor(label: x, _)", Some(("E101", "_"))),
        ("fill editor(label: x, label: x)", Some(("E410", "label"))),
        ("fill editor(label: x, hint: x)", Some(("E207", "x"))),
        ("fill editor(x, x)", Some(("E207", "x"))),
        ("fill editor(_, _)", None),
        ("fill editor(label: title)", None),
        ("fill", None),
    ] {
        let body = if fill == "fill editor(label: title)" {
            "text(title)"
        } else {
            "frame"
        };
        let source = format!(
            "@fret(1)\ncomponent Field() {{ row {{ slot; slot editor(label: \"Edit\", hint: \"Field\") }} }}\nexport component Main() {{ Field() {{ {fill} {{ {body} }} }} }}\n"
        );
        let index = DocumentIndex::new("main.fret", &source);
        let issues = source_diagnostics(&index, catalog.descriptors(), &TagScope::default());
        if let Some((code, token)) = expected {
            let [issue] = issues.as_slice() else {
                panic!("{fill}: {issues:#?}");
            };
            assert_eq!(issue.code.as_str(), code, "{issue:?}");
            let offset = source.rfind(fill).unwrap() + fill.rfind(token).unwrap();
            assert_eq!(
                issue.primary.bytes,
                ByteSpan {
                    start: offset,
                    end: offset + token.len()
                }
            );
        } else {
            assert!(issues.is_empty(), "{fill}: {issues:#?}");
        }
    }
}

#[test]
fn apply_fixes_skips_edits_that_are_not_machine_applicable() {
    let source = Source::new("skin.fret", "before");
    let mut diagnostic = Diagnostic::unresolved(source.uri(), "replace before");
    diagnostic.version = Some(source.version().to_owned());
    diagnostic.edits.push(TextEdit {
        start: 0,
        end: 6,
        replacement: "after".into(),
    });
    for applicability in [
        Applicability::MaybeIncorrect,
        Applicability::HasPlaceholders,
        Applicability::Unspecified,
    ] {
        diagnostic.applicability = Some(applicability);
        assert_eq!(
            apply_fixes(&source, std::slice::from_ref(&diagnostic)).unwrap(),
            source
        );
    }
    diagnostic.applicability = Some(Applicability::MachineApplicable);
    assert_eq!(
        apply_fixes(&source, &[diagnostic.clone(), diagnostic])
            .unwrap()
            .text(),
        "after"
    );
}
