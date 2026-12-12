use fret_compiler::{CompileOptions, CompileOutput, MemoryPackageFs, Severity, compile_package};
use fret_loader::{BundleRole, SafeBytes, SectionKind};
use fret_syntax::SyntaxKind;

#[allow(dead_code)]
mod support;
use support::Bundle;

fn package(role: &str, source: &str) -> CompileOutput {
    let mut fs = MemoryPackageFs::new();
    fs.insert_text(
        "ui/fret.toml",
        format!(
            "[package]\nname = 'ui'\nversion = '1.0.0'\nrole = '{role}'\nentry = 'src/ui.fret'\n"
        ),
    );
    fs.insert_text("ui/src/ui.fret", format!("@fret(1)\n{source}"));
    compile_package(&fs, "ui", None, &CompileOptions::default())
}

#[track_caller]
fn clean(output: &CompileOutput) {
    assert!(output.diagnostics.is_empty(), "{:#?}", output.diagnostics);
}

#[track_caller]
fn rejects(output: &CompileOutput, code: &str, message: &str) {
    assert!(output.fretb.is_none());
    assert!(
        output.diagnostics.iter().any(|d| {
            d.severity == Severity::Error
                && d.code == code
                && d.message.contains(message)
                && d.span.is_some_and(|(start, end)| start < end)
        }),
        "expected {code} ({message}): {:#?}",
        output.diagnostics
    );
}

#[test]
fn theme_masks_classify_overrides_in_the_emitted_token_table() {
    for (ty, base, override_, mask) in [
        ("Color", "#fff", "#000", 1),
        ("Length", "12dp", "16dp", 6),
        ("RatioScale", "1.0x", "1.4x", 6),
        ("Number", "1.0", "1.4", 7),
        ("Ratio", "25%", "75%", 7),
        ("String", "\"a\"", "\"b\"", 7),
        ("TextStyle", "{ font_size: 12dp }", "{ font_size: 18dp }", 7),
        ("RatioScale", "1.0x", "1.0x", 6),
    ] {
        let output = package(
            "app",
            &format!(
                "tokens Palette {{ value: {ty} = {base} }}\n\
                 theme changed for Palette {{ value = {override_} }}\n\
                 export component App() {{ row @theme(apply: changed) }}\n"
            ),
        );
        clean(&output);
        let bundle = Bundle::verify(output.fretb.as_deref().unwrap(), BundleRole::App, None);
        let raw = SafeBytes(bundle.require_section(SectionKind::RawTokenTables));
        assert_eq!(raw.u32_le(0), Some(1)); // One schema.
        assert_eq!(raw.u32_le(4), Some(1)); // One theme.
        assert_eq!(raw.u32_le(20), Some(1)); // One field in the schema.
        let theme = 16 + 8 + 4 + if ty == "TextStyle" { 64 } else { 16 };
        assert_eq!(
            raw.u8_at(theme + 6),
            Some(mask),
            "{ty} {base} -> {override_}"
        );
        assert_eq!(raw.u32_le(theme + 8), Some(1));
    }
}

#[test]
fn explicit_theme_override_can_restore_the_base_value() {
    let output = package(
        "app",
        r#"
tokens Palette {
    measure: Length = 12dp
    inset: Length = $Palette.measure
    outer: Length = $Palette.inset + 2dp
    stable: Length = 8dp
}
theme larger for Palette { measure = 16dp }
theme reset for Palette { measure = 12dp }
export component App() { row @theme(apply: [larger, reset]) }
"#,
    );
    clean(&output);
    let bundle = Bundle::verify(output.fretb.as_deref().unwrap(), BundleRole::App, None);
    let raw = SafeBytes(bundle.require_section(SectionKind::RawTokenTables));
    let schema_value = 16 + 8;
    let larger = schema_value + 4 * 20;
    let reset = larger + 12 + 3 * 20;
    assert_eq!(raw.u32_le(4), Some(2));
    assert_eq!(raw.u32_le(larger + 8), Some(3));
    assert_eq!(raw.u32_le(reset + 8), Some(3));
    assert_eq!(raw.u8_at(reset + 6), Some(6));
    for slot in 0..3 {
        let offset = slot * 20;
        let baseline = raw.slice(schema_value + offset, 20).unwrap();
        assert_eq!(raw.slice(reset + 12 + offset, 20), Some(baseline));
        assert_ne!(raw.slice(larger + 12 + offset, 20), Some(baseline));
    }
}

