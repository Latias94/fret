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
