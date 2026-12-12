use fret_compiler::{CompileOptions, CompileOutput, MemoryPackageFs, Severity, compile_package};

fn module(fs: &mut MemoryPackageFs, path: &str, source: &str) {
    let text = format!("@fret(1)\n{source}");
    let parsed = fret_syntax::parse(&text);
    fs.insert_text(path, &text);
    assert!(
        parsed.is_ok()
            || parsed
                .diagnostics()
                .iter()
                .all(|diagnostic| { matches!(diagnostic.spec_code(), Some("E414" | "E505")) }),
        "{path}\n{:#?}",
        parsed.diagnostics()
    );
}

fn app_fs(source: &str, manifest: &str) -> MemoryPackageFs {
    let mut fs = MemoryPackageFs::new();
    fs.insert_text(
        "app/fret.toml",
        format!("[package]\nname = 'app'\nversion = '1.0.0'\nrole = 'app'\nentry = 'src/main.fret'\n{manifest}"),
    );
    module(&mut fs, "app/src/main.fret", source);
    fs
}

fn app(source: &str) -> CompileOutput {
    compile_package(&app_fs(source, ""), "app", None, &CompileOptions::default())
}

fn contains(output: &CompileOutput, code: &str) {
    assert!(
        output
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.code == code
                && diagnostic.severity == Severity::Error
                && diagnostic.span.is_some()),
        "missing {code}: {:#?}",
        output.diagnostics
    );
}

fn clean(output: &CompileOutput) {
    assert!(
        output
            .diagnostics
            .iter()
            .all(|diagnostic| diagnostic.severity != Severity::Error),
        "{:#?}",
        output.diagnostics
    );
}

#[test]
fn wrapped_components_require_one_root_and_one_declared_spread_at_that_root() {
    for (params, body, code) in [
        ("", "row\n    col", "E411"),
        ("", "if true { row }", "E411"),
        ("", "row(display: .contents) { row; col }", "E411"),
        ("", "Pair()", "E411"),
        ("...root: Props<Layout>", "row", "E_UNUSED_ROOT_SPREAD"),
        ("...root: Props<Layout>", "row(...root, ...root)", "E411"),
        ("...root: Props<Layout>", "row { col(...root) }", "E411"),
        ("", "row(...root)", "E411"),
    ] {
        let output = app(&format!(
            "component Pair() {{ row; col }}\nexport component App({params}) wraps headless::TextInput {{\n    {body}\n}}"
        ));
        contains(&output, code);
        assert!(output.fretb.is_none());
    }
    contains(
        &app("export component App(...root: Props<Layout>) { row }"),
        "E_UNUSED_ROOT_SPREAD",
    );
}

#[test]
fn required_inout_accepts_only_a_writable_link_and_forbids_a_default() {
    let target = "component Editor(inout! value: Int) { row }\n";
    for caller in [
        "Editor(value: 0)",
        "Editor(value <=>? text_value)",
        "Editor()",
        "Editor(value <=> text_value)",
    ] {
        let output = app(&format!(
            "{target}export component App(inout text_value: Int = 0) {{ {caller} }}\n"
        ));
        contains(&output, "E407");
    }
    contains(
        &app("export component App(inout! value: Int = 0) { row }\n"),
        "E414",
    );
    clean(&app(&format!(
        "{target}export component App() {{\nstate store: Int = 0\nEditor(value <=> store using .enter | .blur)\n}}\n"
    )));
}

