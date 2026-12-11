use fret_compiler::{CompileOptions, CompileOutput, MemoryPackageFs, Severity, compile_package};

fn check(source: &str, lints: &str) -> CompileOutput {
    let mut fs = MemoryPackageFs::new();
    fs.insert_text(
        "ui/fret.toml",
        format!(
            r#"
[package]
name = 'ui'
version = '1.0.0'
role = 'app'
entry = 'src/main.fret'
[i18n]
canonical = 'locales/en-US.ftl'
locales = ['en-US', 'az-Arab']
[lints]
{lints}
"#
        ),
    );
    fs.insert_text("ui/locales/en-US.ftl", "");
    fs.insert_text("ui/locales/az-Arab.ftl", "");
    let source = format!("@fret(1)\n{source}");
    let parsed = fret_syntax::parse(&source);
    assert!(parsed.is_ok(), "{:#?}", parsed.diagnostics());
    fs.insert_text("ui/src/main.fret", &source);
    compile_package(&fs, "ui", None, &CompileOptions::default())
}

fn lint(output: &CompileOutput, rule: &str) -> Option<Severity> {
    output
        .diagnostics
        .iter()
        .find(|diagnostic| diagnostic.code == rule)
        .map(|diagnostic| {
            assert_eq!(diagnostic.path, "ui/src/main.fret");
            assert!(diagnostic.span.is_some());
            diagnostic.severity
        })
}

