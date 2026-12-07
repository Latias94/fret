use fret_data::{asset::MemoryAssetProvider, parse_blueprint};

use crate::{Diagnostic, Severity, check_blueprint, standard_tags};

fn warnings(source: &str, code: &str) -> Vec<Diagnostic> {
    let source = format!("@fret(1)\n{source}");
    let blueprint = parse_blueprint(&source).expect("lint fixture parses");
    let (compiled, diagnostics) = check_blueprint(
        &blueprint,
        &mut MemoryAssetProvider::default(),
        &standard_tags(),
    );
    assert!(
        compiled.is_some()
            && diagnostics
                .iter()
                .all(|item| item.severity != Severity::Error),
        "lint fixture failed to compile: {diagnostics:?}\n{source}"
    );
    diagnostics
        .into_iter()
        .filter(|item| item.code.starts_with(code) && item.severity == Severity::Warning)
        .collect()
}

fn count(source: &str, code: &str, expected: usize) {
    let diagnostics = warnings(source, code);
    assert_eq!(diagnostics.len(), expected, "{diagnostics:?}\n{source}");
}

#[test]
fn shared_tag_collision_respects_fixed_paint_on_each_target() {
    let rules = "style (button.trigger:active) { bg: #111111 }\n\
                 style (button:hover) { bg: #222222 }";
    for (body, expected) in [
        (r#"button { class: "trigger" }"#, 1),
        (
            r#"button { class: "trigger"; background: #333333 }; button;"#,
            0,
        ),
        (
            r#"button { class: "trigger"; bg: #333333 }; button { class: "trigger" }"#,
            1,
        ),
    ] {
        count(
            &format!("{rules}\ntemplate Main {{ row {{ {body} }} }}"),
            "W112",
            expected,
        );
    }
}

#[test]
fn projected_active_paint_can_lose_to_focus_visible() {
    let source = r#"
style (.option[data-active="true"]) { bg: #111111 }
style (.option:focus-visible) { bg: #222222 }
template Main { select { button("Open") @part(trigger); box @part(content) { text("One") @part(option) { class: "option"; item-key: "one" } } } }
"#;
    let diagnostics = warnings(source, "W112");
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    assert!(diagnostics[0].message.contains(r#"[data-active="true"]"#));
    count(
        &source.replace(
            ":focus-visible",
            r#":focus-visible:not([data-active="true"])"#,
        ),
        "W112",
        0,
    );
    count(
        &source.replace(
            r#".option[data-active="true"]"#,
            r#".option[data-active="false"]"#,
        ),
        "W112",
        0,
    );
}

#[test]
fn projected_active_ring_can_mask_the_keyboard_focus_ring() {
    let source = r#"
style (.option:focus-visible) { ring-width: 2; ring-offset: 1 }
style (.option[data-active="true"]) { ring-width: 1; ring-offset: -1 }
template Main { select { button("Open") @part(trigger); box @part(content) { text("One") @part(option) { class: "option"; item-key: "one" } } } }
"#;
    let diagnostics = warnings(source, "W112");
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    assert!(diagnostics[0].message.contains("`:focus-visible`"));
    assert!(diagnostics[0].message.contains("ring-width"));
    assert!(diagnostics[0].message.contains("ring-offset"));
    count(
        &source.replace(
            r#"[data-active="true"])"#,
            r#"[data-active="true"]:not(:focus-visible))"#,
        ),
        "W112",
        0,
    );
}

#[test]
fn hidden_caption_does_not_name_icon_button() {
    for (properties, expected) in [("aria-hidden: true", 1), ("aria-hidden: false", 0)] {
        let source = format!(
            r#"template Main {{ button {{
                icon {{ path: "M0 0 H10" }}
                box {{ text("Save") {{ {properties} }} }}
            }} }}"#
        );
        count(&source, "W113", expected);
    }
    count(
        r#"template Main { button { text("Hidden") { aria-hidden: true }; text("Save") } }"#,
        "W113",
        0,
    );
}

#[test]
fn splitter_cursor_must_match_declared_resize_axis() {
    for (axis, cursor, expected) in [
        ("vertical", "ew-resize", 1),
        ("vertical", "ns-resize", 0),
        ("horizontal", "ns-resize", 1),
        ("horizontal", "ew-resize", 0),
    ] {
        let controlled = format!(
            r#"style (.handle) {{ cursor: "{cursor}" }}
                template Main {{ split_pane {{
                    orientation: "{axis}"
                    box @part(first); box @part(second); box @part(handle) {{ class: "handle" }}
                }} }}"#
        );
        count(&controlled, "W114", expected);
        let standalone = format!(
            r#"template Main {{ box {{
                role: "separator"; aria-orientation: "{axis}"; focusable: true; cursor: "{cursor}"
            }} }}"#
        );
        count(&standalone, "W114", expected);
    }
}

