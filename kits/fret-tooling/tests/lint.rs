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
