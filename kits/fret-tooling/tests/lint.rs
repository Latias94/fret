use fret_data::{asset::MemoryAssetProvider, parse_blueprint};
use fret_tooling::{Diagnostic, Severity, check_blueprint, check_error, standard_tags};

fn warnings(source: &str, code: &str) -> Vec<Diagnostic> {
    let source = format!("@fret(1)\n{source}");
    let tags = standard_tags();
    let diagnostics = match parse_blueprint(&source) {
        Ok(blueprint) => check_blueprint(&blueprint, &mut MemoryAssetProvider::default(), &tags).1,
        Err(error) => check_error(&error, "<source>", &tags),
    };
    diagnostics
        .into_iter()
        .filter(|item| item.code.starts_with(code) && item.severity == Severity::Warning)
        .collect()
}

fn count(source: &str, code: &str, expected: usize) {
    let items = warnings(source, code);
    assert_eq!(items.len(), expected, "{code}: {items:?}\n{source}");
}

#[test]
fn active_option_style_requires_its_projected_equivalent() {
    for control in ["select", "combobox", "autocomplete", "command_palette"] {
        let skin = format!(
            r#"template Main {{ {control} {{ box @part(content) {{
                text @part(option) {{ class: "option"; item-key: "one"; }}
            }} }} }}"#
        );
        let focus = "style (.option:focus-visible:not(:disabled)) { opacity: 0.5; }";
        let active = "style (.option[data-active='true']:not(:disabled)) { opacity: 0.5; }";
        count(&format!("{focus}\n{skin}"), "W101", 1);
        count(&format!("{focus}\n{active}\n{skin}"), "W101", 0);
        count(
            &format!(
                "{}\n{skin}",
                focus.replace(":focus-visible", ":not(:focus-visible)")
            ),
            "W101",
            0,
        );
    }
}

#[test]
fn scroll_properties_require_a_scroller_or_an_unambiguous_local_target() {
    count(
        r#"
style (.plain) { overscroll-behavior: "contain"; }
style (.shared) { overscroll-behavior: "contain"; }
style (.unused) { overscroll-behavior: "contain"; }
template Main { box {
    row { class: "plain"; }
    col { class: "shared"; }
    scroll_view { class: "shared"; scroll-axis: "vertical"; }
    image { overscroll-behavior: "contain"; }
    col { scroll-axis: "vertical"; }
    text_area { overscroll-behavior: "contain"; }
} }
"#,
        "W104",
        3,
    );
    count(
        r#"
template Frame { forward root: Props<Layout, Paint>; scroll_view ...root; }
style (.shared) { overscroll-behavior: "contain"; }
template Main { box {
    row { class: "shared"; }
    Frame { root { class: "shared"; } }
} }
"#,
        "W104",
        0,
    );
}

#[test]
fn popup_list_height_checks_the_content_and_scroll_view_together() {
    for control in [
        "combobox",
        "autocomplete",
        "command_palette",
        "select",
        "menu",
        "context_menu",
    ] {
        let check = |content: &str, expected| {
            count(
                &format!("template Main {{ {control} {{ {content} }} }}"),
                "W105",
                expected,
            );
        };
        check("scroll_view @part(content) { height: 120px; }", 1);
        check(
            "box @part(content) { scroll_view { height: 20 + 100; } }",
            1,
        );
        check(
            "box @part(content) { height: 120px; scroll_view { height: 100%; } }",
            1,
        );
        check(
            "box @part(content) { max-height: 120px; scroll_view { height: 100%; } }",
            0,
        );
        check(
            "scroll_view @part(content) { min-height: 0px; max-height: 120px; }",
            0,
        );
        check("scroll_view @part(content) { height: 100%; }", 0);
    }
    count(
        "template Main { dialog { box @part(content) { scroll_view { height: 120px; } } } }",
        "W105",
        0,
    );
}

#[test]
fn popup_height_fix_requires_the_cascade_to_stop_supplying_fixed_height() {
    let source = r#"
style (.results) { height: 90px }
template Main {
    select {
        button @part(trigger) { label: "Choose" }
        scroll_view @part(content) { class: "results"; height: 120px }
    }
}
"#;
    let diagnostics = warnings(source, "W105");
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    assert!(diagnostics[0].edits.is_empty(), "{diagnostics:?}");
}

