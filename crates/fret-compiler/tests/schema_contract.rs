mod support;

use fret_compiler::{
    CompileOutput, MemoryPackageFs, Severity, blake3_64, compile_package,
    contract::{BUILTIN_PROPERTY_KEYWORDS, COMMON_PROPERTIES},
};
use fret_loader::{
    BundleRole, LEN_TAG_DP, LEN_TAG_PX, NULLABLE_TYPE_BIT, SafeBytes, SectionKind, TY_COLOR_ID,
    TY_INT_ID, TY_LENGTH_ID, TY_NULL_LITERAL, TY_RATIO_ID, TY_STRING_ID, TY_U64_ID,
    schema::{
        self, border_edge_record, insets_record, rich_span_fields, split_scope_record,
        text_shadow_record,
    },
};
use support::{Bundle, compile};

fn files(source: &str) -> MemoryPackageFs {
    let mut fs = MemoryPackageFs::new();
    fs.insert_text(
        "ui/fret.toml",
        "[package]\nname='ui'\nversion='1.0.0'\nrole='app'\nentry='src/ui.fret'\n",
    );
    fs.insert_text("ui/src/ui.fret", format!("@fret(1)\n{source}"));
    fs
}

fn app(source: &str) -> CompileOutput {
    compile(&files(source), "ui", None)
}

fn reject(source: &str, code: &str, message: &str) {
    let result = compile_package(&files(source), "ui", None, &Default::default());
    assert!(result.fretb.is_none(), "{source}");
    assert!(
        result.diagnostics.iter().any(|issue| {
            issue.severity == Severity::Error
                && issue.code == code
                && issue.message.contains(message)
        }),
        "{source}\n{:#?}",
        result.diagnostics
    );
}

fn bundle(output: &CompileOutput) -> Bundle<'_> {
    Bundle::verify(output.fretb.as_deref().unwrap(), BundleRole::App, None)
}

fn constants(output: &CompileOutput) -> Vec<(u16, u64)> {
    let bundle = bundle(output);
    let pool = SafeBytes(bundle.require_section(SectionKind::StringAndSymPool));
    let strings = pool.u32_le(0).unwrap() as usize;
    let text_bytes = pool.u32_le(4).unwrap() as usize;
    let locales = pool.u32_le(8).unwrap() as usize;
    let count = pool.u32_le(12).unwrap() as usize;
    let offset = 32 + strings * 8 + text_bytes + locales * 4;
    pool.slice(offset, count * 24)
        .unwrap()
        .as_chunks::<24>()
        .0
        .iter()
        .map(|entry| {
            let entry = SafeBytes(entry);
            (entry.u16_le(0).unwrap(), entry.u64_le(8).unwrap())
        })
        .collect()
}

fn length(unit: u32, value: f32) -> (u16, u64) {
    (
        TY_LENGTH_ID,
        (u64::from(unit) << 32) | u64::from(value.to_bits()),
    )
}

fn property(name: &str, value: &str) -> CompileOutput {
    app(&format!(
        "export component App() {{ row(w: 200px, {name}: {value}) }}"
    ))
}