#[test]
fn forwarding_and_write_intent_stop_at_an_unconditional_place() {
    let prefix = r#"
struct Edit { value: Int }
context editor_value: Int
component Editor(inout value: Int = 0) { row }
export component App(inout upstream: Int) {
    state record: Edit = { value: 0 }
"#;
    for subtree in [
        "Editor(value <=>? upstream ?? record.value ?? 0)",
        "provide editor_value <=>? record.value ?? 0\n    row",
        "row { on press => emit write_intent(upstream ?? record.value ?? upstream, 1) }",
        "let record = 0\n    Editor(value <=> record)",
    ] {
        contains(&app(&format!("{prefix}{subtree}\n}}\n")), "E407");
    }
    clean(&app(&format!(
        "{prefix}Editor(value <=>? upstream ?? record.value)\n}}\n"
    )));
}

#[test]
fn slot_sites_require_exclusive_branches_and_matching_signatures() {
    clean(&app(r#"
component Panel(flag: Bool) {
    if flag { slot label(item: 1) { text("a") } }
    else { slot label(item: 2) { text("b") } }
    row
}
export component App() { Panel(flag: true) { fill label(item: _) { text("filled") } } }
"#));
    for source in [
        "export component App() {\nslot item\nrow { slot item }\n}\n",
        "export component App(flag: Bool) { if flag { slot name(item: 1) } else { slot name(item: false) } }\n",
        "export component App(flag: Bool) { if flag { slot name(anchor: true) } else { slot name } }\n",
    ] {
        contains(&app(source), "E410");
    }
}

#[test]
fn fills_reject_unknown_duplicate_or_mismatched_arguments() {
    let prefix = "component Panel() { row { slot labels(item: 1) } }\n";
    for fill in [
        "fill title { text(\"ignored\") }",
        "fill labels(typo: _) { text(\"ignored\") }",
        "fill labels(_, _) { text(\"ignored\") }",
        "fill labels(item: _) {}; fill labels(item: _) {}",
    ] {
        contains(
            &app(&format!(
                "{prefix}export component App() {{ Panel() {{ {fill} }} }}\n"
            )),
            "E410",
        );
    }
}

#[test]
fn anchored_slots_count_effective_roots_and_distinguish_omission_from_empty() {
    let prefix = "component Pair() { row; row }\ncomponent Panel() { row { slot(anchor: true) { text(\"fallback\") } } }\n";
    for fill in [
        "Panel() {}",
        "Panel() { text(\"one\"); text(\"two\") }",
        "Panel() { Pair() }",
        "Panel() { row(display: .contents) { row; row } }",
        "Panel() { if flag { row } }",
        "Panel() { for id in [1] key id { row } }",
        "Panel() { row @portal(to: &root) }",
    ] {
        contains(
            &app(&format!(
                "{prefix}export component App(flag: Bool) {{ row &root @portal_host(space: .local, clip: .panel, modal: .local) {{ {fill} }} }}\n"
            )),
            "E410",
        );
    }
    contains(
        &app(
            "component Panel() { row { slot(anchor: true) } }\nexport component App() { Panel() }\n",
        ),
        "E410",
    );
    clean(&app(&format!(
        "{prefix}export component App(flag: Bool) {{ row {{\nPanel()\nPanel() {{ if flag {{ row }} else {{ col }} }}\n}} }}\n"
    )));
}

#[test]
fn relay_propagates_exact_cardinality_and_repeated_fill_handle_scope() {
    let relay = r#"
component Repeater() {
    row {
        for item in [1, 2] key item { slot item(anchor: true) }
    }
}
component Relay() { Repeater() { fill item(relay: true) { slot } } }
"#;
    contains(
        &app(&format!(
            "{relay}export component App() {{ Relay() {{ row; row }} }}\n"
        )),
        "E410",
    );
    contains(
        &app(&format!(
            "{relay}export component App() {{ row @focus(down: &projected) {{ Relay() {{ row &projected }} }} }}\n"
        )),
        "E_LOOP_SCOPED_HANDLE",
    );
    clean(&app(&format!(
        "{relay}export component App() {{ Relay() {{ row &with_focus @focus(down: &local) {{ row &local }} }} }}\n"
    )));
}

#[test]
fn part_forwarding_inherits_a_capability_set_and_cannot_expand_it() {
    let child = "component Child() { row as export part surface: Skin<Paint, Typography> }\n";
    let inherited = app(&format!(
        "{child}export component App() {{ Child() {{ export part front = surface }} }}\n"
    ));
    clean(&inherited);
    assert_eq!(
        inherited.abi_snapshot.as_ref().and_then(|abi| abi
            .export_parts
            .get(&("App".to_owned(), "front".to_owned()))),
        Some(&0x0A)
    );
    for body in [
        "Child() as export part front = surface: Skin<Paint, Layout>",
        "row as export part front = surface",
        "Child() as export part front = hidden",
        "Child() { override part surface { border: { width: 1dp } } }",
        "Child() { override part surface { when container.w > 1dp { bg: #fff } } }",
    ] {
        contains(
            &app(&format!("{child}export component App() {{ {body} }}\n")),
            "E412",
        );
    }
    clean(&app(&format!(
        "{child}export component App() {{ Child() {{ override part surface {{ border: {{ color: #fff }} }} }} }}\n"
    )));
}

#[test]
fn caller_root_styles_and_slot_parts_require_an_explicit_grant() {
    let ungranted = "component Child() { row }\n";
    for node in [
        "Child(w: 120dp)",
        "Child() as export part surface: Skin<Paint>",
        "Child() { when .hover { bg: #fff } }",
        "Child() @material(.surface)",
    ] {
        contains(
            &app(&format!("{ungranted}export component App() {{ {node} }}\n")),
            "E412",
        );
    }
    contains(
        &app(&format!(
            "{ungranted}component Holder() {{ row {{ slot(part: content) }} }}\nexport component App() {{ Holder() {{ Child() }} }}\n"
        )),
        "E412",
    );
    clean(&app(
        "component Child(...root: Props<Paint>) { row(...root) }\nexport component App() { Child(bg: #fff) }\n",
    ));
    contains(
        &app(
            "component Child(...root: Props<Paint>) { row(...root) }\nexport component App() { Child(w: 120dp) }\n",
        ),
        "E412",
    );
}

#[test]
fn ancestor_skin_overlap_and_export_part_consistency_are_independent() {
    let prefix = "skin Base { part label { color: #fff } }\nskin Derived { ...Base }\n";
    contains(
        &app(&format!(
            "{prefix}export component App() {{ row(skin: Base) {{ row(skin: Derived) {{ text(\"x\") as part label }} }} }}\n"
        )),
        "E416",
    );
    clean(&app(&format!(
        "{prefix}export component App() {{ row(skin: [Base, Derived]) {{ row {{ text(\"x\") as part label }} }} }}\n"
    )));
    contains(
        &app(
            "export component App(flag: Bool) { if flag { row as export part label: Skin<Paint> } else { col as export part label: Skin<Typography> } }\n",
        ),
        "E417",
    );
    clean(&app(
        "export component App(flag: Bool) { if flag { row as export part label: Skin<Paint, Motion> } else { col as export part label: Skin<Motion, Paint> } }\n",
    ));
}

#[test]
fn skin_variant_and_pseudo_state_lut_budgets_are_enforced() {
    let parameters = (0..6)
        .map(|index| format!("flag{index}: Bool = false"))
        .collect::<Vec<_>>()
        .join(", ");
    let source = |parameters: &str, condition: &str| {
        format!("skin Bounded({parameters}) {{ when {condition} {{ opacity: 0.9 }} }}\n")
    };
    let at_limit = app(&source(&parameters, ".hover && .pressed && .invalid"));
    clean(&at_limit);
    assert!(at_limit.fretb.is_some());

    let too_many_variants = app(&source(
        &format!("{parameters}, extra: Bool = false"),
        ".hover",
    ));
    let too_many_states = app(&source(
        &parameters,
        ".hover && .pressed && .invalid && .rtl",
    ));
    assert!(
        too_many_states.diagnostics.iter().any(|diagnostic| {
            diagnostic.code == "E416"
                && [
                    "1024",
                    "512 entries",
                    "flag0",
                    "flag5",
                    ".hover",
                    ".pressed",
                    ".invalid",
                    ".rtl",
                ]
                .iter()
                .all(|axis| diagnostic.message.contains(axis))
        }),
        "{:#?}",
        too_many_states.diagnostics
    );
    let too_many_combinations = app(&format!(
        "{}skin Extra(flag: Bool = false) {{}}\nexport component App() {{ row(skin: [Bounded, Extra]) }}\n",
        source(&parameters, ".hover"),
    ));
    for (output, message) in [
        (too_many_variants, "64 variants"),
        (too_many_states, "512 entries"),
        (too_many_combinations, "64 variants"),
    ] {
        contains(&output, "E416");
        assert!(output.fretb.is_none());
        assert!(
            output
                .diagnostics
                .iter()
                .any(|diagnostic| diagnostic.message.contains(message))
        );
    }
}

#[test]
fn skin_arguments_validate_presence_type_and_discrete_source() {
    let declarations = r#"
enum Tone { Calm, Loud }
skin Base(tone: Tone, selected: Bool = false) { when selected { opacity: 0.8 } }
"#;
    let derived = app(&format!(
        "{declarations}skin Derived(tone: Tone = .Calm) {{ ...Base(selected: true, tone: tone) }}\nexport component App() {{ row(skin: Derived()) }}"
    ));
    clean(&derived);
    assert!(derived.fretb.is_some());
    for argument in [
        "Base",
        "Base(typo: .Calm)",
        "Base(tone: .Calm, tone: .Loud)",
        "42u64",
    ] {
        let output = app(&format!(
            "{declarations}export component App() {{ row(skin: {argument}) }}"
        ));
        contains(&output, "E416");
    }
    contains(
        &app(&format!(
            "{declarations}tokens Palette as palette {{ tone: Tone = .Calm }}\nskin Derived {{ ...Base(tone: $palette.tone) }}"
        )),
        "E416",
    );
}

fn patch(host: &str, source: &str) -> CompileOutput {
    let mut fs = app_fs(host, "[exports]\n'.' = 'src/main.fret'\n");
    fs.insert_text("fret.toml", "[workspace]\nmembers = ['app', 'patch']\n");
    fs.insert_text("patch/fret.toml", "[package]\nname = 'patch'\nversion = '1.0.0'\nrole = 'mod'\nentry = 'src/main.fret'\n[mod]\ntarget = 'app'\ntarget_version = '>=1.0, <2.0'\n");
    module(&mut fs, "patch/src/main.fret", source);
    compile_package(&fs, "patch", None, &CompileOptions::default())
}

const HOST: &str = "export component Host() { row as export part card: Skin<Paint, Motion> { row as part private } }\n";

#[test]
fn mod_override_buckets_preserve_boolean_guard_semantics() {
    use fret_compiler::blake3_128_domain;
    use fret_loader::{
        MountProfile, SafeBytes, SectionKind, verify_flat_expr_dag_directory, verify_fretb_envelope,
    };

    let output = patch(
        HOST,
        r##"
@mod override Host {
    part card {
        when .hover && !(.disabled) { opacity: 0.9 }
        when .hover || .invalid { bg: #fff }
    }
}
"##,
    );
    clean(&output);
    let bytes = output.fretb.as_deref().unwrap();
    let (header, directory) = verify_fretb_envelope(
        bytes,
        None,
        &MountProfile::default(),
        blake3_128_domain,
        |_, _| false,
    )
    .unwrap();
    let section = |kind| {
        directory
            .iter()
            .flatten()
            .find(|s| s.kind == kind)
            .unwrap()
            .slice(bytes)
            .unwrap()
    };
    let (dag_count, _) =
        verify_flat_expr_dag_directory(section(SectionKind::FlatExprDag), header.role).unwrap();
    let overrides = SafeBytes(section(SectionKind::ModOverrides));
    assert_eq!(overrides.u32_le(0), Some(1));
    assert_eq!(overrides.u32_le(36), Some(2));
    assert_eq!(
        (overrides.u16_le(48), overrides.u16_le(50)),
        (Some(1), Some(1 << 4))
    );
    assert_eq!(
        (overrides.u16_le(56), overrides.u16_le(58)),
        (Some(0), Some(0))
    );
    let guards = [overrides.u32_le(52).unwrap(), overrides.u32_le(60).unwrap()];
    assert_ne!(guards[0], guards[1]);
    assert!(guards.iter().all(|&dag| (dag as usize) < dag_count));

    for source in [
        "tokens Flags as flags { active: Bool = true }\n@mod override Host { part card { when $flags.active { opacity: 0.9 } } }",
        "@mod override Host { part card { opacity: 0.9 } }\n@mod override Host { part card { opacity: 0.8 } }",
    ] {
        contains(&patch(HOST, source), "E412");
    }
}

#[test]
fn mod_checks_resolved_app_parts_and_required_capability_bits() {
    clean(&patch(
        HOST,
        "@mod override Host { part card { border: { color: #fff } } }\n",
    ));
    contains(
        &patch(HOST, "@mod override Host { part private { bg: #fff } }\n"),
        "E412",
    );
    contains(
        &patch(HOST, "@mod override Host { part card { color: #fff } }\n"),
        "E412",
    );
    contains(
        &patch(
            HOST,
            "@mod override Host { part card { border: { width: 2dp } } }\n",
        ),
        "E412",
    );
}

#[test]
fn skins_and_mods_reject_forbidden_directives_and_keyframe_emit() {
    contains(
        &app("skin Invalid { @focus(request: 1) }\nexport component App() { row }\n"),
        "E505",
    );
    contains(
        &app(r#"
action tick()
keyframes flash { from { emit tick() } }
skin Invalid { @animation(frames: flash, duration: 10ms, track: "flash") }
export component App() { row }
"#),
        "E504",
    );
    contains(
        &patch(
            HOST,
            "keyframes flash { from { emit write_intent(unbound, 1) } }\n",
        ),
        "E504",
    );
    contains(
        &patch(
            HOST,
            "@mod override Host { part card { @focus(request: 1) } }\n",
        ),
        "E505",
    );
}

#[test]
fn mod_motion_uses_loader_limits_and_counts_distinct_concurrent_tracks() {
    let prefix =
        "const half_second: Duration = 0.25s * 2\nkeyframes flash { to { opacity: 1.0 } }\n";
    let animation = |args: &str| {
        format!(
            "{prefix}@mod override Host {{ part card {{ @animation(frames: flash, track: \"entry\", {args}) }} }}\n"
        )
    };
    clean(&patch(
        HOST,
        &animation("duration: half_second, phase: .exit"),
    ));
    clean(&patch(HOST, &animation("duration: 0ms, iterations: 1")));
    for args in [
        "duration: half_second, delay: 1ms, phase: .exit",
        "duration: 1001ms, iterations: 2",
        "duration: 0ms, iterations: 2",
        "duration: 1ms, iterations: 17",
        "duration: 1ms, iterations: .infinite",
        "duration: 1ms, reduced_motion: .keep",
        "duration: 1ms, delay: -1ms",
    ] {
        contains(&patch(HOST, &animation(args)), "E613");
    }
    let tracks = (0..5)
        .map(|track| format!("@animation(frames: flash, duration: 50ms, track: \"{track}\")\n"))
        .collect::<Vec<_>>();
    let all = tracks.concat();
    contains(
        &patch(
            HOST,
            &format!("{prefix}@mod override Host {{ part card {{\n{all}}} }}\n"),
        ),
        "E613",
    );
    let exclusive = format!(
        "when .hover {{\n{}}}\nwhen !.hover {{\n{}}}\n",
        tracks[..3].concat(),
        tracks[3..].concat()
    );
    clean(&patch(
        HOST,
        &format!("{prefix}@mod override Host {{ part card {{\n{exclusive}}} }}\n"),
    ));
}

#[test]
fn grid_track_list_hints_stay_scoped_to_grid_and_style_rules() {
    clean(&app(r#"enum Density { Compact, Regular, Wide }

struct TableMeta {
    id: Int
}

component GridFrame(...root: Props<Layout>) {
    grid(...root) {
        slot
    }
}

component OuterGrid(...root: Props<Layout>) {
    GridFrame(...root) {
        slot
    }
}

component CountsDisplay(cols: List<Int>) {
    text(f"{len(cols)}")
}

export component ScopedGridHints(
    wide: Bool = true,
    compact: Bool = false,
    density: Density = .Regular,
    meta: TableMeta,
    adapter: VirtualAdapter<Int>,
) {
    let edited = ({ ...meta, cols: [1, 2], rows: [3, 4] })
    col(w: 320dp, h: 240dp) {
        CountsDisplay(cols: [1, 2, 3])
        OuterGrid(cols: [120dp, 1fr], rows: ([40dp, .fit])) {
            text(f"{len(edited.cols)}")
        }
        grid(cols: compact ? [80dp, 1fr] : wide ? [140dp, 1fr] : [1fr]) {
            when wide {
                cols: [100dp, 1fr]
            }
            text("nested ternary")
        }
        grid(cols: match density {
            .Compact => [80dp, 1fr],
            .Regular => [120dp, 1fr],
            .Wide => [160dp, 1fr],
        }) {
            text("match arms")
        }
        scroll_view(w: 200dp, h: 120dp, axis: .both) {
            for cell, (r, c) in @virtual(adapter, row_extent: 24dp, col_extent: 48dp, rows: 8, cols: 4) {
                text(f"{cell.value}:{r}:{c}:{cell.row_key}:{cell.col_key}:{cell.region}")
            }
        }
    }
}
"#));

    contains(
        &app(r#"export component BadGrid(counts: List<Int>) {
    grid(cols: counts) {
        text("bad")
    }
}
"#),
        "E205",
    );

    contains(
        &app(r#"export component BadGridRecord() {
    grid(cols: { a: 1 }) {
        text("bad")
    }
}
"#),
        "E205",
    );

    contains(
        &app(
            r#"export component BadVirtual(adapter: VirtualAdapter<Int>) {
    scroll_view(w: 200dp, h: 120dp, axis: .both) {
        for cell, _idx in @virtual(adapter, row_extent: 24dp, col_extent: 48dp, rows: []) {
            text(f"{cell}")
        }
    }
}
"#,
        ),
        "E205",
    );

    contains(
        &app(
            r#"export component BadVirtualRecord(adapter: VirtualAdapter<Int>) {
    scroll_view(w: 200dp, h: 120dp, axis: .both) {
        for cell, _idx in @virtual(adapter, row_extent: 24dp, col_extent: 48dp, rows: { a: 1 }) {
            text(f"{cell}")
        }
    }
}
"#,
        ),
        "E205",
    );
}

#[test]
fn virtual_extents_must_fold_to_length_constants() {
    for options in [
        "extent: step",
        "row_extent: step, col_extent: 40dp",
        "row_extent: 20dp, col_extent: step",
    ] {
        let axis = if options.starts_with("extent") {
            "y"
        } else {
            "both"
        };
        let source = format!(
            r#"export component App(adapter: VirtualAdapter<Int>, step: Length = 20dp) {{
    scroll_view(w: 120dp, h: 80dp, axis: .{axis}) {{
        for item in @virtual(adapter, {options}) {{
            frame(w: 16dp, h: 16dp)
        }}
    }}
}}"#
        );
        contains(&app(&source), "E205");
        clean(&app(&source.replace("extent: step", "extent: 8dp + 12dp")));
    }
}

#[test]
fn struct_literal_fields_do_not_trigger_style_property_validators() {
    clean(&app(r#"struct SwatchSpec {
    color: Color,
    display: Color,
    role: String,
    cursor: String,
}

export component App() {
    let swatch: SwatchSpec = {
        color: #80ACDE,
        display: #80ACDE,
        role: "accent",
        cursor: "pointer",
    }
    text(f"{swatch.role}:{swatch.cursor}", color: swatch.display)
}
"#));
}

#[test]
fn portal_targets_are_checked_even_when_their_branches_are_absent() {
    for body in [
        "frame &target; frame @anchor_to(&target)",
        "frame @portal(to: &missing)",
        "if active { frame &target } frame @portal(to: &target)",
        "if active { stack &target @portal_host(space: .local, clip: .panel, modal: .local) @portal(to: &target) }",
    ] {
        let output = app(&format!(
            "export component Main(active: Bool = false) {{ {body} }}"
        ));
        contains(&output, "E310");
    }
    clean(&app(r#"
export component Main(active: Bool = false) {
    if active { stack &target @portal_host(space: .local, clip: .panel, modal: .local) }
    frame @portal(to: &target)
}
"#));
}

#[test]
fn portal_targets_reject_plain_component_roots() {
    for target in ["Plain", "Wrapper"] {
        let output = app(&format!(
            r#"
component Plain() {{ stack }}
component Wrapper() {{ Plain() }}
export component Main() {{
    {target} &panel()
    frame @portal(to: &panel)
}}
"#
        ));
        contains(&output, "E310");
        assert!(output.fretb.is_none(), "{target}");
    }
}

#[test]
fn portal_targets_accept_wrapped_hosts_across_modules_and_branches() {
    let mut fs = app_fs(
        r#"
import { Wrapper as WrappedHost } from "./hosts.fret"
component Host() { stack }
export component Main(active: Bool = false) {
    WrappedHost &mounted()
    if active { WrappedHost &parked() }
    frame @portal(to: &mounted)
    frame @portal(to: &parked)
}
"#,
        "",
    );
    module(
        &mut fs,
        "app/src/hosts.fret",
        r#"
component Host() {
    stack &surface {
        @portal_host(space: .local, clip: .panel, modal: .local)
    }
}
export component Wrapper() { Host() }
"#,
    );
    let output = compile_package(&fs, "app", None, &CompileOptions::default());
    clean(&output);
    assert!(output.fretb.is_some());
}

#[test]
fn portal_targets_accept_host_directives_on_forwarding_calls() {
    clean(&app(r#"
component Plain() { stack }
component Wrapper() {
    Plain &surface() @portal_host(space: .local, clip: .panel, modal: .local)
}
export component Main(active: Bool = false) {
    if active {
        Plain &direct() @portal_host(space: .local, clip: .panel, modal: .local)
        Wrapper &forwarded()
    }
    frame @portal(to: &direct)
    frame @portal(to: &forwarded)
}
"#));
}

#[test]
fn portal_targets_defer_ambiguous_roots_and_slot_handles() {
    clean(&app(r#"
component Plain() { stack }
component Conditional(active: Bool) {
    if active { stack &surface @portal_host(space: .local, clip: .panel, modal: .local) }
    else { Plain() }
}
export component Main(active: Bool = false) {
    Conditional &branch(active: !active)
    if active { Plain &projected() }
    else {
        col {
            slot panel(handle: &projected) {
                stack &surface @portal_host(space: .local, clip: .panel, modal: .local)
            }
        }
    }
    frame @portal(to: &branch)
    frame @portal(to: &projected)
}
"#));
}

#[test]
fn forward_referenced_global_state_resolves_across_component_declarations() {
    let output = app(r#"
export component App() {
    col {
        text(f"count: {global_count}")
        frame {
            on click => { set global_count = global_count + 1 }
        }
    }
}

state global_count: Int = 3
"#);
    clean(&output);
    assert!(output.fretb.is_some());
}