#[test]
fn rtl_rotation_fix_preserves_the_inline_ltr_angle_over_a_style() {
    let source = r#"
style (.glyph) { rotation: 90deg }
template Main {
    icon { class: "glyph"; path: "M0 0 H10"; mirror-rtl: true; rotation: $(locale.dir) == "rtl" ? 180deg : 0deg }
}
"#;
    let diagnostics = warnings(source, "W120");
    assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
    assert!(diagnostics[0].edits.is_empty(), "{diagnostics:?}");
}

#[test]
fn focus_shadow_uses_the_primary_inset_and_honors_offsets() {
    let check = |shadow: &str, focus: &str, expected| {
        count(
            &format!(
                r#"
style (.frame) {{ box-shadow: {shadow}; }}
style (.frame:focus-within:not(:disabled)) {{ inset-shadow-spread: 1px; {focus} }}
template Main {{ box {{ class: "frame"; }} }}
"#
            ),
            "W106",
            expected,
        );
    };
    check(r#""inset 0 -1 #101010, 0 1 3 #000000""#, "", 1);
    check(r#""inset 0 1px rgb(0, 0, 0)""#, "", 1);
    check(r#""inset 1px 0 #101010""#, "", 1);
    check(r#""inset 1px 0 #101010""#, "inset-shadow-offset-x: 0;", 0);
    check(r#""inset 0 -1 #101010""#, "inset-shadow-offset-y: 0;", 0);
    check(r#""inset 0 -1 #101010""#, "inset-shadow-offset-y: 0px;", 0);
    check(r#""inset 0 -1 #101010""#, r#"box-shadow: "none";"#, 0);
    check(r#""inset 0 0 #101010, inset 0 3 #000000""#, "", 0);
    check(r#""0 1 3 #000000""#, "", 0);
    count(
        r#"
@tokens { export shadow.control: String = "inset 0 -1 #000000"; }
style (.frame) { box-shadow: $(shadow.control); }
style (.frame:focus-visible) { inset-shadow-color: #121212; }
"#,
        "W106",
        1,
    );
}

#[test]
fn overlay_trigger_warns_only_for_an_additional_tab_stop() {
    let check = |body: &str, expected| {
        count(
            &format!(
                "template Main {{ popover {{ box @part(trigger) {{ {body} }} box @part(content); }} }}"
            ),
            "W107",
            expected,
        );
    };
    check(r#"button("Open");"#, 1);
    check(r#"slot custom { text_input; }"#, 1);
    check(r#"focusable: false; button("Open");"#, 0);
    check(
        r#"focusable: !has_slot("custom"); slot custom; button("Open");"#,
        0,
    );
    check(r#"if (!has_slot("custom")) { button("Open"); }"#, 0);
    check(r#"button { focusable: false; }"#, 0);
    check(r#"text("Open");"#, 0);
}

#[test]
fn overlay_lifecycle_requires_the_correct_controller_and_handlers() {
    count(
        r#"
template Main { box {
    dialog { role: "alertdialog"; box @part(content); }
    alert_dialog { role: "alertdialog"; box @part(content); }
    sheet { open: true; box @part(content); }
    sheet { default-open: true; box @part(content); }
    drawer { open: true; box @part(content) { on dismiss => emit dismissed(); } }
    popover { delegate-dismiss: true; box @part(trigger); box @part(content); }
    popover { delegate-dismiss: true; box @part(trigger); box @part(content) { on dismiss => emit dismissed(); } }
    popover { box @part(trigger); box @part(content) { origin-y: 0; class: "popup"; } }
    drawer { box @part(content) { origin-x: 1; class: "edge"; } }
} }
action dismissed() = "dismissed"
style (.popup) { origin-x: 1; }
style (.edge) { origin-y: 1; }
"#,
        "W108",
        5,
    );
    count(
        r#"
action dismissed() = "dismissed"
state shown: Bool = true
template Wrapper {
    param request_dismiss: Bool = false
    event dismiss()
    popover {
        delegate-dismiss: request_dismiss
        box @part(trigger);
        box @part(content) { on dismiss => emit self::dismiss(); }
    }
}
template Main { box {
    sheet { open <=> shown; box @part(content); }
    sheet { open: shown; box @part(content); }
    sheet { open: true; on open-change => emit dismissed(); box @part(content); }
    popover { request-dismiss: true; box @part(trigger); box @part(content); }
    Wrapper(request_dismiss: true);
    Wrapper(request_dismiss: true) { on dismiss => emit dismissed(); }
} }
"#,
        "W108",
        2,
    );
}

#[test]
fn supplied_items_slot_shadows_only_a_nonempty_list() {
    count(
        r#"
template ListView {
    param items: List<String>? = null
    box { slot items { for item in (items ?? []) key (item.self) { text(item); } } }
}
template Main { box {
    ListView(items: ["a"]) { slot items { text("custom"); } }
    ListView(items: []) { slot items { text("custom"); } }
    ListView(items: null) { slot items { text("custom"); } }
    ListView(items: ["a"]) { slot items {} }
    ListView(items: ["a"]);
} }
"#,
        "W109",
        1,
    );
}

#[test]
fn duplicate_parts_are_reported_on_the_same_node() {
    // Public `export @part(name)` endpoints and private controller `@part(name)`
    // bindings are independent per @fret(1) Section 3.2 and legitimately coexist.
    count(
        r#"
template Main { dialog {
    button export @part(trigger) @part(trigger);
    box export @part(panel) @part(content);
} }
"#,
        "W110",
        0,
    );
    count(
        "template Main { dialog { box @part(content) @part(content); } }",
        "W110",
        1,
    );
    count(
        "template Main { box { box export @part(first); box export @part(second); } }",
        "W110",
        0,
    );
}

#[test]
fn swipe_content_is_separate_from_its_scroll_view() {
    for control in ["drawer", "sheet"] {
        let check = |content: &str, expected| {
            count(
                &format!("template Main {{ {control} {{ {content} }} }}"),
                "W111",
                expected,
            );
        };
        check("scroll_view @part(content);", 1);
        check("box @part(content) { scroll_view; }", 0);
    }
    count(
        "template Main { menu { scroll_view @part(content); } }",
        "W111",
        0,
    );
}

#[test]
fn interactive_paint_collisions_follow_fret_cascade_order() {
    let check = |rules: &str, expected| {
        count(
            &format!("{rules}\ntemplate Main {{ button {{ class: \"trigger\" }} }}"),
            "W112",
            expected,
        );
    };
    let pressed = "style (.trigger:active) { bg: #111111 }";
    let open = "style (.trigger:open) { background: #222222 }";
    check(&format!("{pressed}\n{open}"), 1);
    check(&format!("{open}\n{pressed}"), 0);
    check(
        &format!("{pressed}\n{open}\nstyle (.trigger:open:active) {{ bg: #111111 }}"),
        0,
    );
    check(
        &format!("{pressed}\n{}", open.replace(":open", ":open:not(:active)")),
        0,
    );
    check(
        &format!("{pressed}\n{}", open.replace(".trigger", ".other")),
        0,
    );
    check(&format!("{pressed}\nlayer base {{ {open} }}"), 0);
    check(
        &format!("{pressed}\n{}", open.replace("#222222", "#111111")),
        0,
    );
    check(
        &format!("{pressed}\n{}", open.replace(":open", ":selected:disabled")),
        0,
    );
    check(
        "style (.trigger) { :disabled { color: #111111 } :hover { text-color: #222222 } }",
        1,
    );
    check(
        "style (.trigger) { :disabled { color: #111111 } :hover:not(:active, :disabled) { color: #222222 } }",
        0,
    );
    count(
        r#"
template Card { button export @part(trigger) }
style (Card::part(trigger):active) { bg: #111111 }
style (Card::part(trigger):hover) { bg: #222222 }
template Main { Card }
"#,
        "W112",
        1,
    );
}

#[test]
fn icon_buttons_need_an_accessible_name() {
    for (props, children, expected) in [
        ("", "", 1),
        (r#"aria-label: "  ";"#, "", 1),
        (r#"aria-label: "Save";"#, "", 0),
        (r##"labelled-by: "#caption";"##, "", 0),
        (r#"label: "Save";"#, "", 0),
        ("", r#"text("Save");"#, 0),
        ("", "text { class: \"caption\" }", 0),
        ("aria-hidden: true;", "", 0),
        ("", "slot caption;", 0),
    ] {
        count(
            &format!(
                r#"style (.caption) {{ value: "Save" }}
template Main {{ box {{ text &caption {{ value: "Save" }} button {{ {props} icon {{ path: "M0 0 H10" }} {children} }} }} }}"#
            ),
            "W113",
            expected,
        );
    }
    count(
        r#"template Main { base_button { box @part(trigger) { icon { path: "M0 0 H10" } } } }"#,
        "W113",
        1,
    );
    count(
        r#"template Main { box { box @part(close) { focusable: true; icon { path: "M0 0 H10" } } } }"#,
        "W113",
        1,
    );
}

#[test]
fn splitter_cursor_may_come_from_a_rule_or_directional_expression() {
    for (style, cursor, expected) in [
        ("", "", 1),
        ("", r#"cursor: "pointer";"#, 1),
        ("", r#"cursor: "col-resize";"#, 0),
        (r#"style (.handle) { cursor: "row-resize" }"#, "", 0),
        ("", r#"cursor: vertical ? "ns-resize" : "ew-resize";"#, 0),
    ] {
        count(
            &format!(
                r#"{style}
template Main {{ param vertical: Bool = false
    split_pane {{ box @part(first); box @part(second); box @part(handle) {{ class: "handle"; {cursor} }} }}
}}"#
            ),
            "W114",
            expected,
        );
    }
    count(
        r#"template Main { box { role: "separator"; aria-orientation: "vertical"; focusable: true } }"#,
        "W114",
        1,
    );
    count(
        r#"template Main { box { role: "separator"; aria-orientation: "vertical" } }"#,
        "W114",
        0,
    );
}

#[test]
fn multiline_submit_distinguishes_editor_commit_and_keymap_routes() {
    let check = |options: &str, shortcut: &str, expected| {
        count(
            &format!(
                r#"action save() = "editor.save"
{shortcut}
template Main {{ text_input {{ {options} on submit => emit save() }} }}"#
            ),
            "W115",
            expected,
        );
    };
    check("multiline: true;", "", 1);
    check("multiline: false;", "", 0);
    check("multiline: true; primary-enter-submit: true;", "", 0);
    check(
        "multiline: true;",
        r#"keymap { @shortcut("Primary+Enter", save, allow-in-text-input: true) }"#,
        0,
    );
    check(
        "multiline: true;",
        r#"keymap { @shortcut("Primary+Enter", save) }"#,
        1,
    );
    check(
        "multiline: true;",
        r#"keymap { @shortcut("Enter", save, allow-in-text-input: true) }"#,
        1,
    );
    for (policy, options, expected) in [
        ("enter", "", 1),
        ("enter", "primary-enter-submit: true", 0),
        ("blur", "", 0),
    ] {
        count(
            &format!(
                "template Main {{ state draft: String = \"\"\ntext_area {{ value <=> draft using {policy}; {options} }} }}"
            ),
            "W115",
            expected,
        );
    }
}

#[test]
fn keyed_value_narrowing_requires_evidence_of_numeric_keys() {
    for (kind, keys, item_key, expected) in [
        ("String?", "RowKey", "item.id", 1),
        ("String?", "Int", "item.id", 1),
        ("String?", "String", "item.id", 0),
        ("RowKey?", "RowKey", "item.id", 0),
        ("String?", "RowKey", "\"fixed\"", 0),
    ] {
        let diagnostics = warnings(
            &format!(
                r#"struct Choice {{ id: {keys}; label: String }}
template Main {{
    param items: List<Choice> = []
    param inout selected: {kind} = null
    listbox {{
        value <=>? selected
        for item in (items) key (item.id) {{ text @part(option) {{ item-key: {item_key}; value: item.label }} }}
    }}
}}"#
            ),
            "W116",
        );
        assert_eq!(diagnostics.len(), expected, "{diagnostics:?}");
        assert!(
            diagnostics.iter().all(|item| item.edits.is_empty()),
            "{diagnostics:?}"
        );
    }
    count(
        r#"
template Main {
    state selected: List<String> = []
    checkbox_group { value <=> selected; text("One") @part(item) { item-key: 1 } }
}
"#,
        "W116",
        1,
    );
    for (second_part, second_key, edit_count) in [
        ("item", "item-key: 2", 2),
        ("item", r#"item-key: "1""#, 0),
        ("item", "item-key: other", 0),
        ("item", r#"key: "1""#, 0),
        ("item", r#"key: "2""#, 1),
        ("item", "key: other", 0),
        (
            r#"name: other == "two" ? "item" : "item""#,
            r#"key: "1""#,
            0,
        ),
    ] {
        let diagnostics = warnings(
            &format!(
                r#"
template Main {{
    state selected: List<String> = []
    param other: String = "two"
    checkbox_group {{
        value <=> selected
        text("One") @part(item) {{ item-key: 1 }}
        text("Two") @part({second_part}) {{ {second_key} }}
    }}
}}
"#
            ),
            "W116",
        );
        assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
        assert_eq!(diagnostics[0].edits.len(), edit_count, "{diagnostics:?}");
    }
}

#[test]
fn keyed_value_warnings_keep_each_control_at_a_shared_type_span() {
    let diagnostics = warnings(
        r#"
template Main {
    state selected: List<String> = []
    row {
        checkbox_group { value <=> selected; text("One") @part(item) { item-key: 1 } }
        checkbox_group { value <=> selected; text("Two") @part(item) { item-key: 2 } }
        toggle_group { multiple: true; value <=> selected; text("Three") @part(item) { item-key: 3 } }
    }
}
"#,
        "W116",
    );
    assert_eq!(diagnostics.len(), 3, "{diagnostics:?}");
    assert!(
        diagnostics
            .iter()
            .all(|item| item.span == diagnostics[0].span)
    );
    assert_eq!(diagnostics[0].message, diagnostics[1].message);
    assert_ne!(diagnostics[0].related_spans, diagnostics[1].related_spans);
    assert_ne!(diagnostics[0].message, diagnostics[2].message);
}

#[test]
fn retained_motion_checks_the_opposite_pose_per_animated_property() {
    let check = |rules: &str, expected| {
        count(
            &format!(
                r#"{rules}
template Main {{ toast_viewport {{ box @part(item) {{ class: "toast" }} }} }}"#
            ),
            "W117",
            expected,
        );
    };
    let exit = "style (.toast:ending) { opacity: 0; @transition(opacity, 120ms, \"ease-out\") }";
    check(exit, 1);
    check(&exit.replace(":ending", ":starting"), 1);
    check(&exit.replace("120ms", "0ms"), 0);
    check(
        &format!("{exit}\nstyle (.toast:starting) {{ opacity: 0 }}"),
        0,
    );
    check(
        &format!("{exit}\nstyle (.toast:starting) {{ scale-x: 0.9 }}"),
        1,
    );
    for (closed, expected) in [
        ("", 1),
        (r#"style (.panel[data-state="closed"]) { opacity: 0 }"#, 0),
    ] {
        count(
            &format!(
                r#"style (.panel) {{ @transition(opacity, 120ms, "ease-out") }}
style (.panel[data-state="open"]) {{ opacity: 1 }}
{closed}
template Main {{ popover {{ button("Open") @part(trigger); box @part(content) {{ class: "panel" }} }} }}"#
            ),
            "W117",
            expected,
        );
    }
}

#[test]
fn alert_text_checks_effective_single_line_and_ellipsis_settings() {
    for property in [
        r#"text-overflow: "ellipsis""#,
        "wrap: false",
        "max-lines: 1",
        r#"white-space: "nowrap""#,
    ] {
        count(
            &format!(
                "template Main {{ text(\"A validation error\") {{ role: \"alert\"; {property} }} }}"
            ),
            "W118",
            1,
        );
        count(
            &format!(
                "template Main {{ text(\"A status message\") {{ role: \"status\"; {property} }} }}"
            ),
            "W118",
            0,
        );
    }
    let alert = r#"
style (.feedback) { text-overflow: "ellipsis" }
template Main { field { box @part(input); box @part(error) { text("Error") { class: "feedback" } } } }
"#;
    count(alert, "W118", 1);
    count(
        &alert.replace(
            r#"class: "feedback""#,
            r#"class: "feedback"; text-overflow: "clip""#,
        ),
        "W118",
        0,
    );
}

#[test]
fn custom_numeric_roles_require_a_range_and_current_value() {
    for (style, body, expected) in [
        ("", r#"box { role: "slider" }"#, 1),
        ("", r#"box { role: "spinbutton"; aria-valuenow: 2 }"#, 1),
        (
            r#"style (.scrub) { role: "spinbutton" }"#,
            r#"box { class: "scrub" }"#,
            1,
        ),
        ("", r#"box { role: "slider"; aria-hidden: true }"#, 0),
        ("", r#"box { role: "progressbar" }"#, 0),
        (
            "",
            r#"slider { role: "slider"; box @part(thumb) { role: "slider" } }"#,
            0,
        ),
        (
            "",
            r#"drag_number { text @part(input) { role: "spinbutton" } }"#,
            0,
        ),
    ] {
        count(
            &format!("{style}\ntemplate Main {{ {body} }}"),
            "W119",
            expected,
        );
    }
}