#[test]
fn compiler_keywords_and_capabilities_follow_loader_schema() {
    assert_eq!(COMMON_PROPERTIES, schema::BuiltinProp::COMMON_NAMES);
    for (property, expected) in [
        ("display", schema::DisplayKeyword::NAMES),
        ("direction", schema::DirectionKeyword::NAMES),
        ("fit", schema::FitKeyword::NAMES),
        ("sampling", schema::SamplingKeyword::NAMES),
        ("visible_chars_mode", schema::VisibleCharsModeKeyword::NAMES),
        ("border_style", schema::BorderStyleKeyword::NAMES),
        ("blend_mode", schema::BlendModeKeyword::NAMES),
    ] {
        assert_eq!(
            BUILTIN_PROPERTY_KEYWORDS
                .iter()
                .find(|(name, _)| *name == property)
                .unwrap()
                .1,
            expected
        );
    }
    for property in schema::AnimProp::ALL {
        app(&format!(
            "export component App() {{ row @transition(prop: .{}, duration: 100ms) }}",
            property.as_str()
        ));
    }
    reject(
        "export component App() { row @transition(prop: .row_gap, duration: 100ms) }",
        "E212",
        "animat",
    );
    for (property, value, capability) in [
        ("tint", "#abcdef", "Paint"),
        ("origin_x", "0.5", "Transform"),
        ("origin_y", "0.5", "Transform"),
        ("mirror_rtl", "true", "Transform"),
        ("inset", "2dp", "Layout"),
        ("inset_top", "2dp", "Layout"),
        ("row_gap", "2dp", "Layout"),
        ("column_gap", "2dp", "Layout"),
        ("border", "{ color: #abcdef }", "Paint"),
        ("border", "{ width: 2dp }", "Layout"),
    ] {
        let source = |cap: &str| {
            format!(
                "component Child() {{ row as export part surface: Skin<{cap}> }}\nexport component App() {{ Child() {{ override part surface {{ {property}: {value} }} }} }}"
            )
        };
        app(&source(capability));
        reject(&source("Typography"), "E412", "capabilit");
    }
}

#[test]
fn inset_literals_use_four_slots_with_aliases_and_zero_defaults() {
    use insets_record::*;
    let mut expected = [length(LEN_TAG_PX, 0.0); 4];
    expected[TOP] = length(LEN_TAG_DP, 8.0);
    for name in ["pad", "padding", "margin", "inset", "hit_slop"] {
        assert!(
            constants(&property(name, "{ top: 8dp }")).ends_with(&expected),
            "{name}"
        );
        assert!(
            constants(&property(name, "2px")).ends_with(&[length(LEN_TAG_PX, 2.0)]),
            "{name}"
        );
    }
    expected[BOTTOM] = length(LEN_TAG_DP, 2.0);
    expected[END] = length(LEN_TAG_DP, 3.0);
    expected[START] = length(LEN_TAG_DP, 4.0);
    assert!(
        constants(&property(
            "inset",
            "{ y: 2dp, right: 3dp, top: 8dp, left: 4dp }"
        ))
        .ends_with(&expected)
    );
    expected[START] = expected[END];
    expected[TOP] = expected[BOTTOM];
    assert!(constants(&property("inset", "{ y: 2dp, x: 3dp }")).ends_with(&expected));
    reject(
        "export component App() { row(inset: { center: 1dp }) }",
        "E205",
        "unknown record field `center`",
    );
}

#[test]
fn shadow_split_and_border_literals_emit_canonical_slots() {
    let mut shadow = [(TY_COLOR_ID, 0); 4];
    shadow[text_shadow_record::BLUR_4] = length(LEN_TAG_PX, 0.0);
    shadow[text_shadow_record::X_4] = length(LEN_TAG_DP, 1.0);
    shadow[text_shadow_record::Y_4] = length(LEN_TAG_DP, 2.0);
    for offsets in ["x: 1dp, y: 2dp", "offset_y: 2dp, offset_x: 1dp"] {
        assert!(
            constants(&property(
                "text_shadow",
                &format!("{{ color: #000, {offsets} }}")
            ))
            .ends_with(&shadow)
        );
    }
    let mut split = [length(LEN_TAG_PX, 0.0); split_scope_record::CANONICAL_LEN];
    split[split_scope_record::MAX_SPLIT] = length(LEN_TAG_PX, f32::MAX);
    split[split_scope_record::RATIO] = (TY_RATIO_ID, 0.25_f64.to_bits());
    assert!(constants(&property("split_scope", "{ ratio: 25% }")).ends_with(&split));
    split[split_scope_record::MIN_SPLIT] = length(LEN_TAG_DP, 2.0);
    split[split_scope_record::MAX_SPLIT] = length(LEN_TAG_DP, 90.0);
    split[split_scope_record::MIN_FIELD] = length(LEN_TAG_DP, 5.0);
    split[split_scope_record::LEAF_MIN] = length(LEN_TAG_DP, 6.0);
    for value in [
        "{ min: 2dp, max: 90dp, min_field: 5dp, leaf_min: 6dp, ratio: 25% }",
        "{ max_split: 90dp, ratio: 25%, min_split: 2dp, leaf_min: 6dp, min_field: 5dp }",
    ] {
        assert!(constants(&property("split_scope", value)).ends_with(&split));
    }

    let mut border = [(TY_NULL_LITERAL, 0); border_edge_record::CANONICAL_LEN];
    border[border_edge_record::STYLE] = (TY_U64_ID, blake3_64(b"dashed"));
    border[border_edge_record::WIDTH] = length(LEN_TAG_DP, 2.0);
    for name in [
        "border",
        "border_start",
        "border_end",
        "border_top",
        "border_bottom",
    ] {
        assert!(
            constants(&property(name, "{ width: 2dp, style: .dashed }")).ends_with(&border),
            "{name}"
        );
    }
}