const THEME: &str = r#"
tokens Palette as palette { space: Length = 8dp; paint: Color = #fff }
theme large for Palette { space = 16dp }
export component App(large_type: Bool) {
    col(w: 1fr, h: 1fr) @theme(apply: large_type ? large : Palette) {
        for item in [1, 2] key item { row(w: $palette.space) }
    }
}
"#;

const GRADIENT: &str = r#"
export component App(active: Bool) {
    col {
        for item in [1, 2] key item {
            row(bg: linear_gradient(0deg, [(active ? #fff : #000, 0%), (#fff, 100%)]))
        }
    }
}
"#;

const MOTION: &str = r#"
keyframes fade { to { opacity: 0.0 } }
export component App() {
    row @animation(frames: fade, duration: 0.4s, delay: 101ms, phase: .exit, track: "fade")
}
"#;

#[test]
fn every_layout_perf_and_a11y_lint_uses_manifest_levels() {
    for (group, code, source) in [
        (
            "layout",
            "empty_stretch_in_fit",
            "export component App() { col(w: .fit) { row(w: 1fr) } }\n",
        ),
        (
            "layout",
            "truncate_with_inline_margin",
            "export component App() { col { text(\"label\", truncate: true, margin_start: 4dp) } }\n",
        ),
        (
            "layout",
            "unbounded_scroll_viewport",
            "export component App() { col(h: .fit) { scroll_view { row } } }\n",
        ),
        (
            "layout",
            "aspect_ratio_overconstrained",
            "export component App() { row(size: 100dp, aspect_ratio: 2.0) }\n",
        ),
        (
            "layout",
            "split_scope_unbounded_lead",
            "export component App() { col(w: 1fr, split_scope: { ratio: 0.5, min: 48dp }) }\n",
        ),
        (
            "layout",
            "physical_edge_in_rtl_project",
            "export component App() { row(pad_left: 8dp) }\n",
        ),
        ("perf", "theme_geom_invalidation_hotspot", THEME),
        ("perf", "exit_snapshot_long_duration", MOTION),
        ("perf", "hot_list_dynamic_gradient", GRADIENT),
        (
            "a11y",
            "redundant_accessible_role",
            "export component App() { row(role: .button) { row(role: .button) } }\n",
        ),
        (
            "a11y",
            "small_coarse_touch_target",
            "export component App() { row(role: .button, size: 32dp) }\n",
        ),
        (
            "layout",
            "misplaced_controller_config",
            "export component Charge() wraps headless::HoldButton { out hold_duration: Duration = 700ms\n row }\n",
        ),
        (
            "layout",
            "incompatible_controller_topology",
            "export component Split() wraps headless::SplitPane { flow { box; box } }\n",
        ),
        (
            "a11y",
            "invalid_a11y_relation_ref",
            "export component App() { row(labelled_by: \"#field_label\") }\n",
        ),
        (
            "a11y",
            "overlay_dismiss_deadlock",
            "export component App(open: Bool) { stack &host @portal_host(space: .surface, clip: .surface, modal: .surface) { box(open: open) @portal(to: &host) { text(\"Locked\") } } }\n",
        ),
    ] {
        let warn = check(source, &format!("{code} = 'warn'"));
        assert_eq!(
            lint(&warn, code),
            Some(Severity::Warning),
            "{code}: {:#?}",
            warn.diagnostics
        );
        assert_eq!(
            lint(&check(source, &format!("{code} = 'allow'")), code),
            None,
            "{code}"
        );
        assert_eq!(
            lint(&check(source, &format!("{code} = 'deny'")), code),
            Some(Severity::Error),
            "{code}"
        );
        let forbid = check(source, &format!("{group} = 'forbid'\n{code} = 'allow'"));
        assert_eq!(
            lint(&forbid, code),
            Some(Severity::Error),
            "{code}: {:#?}",
            forbid.diagnostics
        );
    }
}

#[test]
fn layout_lints_allow_sibling_support_bounds_and_ltr_islands() {
    for (rule, source) in [
        (
            "empty_stretch_in_fit",
            "export component App() { col(w: .fit) { row(w: 120dp); row(w: 1fr) } }\n",
        ),
        (
            "empty_stretch_in_fit",
            "export component App() { col(w: .fit) { row(w: clamp(16dp, 1fr, .unbounded)) } }\n",
        ),
        (
            "truncate_with_inline_margin",
            "export component App() { row { text(\"label\", truncate: true, margin_x: 8dp) } }\n",
        ),
        (
            "truncate_with_inline_margin",
            "export component App() { col { text(\"label\", truncate: true, margin_start: 0dp) } }\n",
        ),
        (
            "unbounded_scroll_viewport",
            "export component App() { col(h: .fit) { scroll_view(h: clamp(0dp, .fit, 200dp)) { row } } }\n",
        ),
        (
            "aspect_ratio_overconstrained",
            "export component App() { row(w: 100dp, aspect_ratio: 2.0) }\n",
        ),
        (
            "split_scope_unbounded_lead",
            "export component App() { col(w: 1fr, split_scope: { ratio: 0.5, min: 48dp, max: 128dp }) }\n",
        ),
        (
            "physical_edge_in_rtl_project",
            "export component App() { row { row(pad_start: 8dp); row(direction: .ltr, pad_left: 8dp) } }\n",
        ),
    ] {
        assert_eq!(
            lint(&check(source, "layout = 'warn'"), rule),
            None,
            "{rule}"
        );
    }
}

#[test]
fn static_gradient_stops_paint_only_themes_and_exact_exit_limit_are_quiet() {
    let paint = THEME.replace("w: $palette.space", "bg: $palette.paint");
    assert_eq!(
        lint(&check(&paint, ""), "theme_geom_invalidation_hotspot"),
        None
    );
    let constant = GRADIENT.replace("active ? #fff : #000", "#000");
    assert_eq!(
        lint(&check(&constant, ""), "hot_list_dynamic_gradient"),
        None
    );
    let boundary = MOTION.replace("101ms", "100ms");
    assert_eq!(
        lint(&check(&boundary, ""), "exit_snapshot_long_duration"),
        None
    );
}

#[test]
fn a11y_lints_respect_roles_hit_testing_and_the_44_dp_boundary() {
    let source = r#"
export component App() {
    row(role: .button, size: 44dp) {
        row(role: .checkbox, size: 44dp)
        row(size: 24dp, hit: .none) { on press => emit clicked() }
    }
}
action clicked()
"#;
    let output = check(source, "a11y = 'warn'");
    assert_eq!(lint(&output, "redundant_accessible_role"), None);
    assert_eq!(lint(&output, "small_coarse_touch_target"), None);
}

#[test]
fn new_authoring_lints_catch_real_traps_and_stay_quiet_on_valid_patterns() {
    // 1. misplaced_controller_config catches stale alias & config out ports, allows root config.
    let bad_alias = check(
        "export component Charge() wraps headless::HoldButton { out cancel_distance: Length = 9px\n row }\n",
        "",
    );
    assert_eq!(
        lint(&bad_alias, "misplaced_controller_config"),
        Some(Severity::Warning)
    );
    let good_charge = check(
        "export component Charge() wraps headless::HoldButton { row(hold_duration: 700ms, cancel_threshold: 9px) }\n",
        "",
    );
    assert_eq!(lint(&good_charge, "misplaced_controller_config"), None);

    // 2. incompatible_controller_topology catches wrapping flow, allows flow(wrap: false) and row.
    let good_split_flow = check(
        "export component Split() wraps headless::SplitPane { flow(wrap: false) { box; box } }\n",
        "",
    );
    assert_eq!(
        lint(&good_split_flow, "incompatible_controller_topology"),
        None
    );

    // 3. invalid_a11y_relation_ref catches string branch, stays quiet on scoped &handle even when condition compares a string.
    let bad_ternary = check(
        "export component App(label: String) { col { text &lbl(label); row(labelled_by: label == \"\" ? null : \"#lbl\") } }\n",
        "",
    );
    assert_eq!(
        lint(&bad_ternary, "invalid_a11y_relation_ref"),
        Some(Severity::Warning)
    );
    let good_handle = check(
        "export component App(label: String) { col { text &lbl(label); row(labelled_by: label == \"\" ? null : &lbl) } }\n",
        "",
    );
    assert_eq!(lint(&good_handle, "invalid_a11y_relation_ref"), None);

    // 4. overlay_dismiss_deadlock catches duplicate simultaneous close parts, allows mutually exclusive branches and close actions.
    let dup_close = check(
        "export component Sheet() wraps headless::Dialog { col { button as part close; button as part close } }\n",
        "",
    );
    assert_eq!(
        lint(&dup_close, "overlay_dismiss_deadlock"),
        Some(Severity::Warning)
    );
    let branch_close = check(
        "export component Sheet(alt: Bool) wraps headless::Dialog { col { if alt { button as part close } else { button as part close } } }\n",
        "",
    );
    assert_eq!(lint(&branch_close, "overlay_dismiss_deadlock"), None);
    let good_portal = check(
        "export component App(open: Bool) { stack &host @portal_host(space: .surface, clip: .surface, modal: .surface) { box(open: open) @portal(to: &host) { button { on press => emit close_it() } } } }\naction close_it()\n",
        "",
    );
    assert_eq!(lint(&good_portal, "overlay_dismiss_deadlock"), None);

    // 5. Strengthened empty_stretch_in_fit catches spacer(1fr) in .fit or unstretched auto row, stays quiet with w: .fill or skin w: .fill.
    let bad_toolbar = check(
        "export component App() { col(w: 1fr) { row { text(\"Menu\"); spacer(1fr); text(\"Cmd\") } } }\n",
        "",
    );
    assert_eq!(
        lint(&bad_toolbar, "empty_stretch_in_fit"),
        Some(Severity::Warning)
    );
    let good_toolbar = check(
        "skin Bar { w: .fill }\nexport component App() { col(w: 1fr) { row(skin: Bar) { text(\"Menu\"); spacer(1fr); text(\"Cmd\") } } }\n",
        "",
    );
    assert_eq!(lint(&good_toolbar, "empty_stretch_in_fit"), None);
    let good_stretched_col = check(
        "export component App() { col(w: 1fr, align_x: .stretch) { row { text(\"Menu\"); spacer(1fr); text(\"Cmd\") } } }\n",
        "",
    );
    assert_eq!(lint(&good_stretched_col, "empty_stretch_in_fit"), None);
}

#[test]
fn closed_builtin_dot_enums_reject_invalid_cases_and_suggest_typos() {
    let bad_between = check(
        "export component App() { row(w: .fill, align_x: .between) }\n",
        "",
    );
    assert!(
        bad_between
            .diagnostics
            .iter()
            .any(|d| d.code == "E205" && d.message.contains(".space_between")),
        "{:#?}",
        bad_between.diagnostics
    );
    for source in [
        "export component App() { row(blend_mode: .invented) }\n",
        "export component App() { text(\"x\", font_style: .oblique) }\n",
        "export component App() { text(\"x\", font_numeric: .random) }\n",
        "export component App() { row(role: .rowgroup) }\n",
        "export component App() { row(w: 100dp) @container(axis: .diagonal) }\n",
        "keyframes f { to { opacity: 0.0 } }\nexport component App() { row @animation(frames: f, duration: 100ms, direction: .sideways, track: \"f\") }\n",
    ] {
        let out = check(source, "");
        assert!(
            out.diagnostics
                .iter()
                .any(|d| d.code == "E205" && d.severity == Severity::Error),
            "expected E205 for:\n{source}\ngot: {:#?}",
            out.diagnostics
        );
    }
    let valid = check(
        r#"
keyframes f { to { opacity: 0.0 } }
export component App() {
    row(w: 100dp, align_x: .space_between, role: .column_header, cursor: .col_resize, blend_mode: .dst_in)
        @container(axis: .inline)
        @animation(frames: f, duration: 100ms, direction: .alternate, track: "f")
    {
        text("ok", font_style: .italic, font_numeric: .tabular, visible_chars_mode: .after_shaping)
    }
}
"#,
        "",
    );
    assert!(
        valid
            .diagnostics
            .iter()
            .all(|d| d.severity != Severity::Error),
        "{:#?}",
        valid.diagnostics
    );
}
