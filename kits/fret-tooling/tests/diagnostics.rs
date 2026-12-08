use fret_data::{asset::MemoryAssetProvider, parse_blueprint};
use fret_tooling::{
    Applicability, ByteSpan, Diagnostic, RelatedSpan, Source, TextEdit, apply_fixes,
    check_blueprint, check_error, standard_tags,
};
use serde_json::{Value, json};

fn lint(source: &str, code: &str) -> Diagnostic {
    let tags = standard_tags();
    let issues = match parse_blueprint(source) {
        Ok(blueprint) => check_blueprint(&blueprint, &mut MemoryAssetProvider::default(), &tags).1,
        Err(error) => check_error(&error, "skin.fret", &tags),
    };
    issues
        .into_iter()
        .find(|issue| issue.code.starts_with(code))
        .unwrap_or_else(|| panic!("missing {code} in {source}"))
}

fn fragment(source: &str, span: ByteSpan) -> &str {
    &source[span.start..span.end]
}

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
fn related_spans_identify_the_other_authored_locations() {
    let styles = r#"@fret(1)
style (.trigger) { box-shadow: "inset 0 -1 #000000" }
style (.trigger:focus-visible) { inset-shadow-spread: 1px }
style (.trigger:active) { bg: #111111 }
style (.trigger:hover) { bg: #222222 }
template Main { button { class: "trigger" } }
"#;
    let focus = lint(styles, "W106");
    assert!(fragment(styles, focus.span).contains(":focus-visible"));
    assert_eq!(focus.related_spans.len(), 1);
    assert!(fragment(styles, focus.related_spans[0].span).contains("box-shadow"));
    let collision = lint(styles, "W112");
    assert_eq!(collision.related_spans.len(), 2);
    for (site, selector) in collision.related_spans.iter().zip([":active", ":hover"]) {
        assert_eq!(site.uri, collision.uri);
        assert!(fragment(styles, site.span).contains(selector));
        assert!(!site.message.is_empty());
    }
    let parts = "@fret(1)\ntemplate Main { dialog { box @part(content) @part(content) } }";
    let duplicate = lint(parts, "W110");
    assert_eq!(duplicate.related_spans.len(), 1);
    let original = duplicate.related_spans[0].span;
    assert_eq!(fragment(parts, original), "@part(content)");
    assert_eq!(fragment(parts, duplicate.span), "@part(content)");
    assert!(original.end < duplicate.span.start);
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