#[test]
fn mod_text_shadow_bounds_cover_both_offset_spellings() {
    let mut fs =
        files("export component App() { text(\"text\") as export part label: Skin<Typography> }");
    fs.insert_text("mod/fret.toml", "[package]\nname='shadow'\nversion='1.0.0'\nrole='mod'\nentry='src/mod.fret'\n[mod]\ntarget='ui'\ntarget_version='>=1.0, <2.0'\n");
    for (x, y) in [("x", "y"), ("offset_x", "offset_y")] {
        for (offset, bounded) in [(8, true), (9, false)] {
            fs.insert_text("mod/src/mod.fret", format!("@fret(1)\n@mod override App {{ part label {{ text_shadow: {{ color: #000, {x}: {offset}dp, {y}: -{offset}dp }} }} }}"));
            let output = compile_package(&fs, "mod", None, &Default::default());
            if bounded {
                assert!(output.fretb.is_some(), "{:#?}", output.diagnostics);
            } else {
                assert!(output.fretb.is_none(), "{x}, {y}");
                assert!(
                    output.diagnostics.iter().any(|issue| {
                        issue.code == "E613" && issue.message.contains("`text_shadow` exceeds")
                    }),
                    "{:#?}",
                    output.diagnostics
                );
            }
        }
    }
}

#[test]
fn rich_span_has_a_fixed_nullable_style_tuple() {
    let output = app(
        r#"export component App() { rich_text(rich([span("Ready", letter_spacing: 2px, font_weight: 600, font_numeric: .tabular)])) }"#,
    );
    let mut style = [(TY_NULL_LITERAL, 0); rich_span_fields::CANONICAL_LEN];
    style[rich_span_fields::FONT_WEIGHT] = (TY_INT_ID, 600);
    style[rich_span_fields::FONT_NUMERIC] = (TY_U64_ID, blake3_64(b"tabular"));
    style[rich_span_fields::LETTER_SPACING] = length(LEN_TAG_PX, 2.0);
    assert!(constants(&output).ends_with(&style));
    assert!(output.host_types.nominal.values().any(|ty| {
        ty.members.iter().map(|(_, ty)| *ty).eq([
            TY_COLOR_ID,
            TY_STRING_ID,
            TY_U64_ID,
            TY_LENGTH_ID,
            TY_U64_ID,
            TY_INT_ID,
            TY_STRING_ID,
            TY_LENGTH_ID,
        ]
        .map(|ty| Some(ty | NULLABLE_TYPE_BIT)))
    }));
    reject(
        r#"export component App() { rich_text(rich([span("Ready", font_weigth: 600)])) }"#,
        "E205",
        "unknown span field `font_weigth`",
    );
}