#[test]
fn builtin_properties_are_closed_in_actuals_when_blocks_skins_and_root_forwarding() {
    for property in [
        "shrink: 0",
        "flex_grow: 1",
        "padding_start: 8dp",
        "grid_template_columns: [1fr]",
        "align_items: .center",
        "border_raduis: 4dp",
        "width: 32dp",
        "height: 32dp",
    ] {
        let key = property.split_once(':').unwrap().0;
        for node in [
            format!("row({property})"),
            format!("row {{ when .hover {{ {property} }} }}"),
        ] {
            let output = package("app", &format!("export component App() {{ {node} }}"));
            rejects(&output, "E205", key);
        }
        for source in [
            format!("skin Invalid {{ when .hover {{ {property} }} }}"),
            format!(
                "component Surface(...root: Props<Layout, Paint>) {{ row(...root) }}\n\
                 export component App() {{ Surface({property}) }}"
            ),
            format!(
                "component Surface(...root: Props<Layout, Paint>) {{ row(...root) }}\n\
                 export component App() {{ Surface() {{ when .hover {{ {property} }} }} }}"
            ),
        ] {
            rejects(&package("app", &source), "E205", key);
        }
    }
    clean(&package(
        "app",
        r#"
component Channel(inout selection: RowKey?) {
    row(value <=>? selection)
}
export component App() {
    state selection: RowKey? = null
    col(pad_start: 8dp, border_start_width: 1px, overflow: .clip) {
        row(align_y: .center, radius_bottom_start: 4dp, transform: { x: 2dp, scale: 1.0 })
        scroll_view(axis: .y, overscroll: .contain, ensure_visible_key: 1u64) {
            text("Wrapped", overflow_wrap: .anywhere, aria_label: "Label", max_lines: 2)
        }
        text_input(default_value: "edit", max_length: 8, ime_purpose: .normal)
        row(value: selection)
        row(value <=> selection)
        Channel(selection <=> selection)
        icon(fill: #fff)
        meter(unit: "kg", width: "custom")
        host_slot(key: "inspector")
        render_slot(id: 7)
    }
}
"#,
    ));
    let source = r#"
component HostNode(...root: Props<Layout>) { meter(...root) }
component Relay(...root: Props<Layout>) { HostNode(...root) }
component NativeNode(...root: Props<Layout>) { slider(...root) }
export component App() { col { meter(unit: "kg"); Relay(unit: "kg", width: "host"); NativeNode() } }
"#;
    clean(&package("app", source));
    for (node, property) in [
        ("render_slot(vertex_count: 7)", "vertex_count"),
        ("icon(icon_path: \"M0 0H4\")", "icon_path"),
    ] {
        let output = package("app", &format!("export component App() {{ {node} }}"));
        rejects(&output, "E205", property);
    }
    for node in [
        "slider(typo: 1)",
        "NativeNode(typo: 1)",
        "slider { when .hover { typo: 1 } }",
    ] {
        rejects(
            &package(
                "app",
                &source.replace("NativeNode() }", &format!("{node} }}")),
            ),
            "E205",
            "typo",
        );
    }
}

#[test]
fn display_modes_are_closed_and_do_not_typecheck_struct_fields_as_style() {
    for value in [
        ".flex",
        ".grid",
        ".block",
        "flag ? .grid : .auto",
        "match flag { true => .auto, false => .flex }",
    ] {
        rejects(
            &package(
                "app",
                &format!("export component App(flag: Bool) {{ row(display: {value}) }}"),
            ),
            "E205",
            "display expects .auto, .none or .contents",
        );
    }
    clean(&package(
        "app",
        r##"
struct Palette { display: Color }
export component App(open: Bool, palette: Palette = { display: #fff }) {
    let mode = open ? .auto : null
    row(display: .auto, bg: palette.display) {
        col(display: .none)
        stack(display: open ? .contents : .none) { row }
        col(display: mode ?? .none)
    }
}
"##,
    ));
    let source = r#"
enum Mode { Wrapped(u64), Default }
export component App(pick: Bool) {
    let mode: Mode = pick ? .Wrapped(.auto) : .Default
    row(display: match mode { .Wrapped(value) => value, .Default => .none })
}
"#;
    clean(&package("app", source));
    rejects(
        &package("app", &source.replace(".Wrapped(.auto)", ".Wrapped(.grid)")),
        "E205",
        "display expects .auto, .none or .contents",
    );
}

#[test]
fn grid_tracks_admit_only_the_closed_track_algebra() {
    let grid = |axis: &str, value: &str| {
        package(
            "app",
            &format!(
                "export component App(w: Length, flag: Bool, progress: Ratio, size: Size = .fit) {{ grid({axis}: {value}) }}"
            ),
        )
    };
    for axis in ["cols", "rows"] {
        clean(&grid(
            axis,
            "[0, .fit, 20%, w + 8dp, 1fr, fit_content(18dp), minmax(.fit, fr(2)), repeat(2, minmax(12dp, .fit))]",
        ));
        clean(&grid(
            axis,
            "[flag ? w : .fit, match flag { true => .fit, false => w + 8dp }, fit_content((progress > 50%) ? 100dp : 200dp)]",
        ));
        for track in [
            "false",
            "size",
            ".auto",
            ".fill",
            ".unbounded",
            ".split_lead",
            ".fit(1)",
            "flex_fit(2)",
            "minmax(1fr, 2fr)",
            "minmax(fr(1), 2fr)",
            "minmax(fit_content(10dp), 20dp)",
            "minmax(2dp, repeat(2, 1fr))",
            "minmax(1dp)",
            "fit_content()",
            "fit_content(20%, 10dp)",
            "fit_content(20% + 2dp)",
            "fit_content(1fr)",
            "repeat(2)",
            "repeat(2, 1fr, 2fr)",
            "repeat(2.0, 1fr)",
            "repeat(2, [1fr])",
        ] {
            rejects(&grid(axis, &format!("[{track}]")), "E205", "");
        }
        for tracks in [
            "[]",
            "[repeat(0, 1fr)]",
            "[repeat(64, .fit), 1fr]",
            "[flag ? repeat(64, 1fr) : 1fr, 1fr]",
            "[match flag { true => 1fr, false => repeat(64, 1fr) }, 1fr]",
        ] {
            rejects(&grid(axis, tracks), "E309", "64");
        }
    }
    rejects(
        &package(
            "app",
            "export component App() { let p: Length = 20%; grid(cols: [fit_content(p)]) }",
        ),
        "E205",
        "non-percent Length",
    );
    let source = r#"
enum Measure { Fixed(length: Length, marker: Bool), Other }
enum Count { Tracks(Int) }
export component App(pick: Bool) {
    let units: Measure = pick ? .Fixed(length: 20dp, marker: true) : .Other
    let steps: Count = .Tracks(2)
    let n = match steps { .Tracks(count) => count }
    let height = match units { .Fixed(length: length, ...) => length, .Other => 12dp }
    grid(cols: [repeat(n, fit_content(height))])
}
"#;
    clean(&package("app", source));
    rejects(
        &package("app", &source.replace("20dp", "20%")),
        "E205",
        "non-percent Length",
    );
    rejects(
        &package("app", &source.replace(".Tracks(2)", ".Tracks(65)")),
        "E309",
        "64",
    );
    for prop in ["grid_col", "grid_row", "col_span", "row_span"] {
        let placement = |expr| {
            package(
                "app",
                &format!("export component App() {{ let n = 64; grid {{ row({prop}: {expr}) }} }}"),
            )
        };
        for valid in ["1", "64"] {
            clean(&placement(valid));
        }
        for invalid in ["0", "-1", "64 + 1", "n + 1"] {
            rejects(&placement(invalid), "E309", prop);
        }
    }
}

#[test]
fn grid_constant_analysis_reuses_each_immutable_initializer() {
    use std::fmt::Write;

    let mut source = String::from("export component App() { let n0 = 2\n");
    for i in 1..=48 {
        let prev = i - 1;
        writeln!(source, "let n{i} = n{prev} + n{prev} - n{prev}").unwrap();
    }
    source.push_str("grid(cols: [repeat(n48, 1fr)]) { row(grid_col: n48 + 62) } }");
    clean(&package("app", &source));
    rejects(
        &package("app", &source.replace("+ 62", "+ 63")),
        "E309",
        "grid_col",
    );
}

#[test]
fn native_properties_use_the_descriptor_value_domains() {
    let source = r#"
component NumberRoot(...root: Props<Layout>) { row(...root) }
component Editor() wraps headless::DragNumber { NumberRoot(precision: 3, drag_speed: 2.0, wheel_adjust: true, unit: "kg") }
export component App() { col { Editor(); slider(collision: .swap, orientation: "vertical", large_step: 2) } }
"#;
    clean(&package("app", source));
    for (valid, invalid) in [
        ("precision: 3", "precision: \"bad\""),
        ("precision: 3", "precision: 3.0"),
        ("drag_speed: 2.0", "drag_speed: \"fast\""),
        ("wheel_adjust: true", "wheel_adjust: 1"),
        ("unit: \"kg\"", "unit: false"),
        ("collision: .swap", "collision: .bounce"),
        ("orientation: \"vertical\"", "orientation: \"diagonal\""),
    ] {
        rejects(&package("app", &source.replace(valid, invalid)), "E205", "");
    }
    rejects(
        &package(
            "app",
            "export component App() { drag_number(precision: \"bad\") }",
        ),
        "E205",
        "precision",
    );
    rejects(
        &package(
            "app",
            "export component App() { slider { when .hover { collision: .bounce } } }",
        ),
        "E205",
        "collision",
    );
}

#[test]
fn forwarding_icon_fill_requires_paint_capability() {
    let source = r##"
component Glyph(...root: Props<Layout>) { icon(...root) }
export component App() { Glyph(fill: #fff) }
"##;
    rejects(&package("app", source), "E412", "capabilities");
    for caps in ["Paint", "Layout, Paint"] {
        clean(&package("app", &source.replace("Layout", caps)));
    }
}

#[test]
fn numeric_controller_bounds_use_the_controller_context() {
    for controller in ["Slider", "DragNumber"] {
        let source = format!(
            "export component App(lo: Number, hi: Number?, by: Int) wraps headless::{controller} {{\n\
                row(min: lo, max: hi, step: by) {{ when .disabled {{ min: null; max: 5 }} }}\n\
            }}"
        );
        clean(&package("app", &source));
        rejects(
            &package("app", &source.replace("min: lo", "min: 8dp")),
            "E205",
            "",
        );
    }
    clean(&package(
        "app",
        "export component App() { slider(min: 0, max: 100.0, step: 0.5) }",
    ));
    for controller in ["ScrollBar", "ScrollArea", "SplitPane"] {
        let source = format!(
            "export component App(by: Number?) wraps headless::{controller} {{ row(step: by) }}"
        );
        clean(&package("app", &source));
        rejects(
            &package("app", &source.replace("step: by", "step: 1dp")),
            "E205",
            "",
        );
    }
    clean(&package(
        "app",
        "export component App() wraps headless::Meter { row(min: 0, max: 1.0) }",
    ));
    for (controller, prop) in [
        ("Meter", "step"),
        ("ScrollBar", "min"),
        ("ScrollBar", "max"),
    ] {
        rejects(
            &package(
                "app",
                &format!(
                    "export component App() wraps headless::{controller} {{ row({prop}: 1) }}"
                ),
            ),
            "E205",
            prop,
        );
    }
    let toast =
        "export component App() wraps headless::ToastViewport { row(default_expanded: false) }";
    clean(&package("app", toast));
    rejects(
        &package("app", &toast.replace(": false", ": 1")),
        "E205",
        "",
    );
    clean(&package(
        "app",
        r#"
component SliderRoot(lo: Number) { row(min: lo) { row(min: 8dp) } }
export component App(lo: Number) wraps headless::Slider { SliderRoot(lo: lo) }
"#,
    ));
    clean(&package(
        "app",
        "export component App() { row(min: 8dp, max: 32dp) }",
    ));
    rejects(
        &package("app", "export component App() { row(min: 8) }"),
        "E205",
        "",
    );
}

#[test]
fn a_delegated_root_is_checked_in_each_instance_context() {
    let source = r#"
component Surface(...root: Props<Layout>) { row(...root) }
component Relay(...root: Props<Layout>) { Surface(...root) }
component Volume(lo: Number, hi: Number?) wraps headless::Slider {
    Relay(min: lo, max: hi, step: 0.5)
}
component Scroll(by: Number) wraps headless::ScrollArea { Relay(step: by) }
export component App() { col { Surface(min: 8dp); Volume(lo: 0, hi: 1); Scroll(by: 1) } }
"#;
    clean(&package("app", source));
    for (from, to) in [
        ("min: lo", "min: 8dp"),
        ("min: 8dp", "min: 8"),
        ("step: by", "step: 8dp"),
    ] {
        rejects(&package("app", &source.replace(from, to)), "E205", "");
    }
}

#[test]
fn native_events_bind_named_and_positional_payloads_with_controller_types() {
    let source = r#"
component DockTabBar(active: RowKey?) wraps headless::Tabs {
    event closed(RowKey)
    event changed(RowKey?)
    row(value: active) {
        on close(tab) => emit self::closed(tab)
        on change(next) => emit self::changed(next)
    }
}
component Outline() wraps headless::TreeView {
    event renamed(key: RowKey, label: String)
    event selected(List<RowKey>)
    event activated(RowKey)
    col(selection_mode: .multiple, default_value: [1u64]) {
        on rename(label: new_name, key: item) => emit self::renamed(item, new_name)
        on select(rows) => emit self::selected(rows)
        on activate(row_key) => emit self::activated(row_key)
    }
}
component Transfer() wraps headless::SlotTransfer {
    event picked(RowKey)
    event moved(from: RowKey, to: RowKey)
    row {
        on pickup(source) => emit self::picked(source)
        on transfer(source, destination) => emit self::moved(source, destination)
        on cancel(source) => emit self::picked(source)
        row(item_key: 1u64) as part slot
    }
}
export component App() {
    event changed(String)
    event changed_slider(Number)
    event changed_range(List<Number>)
    event changed_number(Number?)
    col {
        DockTabBar(active: null)
        Outline()
        Transfer()
        text_input(value: "old") { on change(next) => emit self::changed(next) }
        slider(value: 0) {
            on change(next) => {
                let inferred = [next]
                emit self::changed_range(inferred)
                emit self::changed_slider(next * 0.5)
            }
        }
        slider(value: [0, 1]) { on change(next) => emit self::changed_range(next) }
        drag_number(value: 1.0, allow_empty: true) { on change(next) => emit self::changed_number(next) }
    }
}
"#;
    let output = package("app", source);
    clean(&output);
    let bundle = Bundle::verify(output.fretb.as_deref().unwrap(), BundleRole::App, None);
    let binders = rom_event_fields(&bundle);
    for (owner, name, ordinal) in [
        ("DockTabBar", "key", 0),
        ("Outline", "label", 1),
        ("Outline", "key", 0),
        ("Transfer", "from", 0),
        ("Transfer", "to", 1),
    ] {
        assert!(
            binders.contains(&(owner, Some(name), ordinal)),
            "{binders:?}"
        );
    }
    for (from, to) in [
        ("close(tab)", "close(unknown: tab)"),
        ("event closed(RowKey)", "event closed(String)"),
        (
            "transfer(source, destination)",
            "transfer(source, destination, extra)",
        ),
    ] {
        rejects(&package("app", &source.replace(from, to)), "E205", "");
    }
    clean(&package(
        "app",
        r#"
component Child() wraps headless::Tabs {
    event close(reason: String)
    row
}
export component App() {
    event dismissed(String)
    Child() { on close(reason) => emit self::dismissed(reason) }
}
"#,
    ));
    rejects(
        &package(
            "app",
            "export component App() wraps headless::Popover { row { on dismiss(extra) => emit self::unused() } }",
        ),
        "E205",
        "payload field",
    );
}

#[test]
fn controller_events_use_native_modes_and_payload_shapes() {
    let source = r#"
export component App(can_clear: Bool, current: Number?) {
    event resized(List<Number?>)
    event integral(Int)
    event moved(sources: List<Int>, target: Int, zone: String)
    event received(external: Bool, kind: u64, handles: List<u64>, text: String?, target: String, zone: String)
    event closed(String)
    event expanded(Bool)
    event submitted()
    col {
        let whole = true
        drag_number(allow_empty: can_clear) {
            on change(amount) => {
                let inferred = [amount]
                emit self::resized(inferred)
            }
        }
        drag_number(value: current) {
            on change(amount) => {
                let inferred = [amount]
                emit self::resized(inferred)
            }
        }
        drag_number(default_value: null) {
            on change(amount) => {
                let inferred = [amount]
                emit self::resized(inferred)
            }
        }
        drag_number(integer: whole) { on change(amount) => emit self::integral(amount) }
        tree_view(value: -1, selection_mode: .single) {
            on drop(sources, target, zone) => emit self::moved(sources: sources, target: target, zone: zone)
        }
        tree_view(value: "target", selection_mode: .single) {
            on drop(external: from_host, kind: tag, handles: ids, text: message, target: row_id, zone: drop_zone) =>
                emit self::received(external: from_host, kind: tag, handles: ids, text: message, target: row_id, zone: drop_zone)
        }
        tree_view(default_value: "target") {
            on drop(target: row_id, ...) => emit self::closed(row_id)
        }
        tabs(value: "main") { on close(key) => emit self::closed(key) }
        toast_viewport { on expanded_change(open) => emit self::expanded(open) }
        form { on submit => emit self::submitted() }
    }
}
"#;
    let output = package("app", source);
    clean(&output);
    let bundle = Bundle::verify(output.fretb.as_deref().unwrap(), BundleRole::App, None);
    let fields = rom_event_fields(&bundle);
    for name in [
        "sources", "target", "zone", "external", "kind", "handles", "text", "expanded",
    ] {
        assert!(
            fields.iter().any(|(_, field, _)| *field == Some(name)),
            "{fields:?}"
        );
    }
    rejects(
        &package(
            "app",
            &source.replace("on submit =>", "on submit(extra) =>"),
        ),
        "E205",
        "payload field",
    );
    for (control, actuals, style) in [
        ("drag_number", "integer: mode", ""),
        ("listbox", "multiple: mode", ""),
        (
            "tree_view",
            "selection_mode: mode ? .single : .multiple",
            "",
        ),
        ("listbox", "multiple: false", "when mode { multiple: true }"),
    ] {
        let dynamic = format!(
            "export component App(mode: Bool) {{ event changed(); {control}({actuals}) {{ {style} on change(next) => emit self::changed() }} }}"
        );
        rejects(&package("app", &dynamic), "E205", "dynamic");
        clean(&package("app", &dynamic.replace("change(next)", "change")));
    }
}

#[test]
fn a_clearing_toggle_group_binds_a_nullable_key() {
    for mode in ["", ", allow_empty: true", ", allow_empty: can_clear"] {
        let source = format!(
            r#"
export component App(can_clear: Bool) {{
    event changed(List<String?>)
    toggle_group(value: "current"{mode}) {{
        on change(key) => {{
            let inferred = [key]
            emit self::changed(inferred)
        }}
    }}
}}
"#
        );
        clean(&package("app", &source));
    }
    clean(&package(
        "app",
        r#"
export component App() {
    event changed(String)
    toggle_group(value: "current", allow_empty: false) {
        on change(key) => emit self::changed(key)
    }
}
"#,
    ));
}

#[test]
fn slider_change_uses_forwarded_values_or_resolved_thumb_parts() {
    let source = r#"
component Range(...root: Props<Layout>) wraps headless::Slider {
    event changed(List<Number>)
    row(...root) { on change(next) => emit self::changed(next) }
}
component Relay(...root: Props<Layout>) { Range(...root) }
component Grip() { row as export part grip: Skin<Paint> }
export component App() {
    event changed(List<Number>)
    col {
        Relay(default_value: [0, 1])
        slider {
            on change(next) => emit self::changed(next)
            row as part track
            Grip() as part thumb = grip
            row as part thumb
        }
    }
}
"#;
    clean(&package("app", source));
    rejects(&package("app", &source.replace("[0, 1]", "0")), "E205", "");
    rejects(
        &package("app", &source.replace("row as part thumb", "row")),
        "E205",
        "",
    );
    let dynamic = source
        .replace("App()", "App(more: Bool)")
        .replace("row as part thumb", "if more { row as part thumb }");
    rejects(&package("app", &dynamic), "E205", "Slider value shape");
    clean(&package(
        "app",
        &dynamic.replace(
            "on change(next) => emit self::changed(next)\n            row as part track",
            "on change => { let ignored = 0 }\n            row as part track",
        ),
    ));
}

#[test]
fn native_selection_uses_part_keys_and_forwarded_modes() {
    let source = r#"
component OptionRoot(id: String, ...root: Props<Paint>) { row(item_key: id, ...root) }
component OptionSurface(id: String, ...root: Props<Paint>) { OptionRoot(id: id, ...root) }
component OptionRow(id: String) { OptionSurface(id: id) as export part choice: Skin<Paint> }
component Choices(...root: Props<Layout>) wraps headless::Listbox {
    event picked(List<String>)
    col(multiple: false, ...root) {
        on select(keys) => emit self::picked(keys)
        OptionRow(id: "one") as part option = choice
        row(item_key: "two") as part option
    }
}
export component App(multiple: Bool) { Choices(multiple: true) }
"#;
    clean(&package("app", source));
    for (from, to, detail) in [
        (
            "Choices(multiple: true)",
            "Choices(multiple: multiple)",
            "dynamic `multiple`",
        ),
        ("item_key: \"two\"", "item_key: 2", "RowKey type"),
        ("item_key: \"two\"", "item_key: 2u64", "RowKey type"),
        (
            "col(multiple: false, ...root)",
            "col(...root, multiple: false)",
            "expression type",
        ),
    ] {
        rejects(&package("app", &source.replace(from, to)), "E205", detail);
    }
    rejects(
        &package(
            "app",
            "export component App() { event picked(RowKey?); listbox { on select(key) => emit self::picked(key) } }",
        ),
        "E205",
        "RowKey type",
    );
}

#[test]
fn native_selection_checks_the_fallback_of_an_optional_part_key() {
    let source = r#"
export component App(key_id: Int?) {
    event changed(List<Int>)
    listbox(multiple: true) {
        on select(keys) => emit self::changed(keys)
        row(item_key: key_id) as part option
    }
}
"#;
    clean(&package("app", source));
    rejects(
        &package(
            "app",
            &source.replace("item_key: key_id", "item_key: key_id, key: \"fallback\""),
        ),
        "E205",
        "RowKey type",
    );
}

#[test]
fn drag_number_uses_effective_integer_and_nullable_modes() {
    let source = r#"
component Editor(...root: Props<Layout>) wraps headless::DragNumber {
    event edited(Int?)
    row(integer: false, ...root) { on change(amount) => emit self::edited(amount) }
}
export component App(integer: Bool, clear: Bool) { Editor(integer: true, allow_empty: clear) }
"#;
    clean(&package("app", source));
    rejects(
        &package("app", &source.replace("integer: true", "integer: integer")),
        "E205",
        "dynamic `integer`",
    );
    rejects(
        &package("app", &source.replace("edited(Int?)", "edited(Int)")),
        "E205",
        "expression type",
    );
    clean(&package(
        "app",
        &source
            .replace("edited(Int?)", "edited(Int)")
            .replace("allow_empty: clear", "allow_empty: false"),
    ));
}

fn rom_event_fields<'a>(bundle: &Bundle<'a>) -> Vec<(&'a str, Option<&'a str>, u32)> {
    let strings = SafeBytes(bundle.require_section(SectionKind::StringAndSymPool));
    let strings_start = 32 + strings.u32_le(0).unwrap() as usize * 8;
    let string = |id: u32| {
        let entry = 32 + id as usize * 8;
        let start = strings_start + strings.u32_le(entry).unwrap() as usize;
        let length = strings.u32_le(entry + 4).unwrap() as usize;
        std::str::from_utf8(strings.slice(start, length).unwrap()).unwrap()
    };
    let rom = SafeBytes(bundle.require_section(SectionKind::TemplateRom));
    let mut offset = 16;
    let mut fields = Vec::new();
    for _ in 0..rom.u32_le(0).unwrap() {
        let owner = string(rom.u32_le(offset + 4).unwrap());
        let values = rom.u32_le(offset + 8).unwrap() as usize;
        let records = rom.u32_le(offset + 12).unwrap();
        offset += 16;
        for _ in 0..records {
            let refs = usize::from(rom.u16_le(offset + 2).unwrap());
            let words = usize::from(rom.u16_le(offset + 18).unwrap());
            if rom.u16_le(offset) == Some(SyntaxKind::BindField as u16) && words != 0 {
                assert_eq!(words, 2);
                let symbol = rom.u32_le(offset + 8).unwrap();
                let name = (symbol != u32::MAX).then(|| string(symbol));
                let ordinal = rom.u32_le(offset + 20 + refs * 4).unwrap();
                fields.push((owner, name, ordinal));
            }
            offset += 20 + (refs + words) * 4;
        }
        offset += values * 20;
    }
    fields
}

#[test]
fn a_mod_reports_only_its_own_unused_asset_globs() {
    let mut fs = MemoryPackageFs::new();
    fs.insert_text(
        "fret.toml",
        "[workspace]\nmembers = ['host', 'art', 'mod']\n",
    );
    fs.insert_text(
        "host/fret.toml",
        "[package]\nname = 'host'\nversion = '1.0.0'\nrole = 'app'\nentry = 'src/host.fret'\n\
         [dependencies]\nart = { path = '../art' }\n\
         [assets]\ninclude = ['assets/host.svg']\n[lints]\nunused_asset_glob = 'deny'\n",
    );
    fs.insert_text(
        "host/src/host.fret",
        "@fret(1)\nimport { Mark } from \"art\"\nconst own: AssetRef<Icon> = \"assets/host.svg\"\n\
         export component Host() { row as export part surface: Skin<Paint> { Mark(); icon(own) } }\n",
    );
    fs.insert_text(
        "art/fret.toml",
        "[package]\nname = 'art'\nversion = '1.0.0'\nrole = 'library'\n\
         [exports]\n'.' = 'src/art.fret'\n\
         [assets]\ninclude = ['assets/icon.svg']\n[lints]\nunused_asset_glob = 'deny'\n",
    );
    fs.insert_text(
        "art/src/art.fret",
        "@fret(1)\nconst glyph: AssetRef<Icon> = \"assets/icon.svg\"\nexport component Mark() { icon(glyph) }\n",
    );
    fs.insert_text(
        "mod/fret.toml",
        "[package]\nname = 'mod'\nversion = '1.0.0'\nrole = 'mod'\nentry = 'src/mod.fret'\n\
         [mod]\ntarget = 'host'\ntarget_version = '>=1.0, <2.0'\n\
         [assets]\ninclude = ['assets/unused.svg', 'assets/used.svg']\n[lints]\nunused_asset_glob = 'warn'\n",
    );
    fs.insert_text(
        "mod/src/mod.fret",
        "@fret(1)\nconst glyph: AssetRef<Icon> = \"assets/used.svg\"\n@mod override Host { part surface { bg: #fff } }\n",
    );
    for asset in [
        "host/assets/host.svg",
        "art/assets/icon.svg",
        "mod/assets/used.svg",
        "mod/assets/unused.svg",
    ] {
        fs.insert_text(asset, "<svg width=\"8\" height=\"8\"/>");
    }
    let opts = CompileOptions::default();
    let host = compile_package(&fs, "host", None, &opts);
    clean(&host);
    assert!(host.fretb.is_some());
    let output = compile_package(&fs, "mod", None, &opts);
    assert!(output.fretb.is_some(), "{:#?}", output.diagnostics);
    let [diagnostic] = output.diagnostics.as_slice() else {
        panic!("expected one Mod lint: {:#?}", output.diagnostics);
    };
    assert_eq!(diagnostic.code, "unused_asset_glob");
    assert_eq!(diagnostic.path, "mod/fret.toml");
    assert_eq!(diagnostic.severity, Severity::Warning);
    assert!(diagnostic.message.contains("assets/unused.svg"));
}

#[test]
fn a_mod_reports_unused_asset_globs_from_imported_libraries() {
    let mut fs = MemoryPackageFs::new();
    fs.insert_text(
        "fret.toml",
        "[workspace]\nmembers = ['host', 'mod', 'art']\n",
    );
    fs.insert_text(
        "host/fret.toml",
        "[package]\nname = 'host'\nversion = '1.0.0'\nrole = 'app'\nentry = 'src/main.fret'\n",
    );
    fs.insert_text(
        "host/src/main.fret",
        "@fret(1)\nexport component Host() { row as export part surface: Skin<Paint> }\n",
    );
    fs.insert_text("mod/fret.toml", "[package]\nname = 'mod'\nversion = '1.0.0'\nrole = 'mod'\nentry = 'src/main.fret'\n[mod]\ntarget = 'host'\ntarget_version = '>=1.0, <2.0'\n[dependencies]\nart = { path = '../art' }\n");
    fs.insert_text(
        "mod/src/main.fret",
        "@fret(1)\nimport { ink } from \"art\"\n@mod override Host { part surface { bg: ink } }\n",
    );
    fs.insert_text("art/fret.toml", "[package]\nname = 'art'\nversion = '1.0.0'\nrole = 'library'\n[exports]\n'.' = 'src/art.fret'\n'./extra' = 'src/extra.fret'\n[assets]\ninclude = ['assets/icon.svg']\n[lints]\nunused_asset_glob = 'deny'\n");
    fs.insert_text(
        "art/src/art.fret",
        "@fret(1)\nexport const ink: Color = #fff\n",
    );
    fs.insert_text(
        "art/src/extra.fret",
        "@fret(1)\nexport const accent: Color = #000\n",
    );
    fs.insert_text("art/assets/icon.svg", "<svg width=\"8\" height=\"8\"/>");
    let output = compile_package(&fs, "mod", None, &CompileOptions::default());
    let [diagnostic] = output.diagnostics.as_slice() else {
        panic!("expected one dependency lint: {:#?}", output.diagnostics);
    };
    assert_eq!(diagnostic.code, "unused_asset_glob");
    assert_eq!(diagnostic.path, "art/fret.toml");
    assert_eq!(diagnostic.severity, Severity::Error);
    assert!(output.fretb.is_none());
}

#[test]
fn a_mod_does_not_lint_asset_globs_for_a_partial_shared_library() {
    let mut fs = MemoryPackageFs::new();
    fs.insert_text(
        "fret.toml",
        "[workspace]\nmembers = ['host', 'mod', 'art']\n",
    );
    fs.insert_text("host/fret.toml", "[package]\nname = 'host'\nversion = '1.0.0'\nrole = 'app'\nentry = 'src/main.fret'\n[dependencies]\nart = { path = '../art' }\n");
    fs.insert_text("host/src/main.fret", "@fret(1)\nimport { host_icon } from \"art/host\"\nexport component Host() { row as export part surface: Skin<Paint> { icon(host_icon) } }\n");
    fs.insert_text("mod/fret.toml", "[package]\nname = 'mod'\nversion = '1.0.0'\nrole = 'mod'\nentry = 'src/main.fret'\n[mod]\ntarget = 'host'\ntarget_version = '>=1.0, <2.0'\n[dependencies]\nart = { path = '../art' }\n");
    fs.insert_text("mod/src/main.fret", "@fret(1)\nimport { ink } from \"art/mod\"\n@mod override Host { part surface { bg: ink } }\n");
    fs.insert_text("art/fret.toml", "[package]\nname = 'art'\nversion = '1.0.0'\nrole = 'library'\n[exports]\n'./host' = 'src/host.fret'\n'./mod' = 'src/mod.fret'\n[assets]\ninclude = ['assets/host.svg']\n[lints]\nunused_asset_glob = 'deny'\n");
    fs.insert_text(
        "art/src/host.fret",
        "@fret(1)\nexport const host_icon: AssetRef<Icon> = \"assets/host.svg\"\n",
    );
    fs.insert_text(
        "art/src/mod.fret",
        "@fret(1)\nexport const ink: Color = #fff\n",
    );
    fs.insert_text("art/assets/host.svg", "<svg width=\"8\" height=\"8\"/>");
    clean(&compile_package(
        &fs,
        "host",
        None,
        &CompileOptions::default(),
    ));
    let output = compile_package(&fs, "mod", None, &CompileOptions::default());
    clean(&output);
    assert!(output.fretb.is_some());
}

#[test]
fn library_pure_functions_have_the_same_inline_budget_as_app_dags() {
    let function = |parts: usize| {
        format!(
            "export fn message(value: String) -> String = f\"{}\"\n",
            "{value}".repeat(parts)
        )
    };
    let at_limit = function(128);
    clean(&package("library", &at_limit));
    let app = |function: &str| {
        format!("{function}export component App(value: String) {{ text(message(value)) }}")
    };
    assert!(package("app", &app(&at_limit)).fretb.is_some());
    rejects(&package("library", &function(129)), "E611", "256");
    rejects(
        &package(
            "library",
            &format!(
                "{at_limit}export component Caption(value: String) {{ text(f\"{{message(value)}}\") }}"
            ),
        ),
        "E611",
        "256",
    );
}

#[test]
fn library_pure_functions_use_the_abi_branch_depth_limit() {
    let function = |levels: usize| {
        let body = (0..levels).fold("value".to_owned(), |tail, _| format!("flag ? ({tail}) : 0"));
        format!("export fn choose(flag: Bool, value: Int) -> Int = {body}")
    };
    clean(&package("library", &function(16)));
    rejects(&package("library", &function(17)), "E611", "choose");
}

#[test]
fn library_constants_and_pure_aliases_use_abi_verification_at_their_source() {
    let mut fs = MemoryPackageFs::new();
    fs.insert_text("ui/fret.toml", "[package]\nname = 'ui'\nversion = '1.0.0'\nrole = 'library'\n[exports]\n'.' = 'src/ui.fret'\n'./values' = 'src/values.fret'\n");
    fs.insert_text(
        "ui/src/ui.fret",
        "@fret(1)\nexport const unrelated: Int = 0\n",
    );
    let path = "ui/src/values.fret";
    let prefix = "@fret(1)\n// Original UTF-8 offsets 范围\n";
    let expr =
        |levels: usize| (0..levels).fold("1".to_owned(), |tail, _| format!("true ? ({tail}) : 0"));
    for head in ["export const value: Int", "let value: Int"] {
        fs.insert_text(path, format!("{prefix}{head} = {}\n", expr(16)));
        clean(&compile_package(
            &fs,
            "ui",
            None,
            &CompileOptions::default(),
        ));
        let decl = format!("{head} = {}", expr(17));
        fs.insert_text(path, format!("{prefix}{decl}\n"));
        let output = compile_package(&fs, "ui", None, &CompileOptions::default());
        let [diagnostic] = output.diagnostics.as_slice() else {
            panic!("expected one ABI diagnostic: {:#?}", output.diagnostics);
        };
        assert_eq!(diagnostic.code, "E611");
        assert_eq!(diagnostic.severity, Severity::Error);
        assert_eq!(diagnostic.path, path);
        assert_eq!(
            diagnostic.span,
            Some((prefix.len() as u32, (prefix.len() + decl.len()) as u32))
        );
    }
}

#[test]
fn library_size_clamps_reject_nested_size_operands_early() {
    let source = "export fn bounded(value: Length) -> Size = clamp(4dp, value, 64dp)\n";
    let valid = format!(
        "{source}fn bounded_length(value: Length) -> Length = clamp(4dp, value, 64dp)\n\
             export component Caption(value: Length) {{\n\
                 text(\"x\", w: bounded(value), h: clamp(0dp, .fit, 80dp))\n\
                 row(w: clamp(0dp, bounded_length(value), 96dp))\n\
                 row(w: clamp(0dp, clamp(4dp, value, 64dp), 96dp))\n\
             }}"
    );
    clean(&package("library", &valid));
    let app = package("app", &valid);
    clean(&app);
    assert!(app.fretb.is_some());
    for invalid in [
        "export fn bad(value: Length) -> Size = clamp(0dp, bounded(value), 96dp)",
        "export fn bad(value: Length, compact: Bool) -> Size = clamp(0dp, compact ? bounded(value) : .fit, 96dp)",
        "export component Caption() { row(w: clamp(0dp, clamp(4dp, 1fr, 64dp), 96dp)) }",
        "export component Caption() { let s: Size = clamp(0dp, 1fr, 100dp); row(w: clamp(0dp, s, 96dp)) }",
        "export component Caption() { let s: Size = clamp(0dp, 1fr, 100dp); row(w: clamp(0dp, [s][0], 96dp)) }",
        "export component Caption(flag: Bool) { let s: Size = clamp(0dp, 1fr, 100dp); row(w: clamp(0dp, flag ? s : .fit, 96dp)) }",
        "export component Caption(flag: Bool) { let s: Size = clamp(0dp, 1fr, 100dp); row(w: clamp(0dp, match flag { true => .fit, false => s }, 96dp)) }",
        "enum Bounds { Bounded(Size), Fit }\nexport component Caption(flag: Bool) { let wrapped: Bounds = flag ? .Bounded(clamp(0dp, 1fr, 100dp)) : .Fit; row(w: clamp(0dp, match wrapped { .Bounded(spec) => spec, .Fit => .fit }, 96dp)) }",
    ] {
        rejects(
            &package("library", &format!("{source}{invalid}")),
            "E611",
            "nested",
        );
    }
}

#[test]
fn size_clamp_accepts_a_coalesced_optional_size() {
    let source = r#"
export component App(val: Size?, flag: Bool) {
    col {
        row(w: clamp(0dp, val ?? 24dp, 96dp))
        row(w: val ?? clamp(0dp, .fit, 96dp))
        row(w: clamp(0dp, flag ? (val ?? 24dp) : 32dp, 96dp))
    }
}
"#;
    for role in ["app", "library"] {
        clean(&package(role, source));
    }
}

#[test]
fn skin_variant_diagnostic_counts_past_u16() {
    let parameters = (0..16)
        .map(|index| format!("p{index}: Bool = false"))
        .collect::<Vec<_>>()
        .join(", ");
    let output = package(
        "app",
        &format!("skin Variants({parameters}) {{ bg: #fff }}"),
    );
    rejects(&output, "E416", "65536 variants");
}

#[test]
fn composed_skins_apply_the_lut_budget_to_each_table() {
    let source = r#"
export component App() { row(skin: [Selection, Chrome]) }
skin Selection(active: Bool = false, flagged: Bool = false, pinned: Bool = false) {
    when active && .hover && .pressed && .disabled && .selected && .checked { bg: #aaa }
}
skin Chrome(compact: Bool = false, tinted: Bool = false, raised: Bool = false) {
    ...RtlPaint
    when raised && .hover && .invalid && .open && .active && .focused { opacity: 0.5 }
}
skin RtlPaint { when .rtl { bg: #888 } }
"#;
    let independent_tables = package("app", source);
    clean(&independent_tables);
    assert!(independent_tables.fretb.is_some());
    let exceeded = package(
        "app",
        &source.replace("when raised", "when raised && .rtl && .focus_visible"),
    );
    for axis in [
        "1024 entries",
        "512 entries",
        "Chrome",
        "raised (2)",
        ".hover",
        ".invalid",
        ".rtl",
        ".focus_visible",
    ] {
        rejects(&exceeded, "E416", axis);
    }
}

const KNOB: &str = r#"{
    "schema": 1, "package": "studio", "key": "Knob", "positional": "gain",
    "properties": [
        {"key":"gain","type":"Number","nullable":false,"required":true,"modes":["fixed","read","write"],"aliases":["dial-gain"]},
        {"key":"instant","type":"Duration","nullable":false,"modes":["fixed"]},
        {"key":"rotation","type":"Angle","nullable":false,"modes":["fixed","read"]},
        {"key":"mode","type":"KnobMode","nullable":false,"modes":["fixed","read"]}
    ],
    "property_coercions": [{"property":"instant","runtime":"duration_ms","conversion":"duration-to-ms"}],
    "parts": [{"id":"dial","min":1,"max":1,"placement":"child"}],
    "events": [
        {"key":"change","payload":{"kind":"value","type":"Number","nullable":false}},
        {"key":"commit","payload":{"kind":"fields","fields":[
            {"name":"amount","type":"Number","nullable":false},
            {"name":"from_drag","type":"Bool","nullable":false}
        ]}}
    ],
    "outputs": [
        {"key":"value","type":"Number","visibility":"public","use":"value"},
        {"key":"active","type":"Bool","visibility":"public","use":"paint"}
    ],
    "variants": [{"id":"KnobMode","cases":[{"name":"fine"}]}],
    "types": []
}"#;

#[test]
fn custom_catalog_types_values_and_emits_native_event_field_names() {
    let source = r#"
export component App(duration: Duration = 75ms) {
    event updated(Number)
    event committed(amount: Number, drag: Bool)
    out reading: Number = &knob.value
    col {
        Knob &knob(dial_gain: 0.25, instant: 75ms, rotation: 45deg, mode: .fine) {
            on change(next) => emit self::updated(next)
            on commit(next, drag) => emit self::committed(amount: next, drag: drag)
            row as part dial
        }
    }
}
"#;
    let mut fs = MemoryPackageFs::new();
    fs.insert_text(
        "ui/fret.toml",
        "[package]\nname='ui'\nversion='1.0.0'\nrole='app'\nentry='src/ui.fret'\n",
    );
    fs.insert_text("ui/src/ui.fret", format!("@fret(1)\n{source}"));
    let catalog = fret_compiler::catalog::ControlCatalog::from_json(KNOB).unwrap();
    let options = CompileOptions::default();
    let override_output =
        fret_compiler::compile_package_with_catalog(&fs, "ui", None, &options, &catalog);
    assert!(
        override_output.diagnostics.is_empty(),
        "{:?}",
        override_output.diagnostics
    );
    fs.insert_text("ui/fret.toml", "[package]\nname='ui'\nversion='1.0.0'\nrole='app'\nentry='src/ui.fret'\n[controls]\ncatalog='schemas/controls.fret-controls.json'\n");
    fs.insert_text("ui/schemas/controls.fret-controls.json", KNOB);
    let output = compile_package(&fs, "ui", None, &options);
    clean(&output);
    let bundle = Bundle::verify(output.fretb.as_deref().unwrap(), BundleRole::App, None);
    assert_eq!(
        rom_event_fields(&bundle),
        [
            ("App", None, 0),
            ("App", Some("amount"), 0),
            ("App", Some("from_drag"), 1),
        ]
    );
    assert_eq!(output.fretb, override_output.fretb);

    for (before, after, message) in [
        ("dial_gain: 0.25", r#"dial_gain: "high""#, "expression type"),
        ("dial_gain: 0.25", "speed: 1.0", "unknown property `speed`"),
        ("dial_gain: 0.25, ", "", "requires property `gain`"),
        ("row as part dial", "row", "requires part `dial`"),
        ("&knob.value", "&knob.active", "unknown output `active`"),
        (
            "commit(next, drag)",
            "commit(moved: drag)",
            "unknown event payload field",
        ),
        (
            "event updated(Number)",
            "event updated(Bool)",
            "expression type",
        ),
        ("mode: .fine", "mode: .coarse", "unknown `KnobMode` case"),
        ("instant: 75ms", "instant: -75ms", "expects Duration"),
        (
            "instant: 75ms",
            "instant: duration",
            "requires a fixed value",
        ),
    ] {
        fs.insert_text(
            "ui/src/ui.fret",
            format!("@fret(1)\n{}", source.replace(before, after)),
        );
        let result = compile_package(&fs, "ui", None, &options);
        assert!(result.fretb.is_none());
        assert!(
            result
                .diagnostics
                .iter()
                .any(|issue| issue.severity == Severity::Error && issue.message.contains(message)),
            "{after}\n{:?}",
            result.diagnostics
        );
    }
}
