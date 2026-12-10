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
fn numeric_range_checks_static_multi_thumb_spacing_without_guessing_dynamic_values() {
    let source = r#"template Main {
    slider {
        min: 0
        max: 5
        step: 2
        min-steps-between-values: 3
        box @part(track)
        box @part(thumb)
        box @part(thumb)
    }
}"#;
    let code = "W121_IMPOSSIBLE_THUMB_SPACING";
    let hits = warnings(source, code);
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].related_spans.len(), 3);
    for (old, new, expected) in [
        ("max: 5", "max: 6", 0),
        ("max: 5", "max: 10", 0),
        (
            "min-steps-between-values: 3",
            "min-steps-between-values: 2.9",
            0,
        ),
    ] {
        count(&source.replace(old, new), code, expected);
    }
    let three_thumbs = source.replace("max: 5", "max: 10").replace(
        "box @part(track)",
        "box @part(track)\n        box @part(thumb)",
    );
    count(&three_thumbs, code, 1);
    count(&three_thumbs.replace("max: 10", "max: 12"), code, 0);
    for field in ["min: 0", "max: 5", "step: 2", "min-steps-between-values: 3"] {
        let (prop, _) = field.split_once(':').unwrap();
        count(
            &format!(
                "extern bound: Number\n{}",
                source.replace(field, &format!("{prop}: bound"))
            ),
            code,
            0,
        );
    }
    count(
        &format!(
            "extern range: Bool\n{}",
            source.replacen("box @part(thumb)", "if (range) { box @part(thumb) }", 1)
        ),
        code,
        0,
    );
}