#[test]
fn percent_literals_get_scalar_or_length_context() {
    app(r#"
export component App(amount: Ratio?, shown: Bool) {
    row(opacity: shown ? 50% : 0.2, visible_ratio: amount, transform: { pivot: (50%, 75%) }) {
        sprite(radial_fill: 35%, pivot: (25%, 50%))
        row(inset: 5%, inset_start: 1%, inset_end: 2%, inset_top: 3%, inset_bottom: 4%,
            margin_start: 1%, margin_end: 2%, margin_top: 3%, margin_bottom: 4%, row_gap: 5%, column_gap: 6%,
            border_width: 0, border_x_width: 0, border_y_width: 0, border_start_width: 0, border_end_width: 0,
            border_left_width: 0, border_right_width: 0, border_top_width: 0, border_bottom_width: 0,
            radius_top_start: 1%, radius_top_end: 2%, radius_bottom_start: 3%, radius_bottom_end: 4%)
    }
}
"#);
    for source in [
        "export component App() { let x: NonPercentLength = 20%; row(w: x) }",
        "type Measure = NonPercentLength\nexport component App(x: Measure = 20%) { row(w: x) }",
        "struct Measure { len: NonPercentLength }\nexport component App() { let m: Measure = { len: 20% }; row(w: m.len) }",
        "export component App() { text(\"hi\", letter_spacing: 20%) }",
    ] {
        reject(source, "E205", "NonPercentLength");
    }
}

#[test]
fn gradient_keywords_emit_in_signature_order() {
    let stops = "[(#fff, 0%), (#000, 100%)]";
    for (named, positional) in [
        (
            format!("radial_gradient(center: (25%, 50%), stops: {stops})"),
            format!("radial_gradient({stops}, (25%, 50%))"),
        ),
        (
            format!("conic_gradient(center: (25%, 50%), from: 15deg, stops: {stops})"),
            format!("conic_gradient({stops}, 15deg, (25%, 50%))"),
        ),
        (
            format!("conic_gradient(center: (25%, 50%), stops: {stops})"),
            format!("conic_gradient({stops}, (25%, 50%))"),
        ),
    ] {
        let named = property("bg", &named);
        let positional = property("bg", &positional);
        assert_eq!(constants(&named), constants(&positional));
        assert_eq!(
            bundle(&named).require_section(SectionKind::FlatExprDag),
            bundle(&positional).require_section(SectionKind::FlatExprDag)
        );
    }
}

#[test]
fn closed_style_and_directive_domains_reject_strings_numbers_and_unknown_cases() {
    for property in [
        r#"display: "none""#,
        "display: 2",
        "display: .missing",
        r#"font_style: "italic""#,
        "sampling: .missing",
    ] {
        reject(
            &format!("export component App() {{ row({property}) }}"),
            "E205",
            "",
        );
    }
    app(
        r#"export component App() { sprite(nine_slice_x: "tile-fit", cursor: "pointer", sampling: .nearest) }"#,
    );
    let check = |directive: &str| {
        format!(
            "keyframes pulse {{ to {{ opacity: 0.5; }} }}\nexport component App() {{ row {{ frame &host @portal_host(space: .surface, clip: .viewport, modal: .viewport); row {directive}; }} }}"
        )
    };
    for (directive, arg) in [
        ("@container(axis: \"size\")", "axis"),
        (
            "@portal_host(space: .missing, clip: .viewport, modal: .viewport)",
            "space",
        ),
        (
            "@portal_host(space: .surface, clip: 3, modal: .viewport)",
            "clip",
        ),
        (
            "@portal_host(space: .surface, clip: .viewport, modal: .missing)",
            "modal",
        ),
        (
            "@portal(to: &host) @anchor_to(&host, placement: .missing)",
            "placement",
        ),
        (
            "@portal(to: &host) @anchor_to(&host, collision: .missing)",
            "collision",
        ),
        (
            "@portal(to: &host) @anchor_to(&host, behind: .missing)",
            "behind",
        ),
        (
            "@portal(to: &host) @anchor_to(&host, offscreen: .missing)",
            "offscreen",
        ),
        ("@focus(scope: .missing)", "scope"),
        ("@focus(unavailable: .missing)", "unavailable"),
        (
            r#"@animation(frames: pulse, duration: 100ms, track: "entry", phase: .missing)"#,
            "phase",
        ),
        (
            r#"@animation(frames: pulse, duration: 100ms, track: "entry", fill: .missing)"#,
            "fill",
        ),
        (
            r#"@animation(frames: pulse, duration: 100ms, track: "entry", reduced_motion: .missing)"#,
            "reduced_motion",
        ),
    ] {
        reject(&check(directive), "E205", arg);
    }
    reject(
        r#"action toggle()
keymap Keys { @shortcut("Ctrl+T", toggle, route: .missing); }
export component App() { row }
"#,
        "E205",
        "route",
    );
    app(r#"
action inspect()
keymap Keys { @shortcut("F2", inspect, route: .hover_then_focus); }
export component App() {
    row &host @portal_host(space: .local, clip: .surface, modal: .none) {
        row @focus(scope: .roving, unavailable: .block)
        row @portal(to: &host) @anchor_to(&host, offscreen: .clamp_ellipse)
    }
}
"#);
    let container = app(
        "export component App() { col(w: 200dp, h: 200dp) @container(axis: .size) { row { when container.h >= 100dp { gap: 4dp; } } } }",
    );
    assert!(constants(&container).contains(&(TY_U64_ID, blake3_64(b"both"))));
}

#[test]
fn built_in_controllers_publish_typed_props_outputs_and_events() {
    app(r#"
export component App() {
    event selection(Int?)
    event selections(List<String>)
    out meter_value: Number = &reading.value
    out number: Number = &drag.value
    out opened: Bool = &select.open || &combo.open || &auto.open || &palette.open
    col {
        meter &reading(value: 2, minimum: 0, maximum: 10)
        drag_number &drag(minimum: 0.0, maximum: 10.0)
        slider(minimum: 0, maximum: 10)
        tree_view(external_drop_kind: 42)
        select &select
        combobox &combo
        autocomplete &auto
        command_palette &palette
        menu(arg: "test", close_on_select: true) { menu_item(arg: 1) }
        button(arg: true) { on press => {} }
        hold_button(arg: "hold") { on press => {} }
        typewriter { on complete => {}; on advance => {} }
        accordion(multiple: false) {
            on change(key: selected) => emit self::selection(selected)
            row(item_key: 3) as part trigger
            row(item_key: 3) as part content
        }
        accordion(multiple: true) {
            on change(keys: selected) => emit self::selections(selected)
            row(item_key: "row") as part trigger
            row(item_key: "row") as part content
        }
    }
}
"#);
    for (node, error) in [
        (r#"meter(maximum: "10")"#, "maximum"),
        ("tree_view(external_drop_kind: 1.5)", "external_drop_kind"),
        ("menu(close_on_select: 1)", "close_on_select"),
        ("button { on press(value) => {} }", "payload field"),
        ("typewriter { on advance(value) => {} }", "payload field"),
    ] {
        reject(
            &format!("export component App() {{ {node} }}"),
            "E205",
            error,
        );
    }
}

#[test]
fn host_bus_keeps_distinct_wraps_of_the_same_controller() {
    let output = app(r#"
component First(inout! value: Number) wraps headless::Slider { row(value <=> value) }
component Second(inout! value: Number) wraps headless::Slider { row(value <=> value) }
component Third() wraps headless::Slider { row }
export component App() {
    state value: Number = 1.0
    col { First(value <=> value); Second(value <=> value); Third() }
}
"#);
    let bundle = bundle(&output);
    let bus = bundle.host_bus();
    assert_eq!(bus.header.control_wrap_count, 3);
    let wraps: Vec<_> = (0..3).map(|i| bus.control_wrap(i).unwrap()).collect();
    let hashes: std::collections::BTreeSet<_> =
        wraps.iter().map(|wrap| wrap.controller_tag_hash).collect();
    assert_eq!(hashes.len(), 3);
    assert!(hashes.contains(&blake3_64(b"headless::Slider")));
    assert_eq!(
        wraps
            .iter()
            .map(|wrap| wrap.protocol_hash)
            .collect::<std::collections::BTreeSet<_>>()
            .len(),
        2
    );
}