#[test]
fn primary_enter_dispatches_submit_even_with_a_matching_shortcut() {
    let source = r#"
action save() = "editor.save"
template Main {
    state draft: String = ""
    text_area {
        value <=> draft using enter
        primary-enter-submit: true
        on submit => emit save()
    }
}
"#;
    count(source, "W115", 0);
    for chord in ["Primary+Enter", "Primary+Return", "Primary+S"] {
        let shortcut =
            format!(r#"keymap {{ @shortcut("{chord}", save, allow-in-text-input: true) }}"#);
        count(&format!("{source}\n{shortcut}"), "W115", 0);
    }
    count(
        &source.replace("primary-enter-submit: true", "primary-enter-submit: false"),
        "W115",
        1,
    );
    count(&source.replace("primary-enter-submit: true", ""), "W115", 1);
}

#[test]
fn loop_index_is_an_int_in_keyed_part_bindings() {
    let source = r#"
struct Choice { id: String; label: String }
template Main {
    param items: List<Choice> = []
    param inout selected: String? = null
    listbox {
        value <=>? selected
        for item, index in (items) key (item.id) {
            text(item.label) @part(option) { item-key: index }
        }
    }
}
"#;
    // The linter can still explain the narrowing while the compiler rejects
    // an Int used directly in this text node's item-key property.
    for (selection_kind, expected) in [("String?", 1), ("RowKey?", 0)] {
        let source = source.replace("selected: String?", &format!("selected: {selection_kind}"));
        let blueprint = parse_blueprint(&format!("@fret(1)\n{source}")).unwrap();
        let (_, diagnostics) = check_blueprint(
            &blueprint,
            &mut MemoryAssetProvider::default(),
            &standard_tags(),
        );
        assert!(diagnostics.iter().any(|item| {
            item.severity == Severity::Error
                && item.message.contains("`item-key` expects Text, got `int`")
        }));
        let warnings: Vec<_> = diagnostics
            .iter()
            .filter(|item| item.severity == Severity::Warning && item.code.starts_with("W116"))
            .collect();
        assert_eq!(warnings.len(), expected, "{diagnostics:?}");
        for warning in warnings {
            assert_eq!(warning.related_spans.len(), 2);
        }
    }
    count(
        &source.replace("item-key: index", "item-key: item.id"),
        "W116",
        0,
    );
}

#[test]
fn retained_motion_checks_each_phase_named_in_is() {
    let source = r#"
style (.toast:is(:ending, :focus-visible)) { opacity: 0; @transition(opacity, 120ms, "ease-out") }
template Main { toast_viewport { box @part(item) { class: "toast" } } }
"#;
    count(source, "W117", 1);
    count(
        &format!("{source}\nstyle (.toast:is(:starting, :hover)) {{ opacity: 0 }}"),
        "W117",
        0,
    );
    count(&source.replace(":ending,", ":hover,"), "W117", 0);
    count(
        &source.replace(
            ":is(:ending, :focus-visible)",
            ":not(:ending, :focus-visible)",
        ),
        "W117",
        0,
    );
}

#[test]
fn alert_ancestor_is_preserved_across_template_calls() {
    let source = r#"
template Copy { text("Validation error") { text-overflow: "ellipsis" } }
template Feedback { Copy }
template Main { box { role: "alert"; Feedback } }
"#;
    let diagnostics = warnings(source, "W118");
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    assert_eq!(diagnostics[0].related_spans.len(), 1);
    count(
        &source.replace(r#"role: "alert""#, r#"role: "status""#),
        "W118",
        0,
    );
}

#[test]
fn numeric_value_and_adjustable_actions_are_separate_checks() {
    let missing = warnings(r#"template Main { box { role: "slider" } }"#, "W119");
    assert_eq!(missing.len(), 1, "{missing:?}");
    assert!(missing[0].message.contains("aria-valuenow"));
    assert!(!missing[0].message.contains("aria-valuemin"));
    assert!(!missing[0].message.contains("aria-valuemax"));
    let read_only = warnings(
        r#"template Main { box { role: "slider"; aria-valuenow: 2 } }"#,
        "W119",
    );
    assert_eq!(read_only.len(), 1, "{read_only:?}");
    assert!(read_only[0].message.contains("adjustable actions"));
    assert!(!read_only[0].message.contains("range"));
    count(
        r#"template Main { slider { role: "slider"; box @part(track) { box @part(thumb) { role: "slider" } } } }"#,
        "W119",
        0,
    );
}

#[test]
fn rtl_icon_uses_only_one_directional_transform() {
    for (rules, icon, expected) in [
        ("style (.glyph:rtl) { rotation: 180deg }", "", 1),
        ("style (.glyph) { :rtl { rotation: -180deg } }", "", 1),
        (
            "style (.glyph:is(:rtl, .other)) { rotation: 180deg }",
            "",
            1,
        ),
        ("", "style { :rtl { rotation: 180deg } }", 1),
        ("", "rotation: $(locale.dir) == \"rtl\" ? 180deg : 0deg", 1),
        ("", "rotation: $(locale.dir) == \"rtl\" ? 0deg : 180deg", 0),
        ("style (.glyph:not(:rtl)) { rotation: 180deg }", "", 0),
        ("style (.glyph) { rotation: 180deg }", "", 0),
        ("style (.other:rtl) { rotation: 180deg }", "", 0),
        ("style (.glyph:rtl) { rotation: 90deg }", "", 0),
        (
            "style (.glyph:rtl) { rotation: 180deg }",
            "rotation: 0deg",
            0,
        ),
        (
            "style (.glyph:rtl) { rotation: 180deg }",
            "direction: \"ltr\"",
            0,
        ),
    ] {
        count(
            &format!(
                "{rules}\ntemplate Main {{ icon {{ class: \"glyph\"; path: \"M0 0 H10\"; mirror-rtl: true; {icon} }} }}"
            ),
            "W120",
            expected,
        );
    }
    for (mirror, expected) in [("true", 1), ("false", 0)] {
        count(
            &format!(
                r#"style (.glyph) {{ mirror-rtl: {mirror} }}
style (.glyph:rtl) {{ rotation: 180deg }}
template Main {{ icon {{ class: "glyph"; path: "M0 0 H10" }} }}"#
            ),
            "W120",
            expected,
        );
    }
    count(
        r#"style (.glyph) { mirror-rtl: true }
style (.glyph:rtl) { mirror-rtl: false; rotation: 180deg }
template Main { icon { class: "glyph"; path: "M0 0 H10" } }"#,
        "W120",
        0,
    );
    count(
        r#"template Main { box {
    if ($(locale.dir) == "rtl") { icon { path: "M0 0 H10"; mirror-rtl: true; rotation: 180deg } }
} }"#,
        "W120",
        1,
    );
}

#[test]
fn numeric_range_checks_literal_bounds_and_steps() {
    for (tag, parts) in [
        ("slider", "box @part(track); box @part(thumb)"),
        ("drag_number", "text_input @part(input)"),
    ] {
        for (range, expected) in [
            ("min: 5; max: 4", 1),
            ("min: -2; max: -3", 1),
            ("step: 0", 1),
            ("step: -0.5", 1),
            ("min: 5; max: 5; step: 1", 0),
            ("min: lower; max: 4; step: increment", 0),
        ] {
            count(
                &format!(
                    "template Main {{ param lower: Number = 1; param increment: Number = 1; {tag} {{ {range}; {parts} }} }}"
                ),
                "W121",
                expected,
            );
        }
    }
}

#[test]
fn numeric_stepper_uses_the_same_range_rule() {
    use fret_data::{
        patch::CustomTagSpec,
        schema::{PropSpec, PropType},
    };

    const STEPPER_PROPS: &[PropSpec] = &[
        PropSpec::new("min", PropType::Scalar),
        PropSpec::new("max", PropType::Scalar),
        PropSpec::new("step", PropType::Scalar),
    ];

    let mut tags = standard_tags();
    tags.push(CustomTagSpec::new("stepper", &[]).with_properties(STEPPER_PROPS));
    for (props, expected) in [
        ("min: 2; max: 1; step: 0", 2),
        ("min: 1; max: 2; step: 1", 0),
    ] {
        let source = format!("@fret(1)\ntemplate Main {{ stepper {{ {props} }} }}");
        let blueprint = parse_blueprint(&source).expect("stepper fixture parses");
        let (compiled, diagnostics) =
            check_blueprint(&blueprint, &mut MemoryAssetProvider::default(), &tags);
        assert!(compiled.is_some(), "{diagnostics:?}");
        assert_eq!(
            diagnostics
                .iter()
                .filter(|item| item.code.starts_with("W121"))
                .count(),
            expected
        );
    }
}

#[test]
fn accordion_heading_owns_a_single_interactive_trigger() {
    for (trigger, expected) in [
        (r#"button("Open") @part(trigger) { item-key: "one" }"#, 1),
        (
            r#"box @part(heading) { button("Open") @part(trigger) { item-key: "one" } }"#,
            0,
        ),
        (
            r#"box { role: "heading"; button("Open") @part(trigger) { item-key: "one" } }"#,
            0,
        ),
        (
            r#"box @part(heading) { box @part(trigger) { item-key: "one"; button("Other") } }"#,
            1,
        ),
        (
            r#"box @part(heading) { button("Open") @part(trigger) { item-key: "one" }; button("Other") }"#,
            1,
        ),
        (
            r#"box @part(heading) { box @part(trigger) { item-key: "one"; text("Open"); button("Other") { disabled: true } } }"#,
            0,
        ),
    ] {
        count(
            &format!(
                "template Main {{ accordion {{ {trigger}; box @part(content) {{ item-key: \"one\" }} }} }}"
            ),
            "W122",
            expected,
        );
    }
}

#[test]
fn accordion_heading_may_wrap_mutually_exclusive_triggers() {
    count(
        r#"template Main {
    param compact: Bool = false
    accordion {
        box @part(heading) {
            if (compact) { button("Open") @part(trigger) { item-key: "one" } }
            else { button("Expand section") @part(trigger) { item-key: "one" } }
        }
        box @part(content) { item-key: "one" }
    }
}"#,
        "W122",
        0,
    );
}

#[test]
fn delegated_overlay_close_warns_only_when_both_routes_emit_the_same_action() {
    for (toggle, close_part, dismiss_action, expected) in [
        ("delegate-dismiss: true", "close", "close_overlay", 1),
        ("open: true", "close", "close_overlay", 1),
        (
            "delegate-dismiss: true; delegate-close: true",
            "close",
            "close_overlay",
            0,
        ),
        (
            "delegate-dismiss: true",
            "authored-close",
            "close_overlay",
            0,
        ),
        ("delegate-dismiss: true", "close", "dismiss_overlay", 0),
        ("open: shown", "close", "close_overlay", 1),
        ("open: false", "close", "close_overlay", 0),
        ("default-open: true", "close", "close_overlay", 0),
    ] {
        count(
            &format!(
                r#"action close_overlay() = "overlay.close"
action dismiss_overlay() = "overlay.dismiss"
template Main {{ param shown: Bool = true; dialog {{
    {toggle};
    box @part(content) {{
        on dismiss => emit {dismiss_action}()
        button("Close") @part({close_part}) {{ on click => emit close_overlay() }}
    }}
}} }}"#
            ),
            "W123",
            expected,
        );
    }
}

#[test]
fn scroll_containment_warns_only_for_explicit_inline_editors() {
    for (body, expected) in [
        (r#"text_area { overscroll-behavior: "contain" }"#, 1),
        (r#"text_area { overscroll-behavior: "auto" }"#, 0),
        ("text_area", 0),
        (r#"scroll_view { overscroll-behavior: "contain" }"#, 0),
        (
            r#"dialog { box @part(content) { text_area { overscroll-behavior: "contain" } } }"#,
            0,
        ),
        (
            r#"popover { box @part(trigger) { text_area { overscroll-behavior: "contain" } }; box @part(content) }"#,
            1,
        ),
    ] {
        count(
            &format!("template Main {{ scroll_view {{ {body} }} }}"),
            "W124",
            expected,
        );
    }
    count(
        r#"template Editor { text_area { overscroll-behavior: "contain" } }
template Main { dialog { box @part(content) { Editor } } }"#,
        "W124",
        0,
    );
}