#[test]
fn current_indicator_conflicts_are_reported_only_for_coexisting_interactive_rules() {
    for (prior, later, expected) in [
        (r#"[data-current="true"]"#, ":active", 1),
        ("[aria-current]", ":active", 1),
        (r#"[data-current="true"]"#, ":disabled", 1),
        (r#"[data-current="true"]:not(:disabled)"#, ":disabled", 0),
        (
            r#"[data-current="true"]"#,
            r#":active:not([data-current="true"])"#,
            0,
        ),
        (":focus-visible", ":active", 1),
        (":focus-visible", ":active:focus-visible", 0),
        (":selected", ":hover", 1),
        (":selected", ":hover:not(:selected)", 0),
        (":selected", ":focus-visible", 0),
        (":selected", ":disabled", 0),
        (":selected", ":drag-over", 0),
        (":checked", ":hover", 1),
        (":checked", ":active", 1),
        (":checked", ":focus-visible", 0),
        (":checked", ":disabled", 0),
        (":checked", ":indeterminate:active", 0),
    ] {
        count(
            &format!(
                r#"style (.option{prior}) {{ border-color: #111111 }}
style (.option{later}) {{ border-color: #222222 }}
template Main {{ button {{ class: "option" }} }}"#
            ),
            "W150",
            expected,
        );
    }
    count(
        r#"style (.field[aria-invalid="true"]) { border-color: #aa0000 }
style (.field:focus-visible) { border-color: #0055cc }
template Main { text_input { class: "field" } }"#,
        "W150",
        0,
    );
}

#[test]
fn state_indicator_precedence_uses_layers_before_source_order() {
    let source = r#"
style layer overrides (.option:hover) { ring-width: 0 }
style layer components (.option:focus-visible) { ring-width: 2 }
template Main { button { class: "option" } }
"#;
    count(source, "W150", 1);
    count(&source.replace("layer overrides", "layer base"), "W150", 0);
    count(
        &source.replace(":hover)", ":hover:not(:focus-visible))"),
        "W150",
        0,
    );
    count(
        &source.replace(
            "template Main",
            "style layer overrides (.option:hover:focus-visible) { ring-width: 2 }\ntemplate Main",
        ),
        "W150",
        0,
    );
}

#[test]
fn cascade_lint_detects_nested_palette_state_clobber_and_honors_guards() {
    let source = r#"style (.option) {
    [data-active="true"] { inset-shadow-color: #111111; inset-shadow-spread: 2px }
    :active { inset-shadow-color: #222222; inset-shadow-spread: 1px }
}
template Main { command_palette {
    text_input @part(input)
    col @part(content) { box @part(option) { class: "option"; item-key: "one" } }
} }"#;
    let hits = warnings(source, "W150");
    assert_eq!(hits.len(), 1, "{hits:?}");
    for property in ["inset-shadow-color", "inset-shadow-spread"] {
        assert!(hits[0].message.contains(property));
    }
    assert_eq!(hits[0].related_spans.len(), 1);
    count(
        &source.replace(
            ":active {",
            r#":active:not(:disabled, [data-active="true"]) {"#,
        ),
        "W150",
        0,
    );
    count(&source.replace("\n}\ntemplate", "\n    :active[data-active=\"true\"] { inset-shadow-color: #111111; inset-shadow-spread: 2px }\n}\ntemplate"), "W150", 0);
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

#[test]
fn linked_modal_requires_an_effective_exit() {
    for (open, handler, expected) in [
        ("open: true", "", 1),
        ("open: visible", "", 1),
        ("open: false", "", 0),
        ("open <=> visible", "", 0),
        ("", "", 0),
        ("open: true", "on close => emit finish()", 0),
    ] {
        count(
            &format!(
                r#"action finish() = "modal.close"
template Panel {{
    param inout shown: Bool = false
    event dismiss()
    dialog {{
        open <=>? shown
        box @part(content) {{ on dismiss => emit self::dismiss() }}
    }}
}}
template Wrapper {{
    param inout open: Bool = false
    event close()
    Panel(shown <=>? open) {{ on dismiss => emit self::close() }}
}}
template Main {{ state visible: Bool = true; Wrapper({open}) {{ {handler} }} }}"#,
            ),
            "W125",
            expected,
        );
    }
    for tag in ["dialog", "alert_dialog", "sheet", "drawer"] {
        count(
            &format!("template Main {{ {tag} {{ open: true; box @part(content) }} }}"),
            "W125",
            1,
        );
    }
}

#[test]
fn linked_float_writes_resolve_to_the_terminal_domain() {
    for (declaration, binding, property, expected) in [
        ("state amount: Int = 4", "value <=> amount", "", 1),
        ("extern amount: Int", "value <=> amount", "", 1),
        ("state amount: Number = 4", "value <=> amount", "", 0),
        ("state amount: Int = 4", "value: amount", "", 0),
        (
            "state amount: Int = 4",
            "value <=> amount",
            "integer: true;",
            0,
        ),
    ] {
        let source = format!(
            "@fret(1)\n{declaration}\n\
template Scrub {{\n\
    param inout value: Number? = null\n\
    state fallback: Number = 0\n\
    drag_number {{ value <=>? value ?? fallback; {property} text_input @part(input) }}\n\
}}\n\
template Wrapper {{ param inout value: Number? = null; Scrub(value <=>? value) }}\n\
template Main {{ Wrapper({binding}) }}"
        );
        let blueprint = parse_blueprint(&source).expect("lint fixture parses");
        let (compiled, diagnostics) = check_blueprint(
            &blueprint,
            &mut MemoryAssetProvider::default(),
            &standard_tags(),
        );
        if expected == 0 {
            assert!(
                compiled.is_some()
                    && diagnostics
                        .iter()
                        .all(|item| item.severity != Severity::Error),
                "unexpected compile error: {diagnostics:?}\n{source}"
            );
        }
        let w126: Vec<_> = diagnostics
            .into_iter()
            .filter(|item| item.code.starts_with("W126") && item.severity == Severity::Warning)
            .collect();
        assert_eq!(w126.len(), expected, "{w126:?}\n{source}");
    }
    let slider_source = "@fret(1)\ntemplate Main { state amount: Int = 4; slider { value <=> amount; box @part(track); box @part(thumb) } }";
    let blueprint = parse_blueprint(slider_source).expect("lint fixture parses");
    let (_, diagnostics) = check_blueprint(
        &blueprint,
        &mut MemoryAssetProvider::default(),
        &standard_tags(),
    );
    let w126: Vec<_> = diagnostics
        .into_iter()
        .filter(|item| item.code.starts_with("W126") && item.severity == Severity::Warning)
        .collect();
    assert_eq!(w126.len(), 1, "{w126:?}");
}

#[test]
fn linked_interactive_constants_require_a_writer_or_request_route() {
    for (value, props, handler, expected) in [
        ("checked: true", "", "", 1),
        ("checked: false", "", "", 1),
        ("checked <=> enabled", "", "", 0),
        ("checked: enabled", "", "", 0),
        ("checked: true", "disabled: true;", "", 0),
        ("checked: true", "read-only: true;", "", 0),
        (
            "checked: true",
            "",
            "on request(next) => emit change(next)",
            0,
        ),
    ] {
        count(
            &format!(
                r#"action change(Bool) = "switch.change"
template Switch {{
    param inout checked: Bool
    event request(Bool)
    switch {{
        value <=>? checked
        {props}
        on change(next) => emit self::request(next)
        box @part(trigger)
    }}
}}
template Main {{ state enabled: Bool = true; Switch({value}) {{ {handler} }} }}"#,
            ),
            "W127",
            expected,
        );
    }
    count(
        "template Main { slider { value: 50; box @part(track); box @part(thumb) } }",
        "W127",
        1,
    );
    count(
        "template Main { slider { default-value: 50; box @part(track); box @part(thumb) } }",
        "W127",
        0,
    );
}

#[test]
fn transient_visual_externs_match_boolean_path_segments() {
    for state in [
        "hover",
        "hovered",
        "pressed",
        "focused",
        "focus_visible",
        "focus-visible",
    ] {
        count(
            &format!(
                r#"extern readonly visual: Bool = "inspector.row.{state}"
template Main {{ box {{ when: visual }} }}"#
            ),
            "W128",
            1,
        );
    }
    count(
        r#"extern focused_document: Bool = "editor.focused_document"
extern hover_help: String = "editor.hover"
template Main { state hovered: Bool = false; box }"#,
        "W128",
        0,
    );
}

#[test]
fn small_inline_icon_requires_compensation_for_a_subpixel_stroke() {
    for (size, stroke, view_box, expected) in [
        (12, 1.5, "", 1),
        (16, 1.0, "", 1),
        (12, 1.5, r#"view-box: "0 0 12 12";"#, 0),
        (12, 2.0, "", 0),
        (12, 0.0, "", 0),
        (17, 1.0, "", 0),
    ] {
        count(
            &format!(
                r#"template Main {{ icon {{ path: "M2 8 H14"; width: {size}px; height: {size}px; stroke-width: {stroke}; {view_box} }} }}"#,
            ),
            "W129",
            expected,
        );
    }
    // Non-square view-box uses contain scaling min(w/vb_w, h/vb_h), and dynamic view-box stays unknown.
    count(
        r#"template Main { icon { path: "M0 4 H16"; width: 16px; height: 8px; stroke-width: 1.0; view-box: "0 0 16 8" } }"#,
        "W129",
        0,
    );
    count(
        r#"template Main { icon { path: "M4 0 V16"; width: 8px; height: 16px; stroke-width: 1.0; view-box: "0 0 8 16" } }"#,
        "W129",
        0,
    );
    count(
        r#"template Main { icon { path: "M0 4 H32"; width: 16px; height: 8px; stroke-width: 1.0; view-box: "0 0 32 8" } }"#,
        "W129",
        1,
    );
    count(
        r#"extern vb: String
template Main { icon { path: "M2 6 H10"; width: 12px; height: 12px; stroke-width: 1.0; view-box: vb } }"#,
        "W129",
        0,
    );
}

#[test]
fn linked_template_analysis_memoizes_acyclic_diamond_graphs() {
    let mut source = String::from("@fret(1)\ntemplate L20 { box { width: 10px; height: 10px } }\n");
    for level in (0..20).rev() {
        let next = level + 1;
        source.push_str(&format!(
            "template L{level} {{ col {{ L{next}(); L{next}() }} }}\n"
        ));
    }
    source.push_str("template Main { L0() }\n");
    let blueprint = parse_blueprint(&source).expect("diamond fixture parses");
    let (_, diagnostics) = check_blueprint(
        &blueprint,
        &mut MemoryAssetProvider::default(),
        &standard_tags(),
    );
    assert!(
        diagnostics.iter().all(|d| d.severity != Severity::Error),
        "{diagnostics:?}"
    );
    let visits = super::linked::last_linked_template_visits();
    assert!(
        visits <= 64,
        "expected memoized DAG visits <= 64, got {visits}"
    );
}

#[test]
fn linked_coalesce_spines_follow_left_to_right_supply_and_write_semantics() {
    // 1. First omitted + second readonly true -> W125
    count(
        r#"template Sheet {
    param inout outer: Bool? = null
    param inout inner: Bool? = null
    dialog {
        open <=>? outer ?? inner
        box @part(content) { text("Locked") }
    }
}
template Main { Sheet(inner: true) }"#,
        "W125",
        1,
    );
    // 2. First omitted + second explicit null + third constant true -> W127
    count(
        r#"template Toggle {
    param inout a: Bool? = null
    param inout b: Bool? = null
    param inout c: Bool? = null
    switch {
        value <=>? a ?? b ?? c
        box @part(trigger)
    }
}
template Main { Toggle(b: null, c: true) }"#,
        "W127",
        1,
    );
    // 3. First omitted + second two-way Int binding -> W126
    let int_source = "@fret(1)\nstate count: Int = 4\n\
template Scrub {\n\
    param inout a: Number? = null\n\
    param inout b: Number? = null\n\
    state fallback: Number = 0\n\
    drag_number { value <=>? a ?? b ?? fallback; text_input @part(input) }\n\
}\n\
template Main { Scrub(b <=> count) }";
    let blueprint = parse_blueprint(int_source).unwrap();
    let (_, diagnostics) = check_blueprint(
        &blueprint,
        &mut MemoryAssetProvider::default(),
        &standard_tags(),
    );
    assert_eq!(
        diagnostics
            .iter()
            .filter(|d| d.code.starts_with("W126"))
            .count(),
        1,
        "{diagnostics:?}"
    );
    // 4. First explicit null + terminal local state fallback -> no false W126/W127
    count(
        r#"template Toggle {
    param inout a: Bool? = null
    state fallback: Bool = false
    switch {
        value <=>? a ?? fallback
        box @part(trigger)
    }
}
template Main { Toggle(a: null) }"#,
        "W127",
        0,
    );
    // 5. All omitted + terminal local state fallback -> W125 = 0
    count(
        r#"template Sheet {
    param inout outer: Bool? = null
    state fallback: Bool = true
    dialog {
        open <=>? outer ?? fallback
        box @part(content) { text("Writable") }
    }
}
template Main { Sheet() }"#,
        "W125",
        0,
    );
}

#[test]
fn linked_conditional_handlers_inspect_lowered_event_if_and_event_match() {
    for (subscribed, expected) in [(false, 1), (true, 0)] {
        let on_close = if subscribed {
            "on close => emit close_modal()"
        } else {
            ""
        };
        count(
            &format!(
                r#"action close_modal() = "modal.close"
template Sheet {{
    param open: Bool = true
    event close()
    dialog {{
        open: open
        on dismiss => {{
            if (true) {{
                emit self::close()
            }}
        }}
        box @part(content) {{ text("Dialog") }}
    }}
}}
template Main {{ Sheet(open: true) {{ {on_close} }} }}"#
            ),
            "W125",
            expected,
        );
        let on_req = if subscribed {
            "on request(next) => emit apply(next)"
        } else {
            ""
        };
        count(
            &format!(
                r#"action apply(Bool) = "switch.apply"
template Toggle {{
    param checked: Bool = true
    event request(Bool)
    switch {{
        value: checked
        on change(next) => {{
            match (next) {{
                true => emit self::request(next)
                _ => emit self::request(next)
            }}
        }}
        box @part(trigger)
    }}
}}
template Main {{ Toggle(checked: true) {{ {on_req} }} }}"#
            ),
            "W127",
            expected,
        );
    }
}

#[test]
fn normal_param_reads_use_omitted_defaults_and_child_content_keeps_lexical_frame() {
    // Normal param read `open: shown` uses default `true` -> W125
    count(
        r#"template Sheet {
    param shown: Bool = true
    dialog {
        open: shown
        box @part(content) { text("Default open") }
    }
}
template Main { Sheet() }"#,
        "W125",
        1,
    );
    // Normal param read `disabled: locked` / `read-only: locked` uses default `true` -> W127 = 0
    for prop in ["disabled", "read-only"] {
        count(
            &format!(
                r#"template Toggle {{
    param locked: Bool = true
    switch {{
        value: true
        {prop}: locked
        box @part(trigger)
    }}
}}
template Main {{ Toggle() }}"#
            ),
            "W127",
            0,
        );
    }
    // Child template supplying @part(content) resolves `emit self::close()` in its own lexical frame.
    count(
        r#"action close_modal() = "modal.close"
template Panel {
    event close()
    box @part(content) {
        on dismiss => emit self::close()
        text("Inner")
    }
}
template Sheet {
    dialog {
        open: true
        Panel() { on close => emit close_modal() }
    }
}
template Main { Sheet() }"#,
        "W125",
        0,
    );
    count(
        r#"action close_modal() = "modal.close"
template Panel {
    event close()
    box @part(content) {
        on dismiss => emit self::close()
        text("Inner")
    }
}
template Sheet {
    event close()
    dialog {
        open: true
        Panel()
    }
}
template Main { Sheet() { on close => emit close_modal() } }"#,
        "W125",
        1,
    );
    // W128 checks terminal leaf segment only (not intermediate namespace `hover`).
    count(
        r#"extern readonly help: Bool = "settings.hover.enabled"
template Main { box { when: help } }"#,
        "W128",
        0,
    );
    count(
        r#"extern readonly row_focus: Bool = "inspector.row.is_focused"
template Main { box { when: row_focus } }"#,
        "W128",
        1,
    );
}

#[test]
fn w136_runtime_data_selector_variant_flags_unknown_and_wrong_case_data_attrs() {
    // 1. Runtime closed-domain data-* attributes compile silently -> W136 catches wrong case / typos!
    let diags = warnings(
        r#"style (.panel[data-orientation="Vertical"]) { bg: #111111 }
style (.panel[data-orientation="horizontal"]) { bg: #222222 }
template Main { box { class: "panel" } }"#,
        "W136",
    );
    assert_eq!(diags.len(), 1, "{diags:?}");
    assert!(
        diags[0]
            .fix
            .as_deref()
            .is_some_and(|fix| fix.contains(r#"[data-orientation="vertical"]"#)),
        "expected case-insensitive suggestion: {diags:?}"
    );

    // 2. Unknown data-side / data-drop-zone inside :is(...) -> W136
    count(
        r#"style (.tip:is([data-side="above"], [data-side="top"])) { bg: #333333 }
style (.row[data-drop-zone="inside"]) { bg: #444444 }
style (.row[data-drop-zone="over"]) { bg: #555555 }
template Main { box { class: "tip" }; box { class: "row" } }"#,
        "W136",
        2,
    );

    // 3. Valid runtime boolean & placement values -> W136 = 0
    count(
        r#"style (.item[data-active="true"][data-side="bottom"][data-align="start"]) { bg: #111111 }
style (.item[data-disabled="false"][data-instant="group"]) { bg: #222222 }
template Main { box { class: "item" } }"#,
        "W136",
        0,
    );
}

#[test]
fn w136_reports_each_invalid_predicate_at_its_source_span() {
    let source = r#"
style (.panel:is([data-orientation="Vertical"], [data-orientation="horizontal"])) {
    [data-side="above"][data-align="left"] { bg: #111111 }
}
style (.panel[data-orientation="Vertical"][data-side="above"]) { bg: #222222 }
template Main { box { class: "panel" } }
"#;
    let diagnostics = warnings(source, "W136");
    let source = format!("@fret(1)\n{source}");
    let predicates: Vec<_> = diagnostics
        .iter()
        .map(|issue| &source[issue.span.start..issue.span.end])
        .collect();
    assert_eq!(
        predicates,
        [
            r#"[data-orientation="Vertical"]"#,
            r#"[data-side="above"]"#,
            r#"[data-align="left"]"#,
            r#"[data-orientation="Vertical"]"#,
            r#"[data-side="above"]"#,
        ]
    );
}

#[test]
fn w136_resolves_closed_domains_at_unique_projection_targets() {
    let source = r#"
style (.thumb[data-state="checked"]) { bg: #111111 }
style (.thumb[data-state="on"]) { bg: #222222 }
style (.option[data-member-edge="center"]) { bg: #111111 }
style (.option[data-member-edge="middle"]) { bg: #222222 }
template Main {
    col {
        switch {
            button @part(trigger)
            box @part(thumb) { class: "thumb" }
        }
        drag_number {
            text_input @part(input) {
                style ([data-state="open"]) { bg: #111111 }
                style ([data-state="editing"]) { bg: #222222 }
                style ([data-scrubbing="false"]) { bg: #333333 }
                style ([data-scrubbing="true"]) { bg: #444444 }
            }
        }
        select {
            button @part(trigger)
            col @part(content) {
                box @part(option) { class: "option"; item-key: "one" }
            }
        }
    }
}"#;
    let diagnostics = warnings(source, "W136");
    assert_eq!(diagnostics.len(), 4, "{diagnostics:?}");
    for invalid in [
        "data-state=checked",
        "data-state=open",
        "data-member-edge=center",
        "data-scrubbing=false",
    ] {
        assert!(
            diagnostics
                .iter()
                .any(|item| item.message.contains(invalid)),
            "{invalid}: {diagnostics:?}"
        );
    }
}

#[test]
fn w136_leaves_forwarded_authored_and_ambiguous_state_values_alone() {
    let source = r#"
@style-facts { data-side: String }
style (.ambiguous[data-state="checked"]) { bg: #111111 }
style (.forwarded[data-visual-focus-visible-within="true"]) { bg: #111111 }
style (.authored[data-side="custom"]) { bg: #111111 }
template Main {
    col {
        switch {
            button @part(trigger)
            box @part(thumb) { class: "ambiguous" }
        }
        box { class: "ambiguous" }
        checkbox &source { button @part(trigger) }
        switch {
            button @part(trigger)
            box @part(thumb) @visual-from(&source, focus-visible-within) { class: "forwarded" }
        }
        box @fact(data-side, "custom") { class: "authored" }
    }
}"#;
    count(source, "W136", 0);
}

#[test]
fn w136_enforces_hud_and_collection_domains_with_visual_from() {
    let source = r#"
style (.forwarded[data-open="opened"]) { bg: #111111 }
style (.forwarded[data-visual-focus-visible-within="false"]) { bg: #111111 }
style (.leaf[data-tree-focused="false"]) { bg: #111111 }
style (.carousel[data-autoplay="on"]) { bg: #111111 }
template Main {
    col {
        button &source
        box @visual-from(&source, focus-visible-within) { class: "forwarded" }
        box { class: "leaf carousel" }
        hold_button {
            button @part(trigger) {
                style ([data-state="pressed"]) { bg: #111111 }
            }
        }
        typewriter { style ([data-state="holding"]) { bg: #111111 } }
        input_capture { style ([data-state="running"]) { bg: #111111 } }
        slot_transfer {
            style ([data-state="picked"]) { bg: #111111 }
            style ([data-preview-rejected="false"]) { bg: #111111 }
            style ([data-drop-rejected="rejected"]) { bg: #111111 }
        }
    }
}"#;
    count(source, "W136", 10);
    let valid = source
        .replace(r#"data-open="opened""#, r#"data-open="true""#)
        .replace(r#"="false""#, r#"="true""#)
        .replace(r#"data-autoplay="on""#, r#"data-autoplay="paused""#)
        .replace(r#"data-state="pressed""#, r#"data-state="ready""#)
        .replace(r#"data-state="holding""#, r#"data-state="revealing""#)
        .replace(r#"data-state="running""#, r#"data-state="capturing""#)
        .replace(r#"data-state="picked""#, r#"data-state="active""#)
        .replace(
            r#"data-drop-rejected="rejected""#,
            r#"data-drop-rejected="true""#,
        );
    count(&valid, "W136", 0);
}

#[test]
fn negative_overlay_close_delay_flags_numeric_and_duration_literals() {
    for tag in ["tooltip", "hover_card"] {
        for (delay, expected) in [("-1", 1), ("-50ms", 1), ("0", 0), ("20ms", 0), ("delay", 0)] {
            count(
                &format!(
                    r#"
extern delay: Number
template Main {{ {tag} {{
    close-delay: {delay}
    button @part(trigger)
    box @part(content)
}} }}"#
                ),
                "W151",
                expected,
            );
        }
    }
}

#[test]
fn duplicate_accessible_name_allows_mutually_exclusive_fallbacks() {
    let source = r#"
extern has_title: Bool
template Main {
    col {
        text &title("Title")
        button { labelled-by: &title; aria-label: "Fallback" }
    }
}"#;
    let hits = warnings(source, "W152");
    assert_eq!(hits.len(), 1, "{hits:?}");
    assert_eq!(hits[0].related_spans.len(), 1);
    count(
        &source.replace(
            r#"labelled-by: &title; aria-label: "Fallback""#,
            r#"labelled-by: has_title ? &title : null; aria-label: has_title ? null : "Fallback""#,
        ),
        "W152",
        0,
    );
    count(&source.replace("labelled-by: &title; ", ""), "W152", 0);
}

#[test]
fn modal_exit_lints_accept_both_open_change_spellings() {
    count(
        r#"action close_modal(Bool) = "modal.close"
template Main {
    dialog {
        open: true
        on open_change(next) => emit close_modal(next)
        box @part(content) { text("Body") }
    }
}"#,
        "W125",
        0,
    );
    count(
        r#"action close_modal(Bool) = "modal.close"
template Main {
    dialog {
        open: true
        on open_change(next) => emit close_modal(next)
        box @part(content) { text("Body") }
    }
}"#,
        "W108",
        0,
    );
}

#[test]
fn w137_virtual_collection_adapter_contract() {
    // 1. Conditional @virtual(..., when: ...) viewport with unguarded `for ... @virtual` -> W137
    count(
        r#"template Main {
    param virtualized: Bool = false
    select @virtual(adapter: "select.options", when: virtualized) {
        button @part(trigger) { label: "Pick" }
        box @part(content) {
            for item @virtual(adapter: "select.options", capacity: 16) {
                box @part(option) { text(item.label) }
            }
        }
    }
}"#,
        "W137",
        1,
    );

    // 2. Conditional @virtual(..., when: ...) viewport with guarded `if (virtualized) { for ... @virtual }` -> W137 = 0
    count(
        r#"template Main {
    param virtualized: Bool = false
    select @virtual(adapter: "select.options", when: virtualized) {
        button @part(trigger) { label: "Pick" }
        box @part(content) {
            if (virtualized) {
                for item @virtual(adapter: "select.options", capacity: 16) {
                    box @part(option) { text(item.label) }
                }
            }
        }
    }
}"#,
        "W137",
        0,
    );

    // 3. Virtual command_palette omitting authored-results -> W137
    count(
        r#"template Main {
    command_palette @virtual(adapter: "command-palette.options") {
        box @part(content) {
            text_input @part(input) { aria-label: "Filter" }
            for item @virtual(adapter: "command-palette.options", capacity: 16) {
                button @part(option) { label: item.label }
            }
        }
    }
}"#,
        "W137",
        1,
    );

    // 4. Virtual command_palette with authored-results enabled (literal or expression) -> W137 = 0
    count(
        r#"template Main {
    param virtualized: Bool = false
    command_palette @virtual(adapter: "command-palette.options", when: virtualized) {
        authored-results: virtualized
        box @part(content) {
            text_input @part(input) { aria-label: "Filter" }
            if (virtualized) {
                for item @virtual(adapter: "command-palette.options", capacity: 16) {
                    button @part(option) { label: item.label }
                }
            }
        }
    }
}"#,
        "W137",
        0,
    );

    // 5. Virtual command_palette with literal authored-results: false -> W137 = 1
    count(
        r#"template Main {
    command_palette @virtual(adapter: "command-palette.options") {
        authored-results: false
        box @part(content) {
            text_input @part(input) { aria-label: "Filter" }
            for item @virtual(adapter: "command-palette.options", capacity: 16) {
                button @part(option) { label: item.label }
            }
        }
    }
}"#,
        "W137",
        1,
    );
}

#[test]
fn w138_unqualified_enum_case_in_expr_flags_silent_datastore_reads() {
    // 1. Unqualified enum variant (both PascalCase and wrong-case lowercase) in `==`, reversed `!=`, and non-nullable `??` -> W138
    let diags = warnings(
        r#"enum Polarity { Buff, Debuff }
template Main {
    param kind: Polarity = Buff
    let a = kind == Debuff
    let b = Buff != kind
    let c = kind ?? Buff
    let d = kind != debuff
    text(a || b || d ? "x" : "y") { key: "out" }
}"#,
        "W138",
    );
    assert_eq!(diags.len(), 4, "{diags:?}");
    assert!(diags[0].message.contains("Polarity::Debuff"), "{diags:?}");
    assert!(diags[1].message.contains("Polarity::Buff"), "{diags:?}");
    assert!(diags[2].message.contains("Polarity::Buff"), "{diags:?}");
    assert!(diags[3].message.contains("Polarity::Debuff"), "{diags:?}");

    // 2. Qualified enum cases, nullable `??`, and lowercase locals -> W138 = 0
    count(
        r#"enum Polarity { Buff, Debuff }
template Main {
    param kind: Polarity = Buff
    param maybe: Polarity? = null
    let debuff = Polarity::Debuff
    let a = kind == Polarity::Debuff
    let b = kind == debuff
    let c = maybe ?? Buff
    text(a || b ? "x" : "y") { key: "out" }
}"#,
        "W138",
        0,
    );
}

#[test]
fn w138_qualifies_button_size_comparisons_at_the_authored_name() {
    let source = r#"enum ButtonSize { Md, Icon }
enum OtherSize { Icon, OtherOnly }
template Main {
    param size: ButtonSize = Md
    if (size != icon || (!has_slot("prefix") && !has_slot("suffix"))) {
        text("caption")
    }
    if ((IcOn) == size) { box }
    if (size != ButtonSize::Icon || size == otheronly) { box }
    box {
        let icon: ButtonSize = ButtonSize::Icon
        if (size != icon) { text("local") }
    }
    box {
        let icon = host_size
        if (size != icon) { text("inferred local") }
    }
}"#;
    let diagnostics = warnings(source, "W138");
    assert_eq!(diagnostics.len(), 2, "{diagnostics:?}");
    let source = crate::Source::new("<source>", format!("@fret(1)\n{source}"));
    for (issue, authored) in diagnostics.iter().zip(["icon", "IcOn"]) {
        assert_eq!(&source.text()[issue.span.start..issue.span.end], authored);
        assert_eq!(
            issue.applicability,
            Some(crate::Applicability::MachineApplicable)
        );
        assert_eq!(issue.edits.len(), 1);
        assert_eq!(issue.edits[0].replacement, "ButtonSize::Icon");
    }
    let fixed = crate::apply_fixes(&source, &diagnostics).unwrap();
    assert!(fixed.text().contains("if ((ButtonSize::Icon) == size)"));
    count(fixed.text().strip_prefix("@fret(1)\n").unwrap(), "W138", 0);
}

#[test]
fn w138_fix_uses_the_visible_import_spelling_for_the_linked_enum() {
    use fret_data::asset::{AssetBytes, AssetUri, LoadOutcome, load_blueprint};
    use std::sync::Arc;

    let check = |source: &str| {
        let mut provider = MemoryAssetProvider::default();
        provider
            .insert(
                "sizes.fret",
                AssetBytes::Static(b"@fret(1)\nexport enum ButtonSize { Md, Icon }"),
            )
            .unwrap();
        let uri = AssetUri::new("entry.fret").unwrap();
        provider
            .insert(
                uri.as_str(),
                AssetBytes::Shared(Arc::from(source.as_bytes())),
            )
            .unwrap();
        let LoadOutcome::Ready(blueprint) = load_blueprint(&mut provider, &uri).unwrap() else {
            panic!("entry should load");
        };
        let (compiled, diagnostics) = check_blueprint(&blueprint, &mut provider, &standard_tags());
        assert!(compiled.is_some(), "{diagnostics:?}");
        assert!(
            diagnostics
                .iter()
                .all(|item| item.severity != Severity::Error),
            "{diagnostics:?}"
        );
        diagnostics
            .into_iter()
            .filter(|item| item.code.starts_with("W138"))
            .collect::<Vec<_>>()
    };
    for (import, spelling) in [
        (
            r#"import { ButtonSize as SizeChoice } from "sizes.fret""#,
            "SizeChoice",
        ),
        (r#"import "sizes.fret" as sizes"#, "sizes::ButtonSize"),
    ] {
        let source = crate::Source::new(
            "entry.fret",
            format!(
                "@fret(1)\n{import}\nenum ButtonSize {{ Md, Other }}\n\
                 template Main {{ param size: {spelling} = Md; if (size != icon) {{ box }} }}"
            ),
        );
        let issues = check(source.text());
        assert_eq!(issues.len(), 1, "{issues:?}");
        assert_eq!(issues[0].edits.len(), 1, "{issues:?}");
        assert_eq!(issues[0].edits[0].replacement, format!("{spelling}::Icon"));
        let fixed = crate::apply_fixes(&source, &issues).unwrap();
        assert_ne!(source.text(), fixed.text());
        assert!(check(fixed.text()).is_empty());
    }
}

#[test]
fn w148_reports_statically_faulting_arithmetic_with_dynamic_values() {
    let source = r#"fn advance(value: Int) -> Int = value + 3
const high: Int = advance(2)
const low: Int = 1
template Main {
    param value: Number = 5.0
    param whole: Int = 5
    param limit: Number = 10.0
    param width: Length = 12px
    let divisor = value / (-0.0)
    let remainder = whole % 0
    let bounded = clamp(value, (2 + 3), -1.0)
    let exact = clamp(whole, 9_007_199_254_740_993, 9_007_199_254_740_992)
    let named = clamp(whole, high, low)
    let dynamic = value / limit
    let ranged = clamp(value, limit, 1.0)
    let ordered = clamp(value, -1.0, 1.0)
    let equal = clamp(value, 1.0, 1.0)
    box { width: clamp(24px, width, 12px) }
    box { width: clamp(2rem, width, 24px) }
    box {
        let high = whole
        text(f"{clamp(whole, high, low)}")
    }
    text(f"{divisor} {remainder} {bounded} {exact} {named} {dynamic} {ranged} {ordered} {equal}")
}"#;
    let issues = warnings(source, "W148");
    assert_eq!(issues.len(), 6, "{issues:?}");
    assert!(issues.iter().all(|issue| issue.edits.is_empty()));
    assert!(issues[0].message.contains("division"), "{issues:?}");
    assert!(issues[1].message.contains("remainder"), "{issues:?}");
    assert!(
        issues[2..]
            .iter()
            .all(|issue| issue.message.contains("clamp"))
    );
}

#[test]
fn w148_ignores_a_user_defined_clamp() {
    count(
        r#"fn clamp(value: Int, _low: Int, _high: Int) -> Int = value
template Main {
    let value = clamp(3, 2, 1)
    text(f"{value}")
}"#,
        "W148",
        0,
    );
}

#[test]
fn w149_detects_legacy_string_relation_values_and_ternary_branches() {
    let source = r##"template Main {
    param invalid: Bool = false
    param labels: NodeRef? = null
    col {
        text &title("Title")
        text &hint("Hint")
        text &error("Error")
        box {
            labelled-by: "#title #hint"
            described-by: invalid ? &hint : ("#title")
            aria-errormessage: invalid ? "#error" : null
        }
        box {
            labelled-by: labels ?? &title
            described-by: invalid ? &hint : null
            aria-errormessage: "#error" == "#hint" ? &error : null
            aria-label: "#title"
        }
    }
}"##;
    let issues = warnings(source, "W149");
    assert_eq!(issues.len(), 3, "{issues:?}");
    let source = format!("@fret(1)\n{source}");
    for (issue, literal) in
        issues
            .iter()
            .zip([r##""#title #hint""##, r##""#title""##, r##""#error""##])
    {
        assert_eq!(&source[issue.span.start..issue.span.end], literal);
        assert!(issue.edits.is_empty());
    }
}

#[test]
fn w139_parent_text_color_not_inherited_flags_unstyled_descendant_text() {
    // 1. Inline parent color + nested unstyled text -> W139 = 1 with related parent span.
    let diags = warnings(
        r#"template Main {
    button {
        color: #f8fafc
        row {
            text("Save")
        }
    }
}"#,
        "W139",
    );
    assert_eq!(diags.len(), 1, "{diags:?}");
    assert_eq!(diags[0].code, "W139_PARENT_TEXT_COLOR_NOT_INHERITED");
    assert_eq!(diags[0].related_spans.len(), 1, "{diags:?}");

    // 2. Class-styled parent color + bare child text -> W139 = 1.
    count(
        r#"style (.hud-btn) { color: #f8fafc }
template Main {
    button {
        class: "hud-btn"
        text("Attack")
    }
}"#,
        "W139",
        1,
    );

    // 3. Explicit child text color (inline, static class, conditional @class, or direct button label) -> W139 = 0.
    count(
        r#"style (.hud-btn) { color: #f8fafc }
style (.hud-lbl) { color: #e2e8f0 }
template Main {
    param active: Bool = true
    col {
        button {
            class: "hud-btn"
            text("Inline") { color: #f8fafc }
            text("Class") { class: "hud-lbl" }
            text("Conditional") @class(hud-lbl, active)
            text("")
        }
        button("Direct label") { class: "hud-btn" }
    }
}"#,
        "W139",
        0,
    );

    // 4. Forwarded `...root` container without its own `color` and externally styled `export @part`
    //    text inside a colored container must NOT trigger false positives -> W139 = 0.
    count(
        r#"export style (.unrelated) { color: #f8fafc }
template BrandCard {
    forward root: Props<Layout>
    col ...root {
        gap: 8px
        text("Launch settings") export @part(caption)
        slot content {
            text("Ready")
        }
    }
}
template ColoredParentWithPart {
    box {
        color: #f8fafc
        text("Caption") export @part(caption)
    }
}
template Main {
    BrandCard { root { width: 240px } }
    ColoredParentWithPart
}"#,
        "W139",
        0,
    );
}

#[test]
fn w140_unexported_imported_class_flags_private_and_cross_package_styles() {
    use fret_data::asset::{AssetBytes, AssetUri, LoadOutcome, PackageRoots, load_blueprint};

    let check_pkg = |files: &[(&str, &'static str)], entry: &str| -> Vec<Diagnostic> {
        let mut roots = PackageRoots::default();
        roots.insert("@pkg/a").unwrap();
        roots.insert("@pkg/b").unwrap();
        let mut provider = MemoryAssetProvider::new(roots);
        for &(uri, source) in files {
            provider
                .insert(uri, AssetBytes::Static(source.as_bytes()))
                .unwrap();
        }
        let LoadOutcome::Ready(blueprint) =
            load_blueprint(&mut provider, &AssetUri::new(entry).unwrap()).unwrap()
        else {
            panic!("{entry} should load");
        };
        let (compiled, diagnostics) = check_blueprint(&blueprint, &mut provider, &standard_tags());
        assert!(compiled.is_some(), "{diagnostics:?}");
        diagnostics
            .into_iter()
            .filter(|d| {
                d.code == "W140_UNEXPORTED_IMPORTED_CLASS" && d.severity == Severity::Warning
            })
            .collect()
    };

    // 1. Same-package private style referenced by importer -> W140 = 1 with related span to hidden style.
    let diags = check_pkg(
        &[
            (
                "@pkg/a/base.fret",
                "@fret(1)\nstyle (.shared-frame) { padding: 8px }\nexport template Base { box { class: \"shared-frame\" } }\n",
            ),
            (
                "@pkg/a/consumer.fret",
                "@fret(1)\nimport \"base.fret\"\ntemplate Consumer { box { class: \"shared-frame\" } }\n",
            ),
        ],
        "@pkg/a/consumer.fret",
    );
    assert_eq!(diags.len(), 1, "{diags:?}");
    assert_eq!(diags[0].related_spans.len(), 1, "{diags:?}");
    assert!(
        diags[0]
            .fix
            .as_deref()
            .unwrap_or("")
            .contains("export(package) style")
    );

    // 2. Same-package `export(package) style` -> W140 = 0.
    let diags = check_pkg(
        &[
            (
                "@pkg/a/base.fret",
                "@fret(1)\nexport(package) style (.shared-frame) { padding: 8px }\nexport template Base { box { class: \"shared-frame\" } }\n",
            ),
            (
                "@pkg/a/consumer.fret",
                "@fret(1)\nimport \"base.fret\"\ntemplate Consumer { box { class: \"shared-frame\" } }\n",
            ),
        ],
        "@pkg/a/consumer.fret",
    );
    assert!(diags.is_empty(), "{diags:?}");

    // 3. Cross-package `export(package) style` -> W140 = 1 recommending `export style`.
    let diags = check_pkg(
        &[
            (
                "@pkg/a/base.fret",
                "@fret(1)\nexport(package) style (.shared-frame) { padding: 8px }\nexport template Base { box { class: \"shared-frame\" } }\n",
            ),
            (
                "@pkg/b/consumer.fret",
                "@fret(1)\nimport \"@pkg/a/base.fret\"\ntemplate Consumer { box { class: \"shared-frame\" } }\n",
            ),
        ],
        "@pkg/b/consumer.fret",
    );
    assert_eq!(diags.len(), 1, "{diags:?}");
    assert!(
        diags[0]
            .fix
            .as_deref()
            .unwrap_or("")
            .contains("export style")
    );

    // 4. Cross-package `export style` -> W140 = 0.
    let diags = check_pkg(
        &[
            (
                "@pkg/a/base.fret",
                "@fret(1)\nexport style (.shared-frame) { padding: 8px }\nexport template Base { box { class: \"shared-frame\" } }\n",
            ),
            (
                "@pkg/b/consumer.fret",
                "@fret(1)\nimport \"@pkg/a/base.fret\"\ntemplate Consumer { box { class: \"shared-frame\" } }\n",
            ),
        ],
        "@pkg/b/consumer.fret",
    );
    assert!(diags.is_empty(), "{diags:?}");
}

#[test]
fn w141_sluggish_active_transition_flags_missing_zero_ms_press_reset() {
    let count = |body: &str, expected: usize| {
        let source = format!("@fret(1)\n{body}\n");
        let blueprint = parse_blueprint(&source).unwrap();
        let mut provider = MemoryAssetProvider::default();
        let (compiled, diagnostics) = check_blueprint(&blueprint, &mut provider, &standard_tags());
        assert!(compiled.is_some(), "{diagnostics:?}");
        let hits: Vec<_> = diagnostics
            .into_iter()
            .filter(|d| {
                d.code == "W141_SLUGGISH_ACTIVE_TRANSITION" && d.severity == Severity::Warning
            })
            .collect();
        assert_eq!(hits.len(), expected, "{hits:?}\nsource:\n{source}");
    };

    // 1. Base non-zero bg/border-color transition inherited by `:active` without 0ms reset -> W141 = 1.
    count(
        r#"style (.btn) {
    bg: #222222
    border-color: #444444
    @transition(bg, 80ms, "ease-out")
    @transition(border-color, 80ms, "ease-out")
}
style (.btn:active) {
    bg: #111111
    border-color: #333333
}
template Main { button { class: "btn"; label: "Go" } }"#,
        1,
    );

    // 2. Base `:active` resets to 0ms -> both base and variant `:active` inherit 0ms -> W141 = 0.
    count(
        r#"style (.btn) {
    bg: #222222
    border-color: #444444
    @transition(bg, 80ms, "ease-out")
    @transition(border-color, 80ms, "ease-out")
}
style (.btn:active:not(:disabled)) {
    bg: #111111
    border-color: #333333
    @transition(bg, 0ms, "linear")
    @transition(border-color, 0ms, "linear")
}
style (.btn.outline:active:not(:disabled)) {
    bg: #0a0a0a
    border-color: #555555
}
template Main { button { class: "btn outline"; label: "Go" } }"#,
        0,
    );

    // 3. `:active` only changes non-animated property (`opacity`) while `bg` has transition -> W141 = 0.
    count(
        r#"style (.btn) {
    bg: #222222
    @transition(bg, 80ms, "ease-out")
}
style (.btn:active) {
    opacity: 0.9
}
template Main { button { class: "btn"; label: "Go" } }"#,
        0,
    );
}

#[test]
fn w142_static_aria_hidden_on_controls_and_parts_warns_but_dynamic_or_revealed_does_not() {
    let count = |body: &str, expected: usize| {
        let source = format!("@fret(1)\n{body}\n");
        let blueprint = parse_blueprint(&source).unwrap();
        let mut provider = MemoryAssetProvider::default();
        let (compiled, diagnostics) = check_blueprint(&blueprint, &mut provider, &standard_tags());
        assert!(compiled.is_some(), "{diagnostics:?}");
        let hits: Vec<_> = diagnostics
            .into_iter()
            .filter(|issue| {
                issue.code == "W142_ARIA_HIDDEN_BLOCKS_PAINT" && issue.severity == Severity::Warning
            })
            .collect();
        assert_eq!(hits.len(), expected, "{hits:?}\nsource:\n{source}");
    };

    // 1. Static `aria-hidden: true` on a projected HUD control root -> W142 = 1.
    count(
        r#"template Main {
    game_threat_ring {
        aria-hidden: true
        box @part(slot) { item-key: "0"; opacity: 0 }
    }
}"#,
        1,
    );

    // 2. Static `aria-hidden: true` on a control `@part(slot)` -> W142 = 1.
    count(
        r#"template Main {
    game_compass_tape {
        text("N") @part(slot) { item-key: "0"; opacity: 0; aria-hidden: true }
    }
}"#,
        1,
    );

    // 3. Dynamic `aria-hidden` binding -> W142 = 0.
    count(
        r#"state hidden: Bool = false
template Main {
    game_threat_ring {
        aria-hidden: hidden
        box @part(slot) { item-key: "0"; opacity: 0 }
    }
}"#,
        0,
    );

    // 4. Conditional style rule revealing `aria-hidden: false` -> W142 = 0.
    count(
        r#"style (.ring) {
    aria-hidden: true
    [data-open="true"] { aria-hidden: false }
}
template Main {
    game_threat_ring {
        class: "ring"
        box @part(slot) { item-key: "0"; opacity: 0 }
    }
}"#,
        0,
    );

    // 5. Passive paint-hidden HUD projection with `opacity: 0` + `pointer-filter: "ignore-tree"` -> W142 = 0.
    count(
        r#"template Main {
    game_threat_ring {
        pointer-filter: "ignore-tree"
        box @part(slot) { item-key: "0"; opacity: 0 }
    }
}"#,
        0,
    );
}

#[test]
fn w143_fixed_px_line_height_with_scalable_rem_font_warns_while_relative_multipliers_pass() {
    let count = |body: &str, expected: usize| {
        let source = format!("@fret(1)\n{body}\n");
        let blueprint = parse_blueprint(&source).unwrap();
        let mut provider = MemoryAssetProvider::default();
        let (compiled, diagnostics) = check_blueprint(&blueprint, &mut provider, &standard_tags());
        assert!(compiled.is_some(), "{diagnostics:?}");
        let hits: Vec<_> = diagnostics
            .into_iter()
            .filter(|issue| {
                issue.code == "W143_FIXED_LINE_HEIGHT_WITH_SCALABLE_FONT"
                    && issue.severity == Severity::Warning
            })
            .collect();
        assert_eq!(hits.len(), expected, "{hits:?}\nsource:\n{source}");
    };

    // 1. Direct `rem` font-size + fixed `px` line-height in style -> W143 = 1.
    count(
        r#"style (.body) {
    font-size: 1rem
    line-height: 20px
}
template Main { text("Hello") { class: "body" } }"#,
        1,
    );

    // 2. Tokenized `rem` font-size + fixed `px` line-height -> W143 = 1.
    count(
        r#"@tokens {
    export font.size-md: Length = 0.875rem
}
style (.body) {
    font-size: $(font.size-md)
    line-height: 20px
}
template Main { text("Hello") { class: "body" } }"#,
        1,
    );

    // 3. Relative multiplier `"1.428571x"` with `rem` font-size -> W143 = 0.
    count(
        r#"@tokens {
    export font.size-md: Length = 0.875rem
}
style (.body) {
    font-size: $(font.size-md)
    line-height: "1.428571x"
}
template Main { text("Hello") { class: "body" } }"#,
        0,
    );

    // 4. Fixed `px` font-size + fixed `px` line-height -> W143 = 0.
    count(
        r#"style (.hud) {
    font-size: 14px
    line-height: 18px
}
template Main { text("HP") { class: "hud" } }"#,
        0,
    );

    // 5. Dynamic `max(22px, $(font.size-sm) * 1.5)` expression -> W143 = 0.
    count(
        r#"@tokens {
    export font.size-sm: Length = 0.8125rem
}
style (.row) {
    font-size: $(font.size-sm)
    line-height: max(22px, $(font.size-sm) * 1.5)
}
template Main { text("Item") { class: "row" } }"#,
        0,
    );
}

#[test]
fn w144_full_width_flow_child_in_horizontal_box_warns_while_column_wrap_and_absolute_pass() {
    let count = |body: &str, expected: usize| {
        let source = format!("@fret(1)\n{body}\n");
        let blueprint = parse_blueprint(&source).unwrap();
        let mut provider = MemoryAssetProvider::default();
        let (compiled, diagnostics) = check_blueprint(&blueprint, &mut provider, &standard_tags());
        assert!(compiled.is_some(), "{diagnostics:?}");
        let hits: Vec<_> = diagnostics
            .into_iter()
            .filter(|issue| {
                issue.code == "W144_FULL_WIDTH_CHILD_IN_HORIZONTAL_BOX"
                    && issue.severity == Severity::Warning
            })
            .collect();
        assert_eq!(hits.len(), expected, "{hits:?}\nsource:\n{source}");
    };

    // 1. Plain horizontal `box` with sibling text + `width: 100%` cooldown bar -> W144 = 1.
    count(
        r#"template Main {
    box {
        text("Medkit")
        box { width: 100%; height: 4px }
    }
}"#,
        1,
    );

    // 2. Column `box` (`flex-direction: "column"`) -> W144 = 0.
    count(
        r#"template Main {
    box {
        flex-direction: "column"
        text("Medkit")
        box { width: 100%; height: 4px }
    }
}"#,
        0,
    );

    // 3. Wrapping horizontal `box` (`flex-wrap: "wrap"`) -> W144 = 0.
    count(
        r#"template Main {
    box {
        flex-wrap: "wrap"
        text("Header")
        box { width: 100%; height: 4px }
    }
}"#,
        0,
    );

    // 4. Absolute-positioned full-width fill overlay inside horizontal `box` -> W144 = 0.
    count(
        r#"template Main {
    box {
        box { position: "absolute"; width: 100%; height: 100% }
        text("Label")
    }
}"#,
        0,
    );

    // 5. Single full-width child inside horizontal `box` -> W144 = 0.
    count(
        r#"template Main {
    box {
        box { width: 100%; height: 4px }
    }
}"#,
        0,
    );

    // 6. Forwarded `...root` container that may receive `flex-direction: "column"` -> W144 = 0.
    count(
        r#"template Card {
    forward root: Props<Layout>
    box ...root {
        text("Title")
        box { width: 100%; height: 4px }
    }
}"#,
        0,
    );

    // 7. Layered popover sibling (`layer: "popover"`) is out-of-flow -> W144 = 0.
    count(
        r#"template Picker {
    box {
        button &trigger { width: 100%; label: "Choose" }
        box &panel { layer: "popover"; text("Option") }
    }
}"#,
        0,
    );
}

#[test]
fn w144_skips_provably_empty_contents_siblings() {
    for (sibling, expected) in [
        (r#"box { display: "contents" }"#, 0),
        (
            r#"box { display: "contents"; box { display: "contents" }; if (false) { text("Hidden") } }"#,
            0,
        ),
        (r#"box { display: "contents"; text("Sibling") }"#, 1),
        (
            r#"box { display: "contents"; if (visible) { text("Maybe") } }"#,
            1,
        ),
    ] {
        count(
            &format!(
                "template Main {{ param visible: Bool = true; row {{ box {{ width: 100% }}; {sibling} }} }}"
            ),
            "W144",
            expected,
        );
    }
}

#[test]
fn w153_warns_for_fixed_order_machine_readouts_with_static_rtl_text() {
    let source = r#"
style (.rtl) { direction: "rtl" }
style (.pose-rtl) { text-direction: "ltr" }
style (.pose-rtl:rtl) { text-direction: "rtl" }
template Main {
    param current: Int = 1
    param total: Int = 2
    param zoom: Number = 1.5
    col {
        class: "rtl"
        text(f"{current} / {total}")
        text { value: "NE 042°" }
        box { display: "contents"; text(f"E 128 · N 064 · {zoom:.1}×") }
        text(f"({current}, {total})")
        text { value: "+1.50 EV"; text-direction: "inherit" }
        text(f"+{zoom:.2} EV")
        text("SW 215°") { class: "pose-rtl" }
        text("3 / 4") { direction: "ltr"; text-direction: "rtl" }
    }
}
"#;
    let diagnostics = warnings(source, "W153_RTL_NUMERIC_DIRECTION");
    let source = format!("@fret(1)\n{source}");
    let readouts: Vec<_> = diagnostics
        .iter()
        .map(|issue| &source[issue.span.start..issue.span.end])
        .collect();
    assert_eq!(
        readouts,
        [
            r#"f"{current} / {total}""#,
            r#""NE 042°""#,
            r#"f"E 128 · N 064 · {zoom:.1}×""#,
            r#"f"({current}, {total})""#,
            r#""+1.50 EV""#,
            r#"f"+{zoom:.2} EV""#,
            r#""SW 215°""#,
            r#""3 / 4""#,
        ]
    );
    assert!(diagnostics.iter().all(|issue| {
        issue
            .fix
            .as_deref()
            .unwrap()
            .contains("text-direction: \"ltr\"")
    }));
}

#[test]
fn w153_spares_prose_and_readouts_without_proven_rtl_text() {
    count(
        r#"
style (.ltr-text) { text-direction: "ltr" }
style (.rtl-text:rtl) { text-direction: "ltr" }
style (.maybe-rtl.flipped) { direction: "rtl" }
template Main {
    param left: String = "File"
    param right: String = "Edit"
    param count: Int = 2
    col {
        text("NE 042°")
        text("NE 042°") { class: "maybe-rtl" }
        box {
            direction: "rtl"
            text("الموقع: 1 / 2")
            text(f"{left} / {right}")
            text(f"{count} items")
            text("1,50")
            text("+2 points")
            text("+1.50 EV") { text-direction: "ltr" }
            text("NE 042°") { class: "ltr-text" }
            text(f"{count} / 2") { class: "rtl-text" }
            text("NE 042°") { text-direction: "auto" }
            box { direction: "ltr"; text("+1.50 EV") }
            box { direction: $(locale.dir); text("+1.50 EV") }
        }
    }
}
"#,
        "W153_RTL_NUMERIC_DIRECTION",
        0,
    );
}

#[test]
fn w145_selectable_in_style_rule_warns_while_direct_text_prop_passes() {
    let check = |body: &str| {
        let source = format!("@fret(1)\n{body}\n");
        let blueprint = parse_blueprint(&source).unwrap();
        let mut provider = MemoryAssetProvider::default();
        let (compiled, diagnostics) = check_blueprint(&blueprint, &mut provider, &standard_tags());
        assert!(compiled.is_some(), "{diagnostics:?}");
        diagnostics
            .into_iter()
            .filter(|issue| {
                issue.code == "W145_SELECTABLE_IN_STYLE_RULE" && issue.severity == Severity::Warning
            })
            .collect::<Vec<_>>()
    };

    // 1. `selectable: true` in a top-level style rule warns with move-to-text hint.
    let hits = check(
        r#"style (.err) {
    selectable: true
}
template Main {
    text("Invalid") { class: "err" }
}"#,
    );
    assert_eq!(hits.len(), 1, "{hits:?}");
    assert!(
        hits[0].message.contains("has no effect"),
        "unexpected message: {:?}",
        hits[0]
    );

    // 2. `selectable: false` in a style rule and nested selector rule both warn.
    let hits = check(
        r#"style (.chip) {
    selectable: false
    [data-state="open"] {
        selectable: true
    }
}
template Main {
    text("Tag") { class: "chip" }
}"#,
    );
    assert_eq!(hits.len(), 2, "{hits:?}");

    // 3. Direct `selectable: true` / `selectable: false` on `text` nodes produces 0 warnings.
    let hits = check(
        r#"style (.err) {
    overflow-wrap: "anywhere"
}
template Main {
    text("Label") { selectable: false }
    text("Invalid") { class: "err"; selectable: true }
}"#,
    );
    assert!(hits.is_empty(), "{hits:?}");
}

#[test]
fn w146_node_only_props_in_style_rule_warn_while_direct_node_props_pass() {
    let check = |body: &str| {
        let source = format!("@fret(1)\n{body}\n");
        let blueprint = parse_blueprint(&source).unwrap();
        let mut provider = MemoryAssetProvider::default();
        let (compiled, diagnostics) = check_blueprint(&blueprint, &mut provider, &standard_tags());
        assert!(compiled.is_some(), "{diagnostics:?}");
        diagnostics
            .into_iter()
            .filter(|issue| {
                issue.code == "W146_NODE_ONLY_PROP_IN_STYLE_RULE"
                    && issue.severity == Severity::Warning
            })
            .collect::<Vec<_>>()
    };

    let hits = check(
        r#"style (.editor) {
    multiline: true
    max-length: 120
    test-id: "notes"
}
template Main {
    text_input { class: "editor" }
}"#,
    );
    assert_eq!(hits.len(), 3, "{hits:?}");

    let hits = check(
        r#"style (.editor) {
    padding: 8px
}
template Main {
    text_input {
        class: "editor"
        multiline: true
        max-length: 120
        test-id: "notes"
    }
}"#,
    );
    assert!(hits.is_empty(), "{hits:?}");
}

#[test]
fn w147_progress_fractional_value_warns_on_hundred_scale_and_skips_unit_max() {
    let check = |body: &str| {
        let source = format!("@fret(1)\n{body}\n");
        let blueprint = parse_blueprint(&source).unwrap();
        let mut provider = MemoryAssetProvider::default();
        let (compiled, diagnostics) = check_blueprint(&blueprint, &mut provider, &standard_tags());
        assert!(compiled.is_some(), "{diagnostics:?}");
        diagnostics
            .into_iter()
            .filter(|issue| {
                issue.code == "W147_PROGRESS_FRACTIONAL_VALUE"
                    && issue.severity == Severity::Warning
            })
            .collect::<Vec<_>>()
    };

    // 1. ProgressBar(value: 0.55) and role: "progressbar" with aria-valuenow: 0.42 warn.
    let hits = check(
        r#"template ProgressBar {
    param value: Number? = null
    box { role: "progressbar"; aria-valuenow: value }
}
template Main {
    ProgressBar(value: 0.55)
    box { role: "progressbar"; aria-valuenow: 0.42 }
    meter { value: 0.75 }
}"#,
    );
    assert_eq!(hits.len(), 3, "{hits:?}");

    // 2. Percentages (0, 1, 55), unit-range explicit max: 1 / aria-valuemax: 1, and dynamic max pass.
    let hits = check(
        r#"template ProgressBar {
    param value: Number? = null
    box { role: "progressbar"; aria-valuenow: value }
}
template Main {
    param dynamic_max: Number = 1
    ProgressBar(value: 55)
    ProgressBar(value: 0)
    ProgressBar(value: 1)
    box { role: "progressbar"; aria-valuenow: 0.55; aria-valuemax: 1 }
    meter { value: 0.75; max: 1 }
    meter { value: 0.75; max: dynamic_max }
}"#,
    );
    assert!(hits.is_empty(), "{hits:?}");
}
