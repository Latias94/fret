mod support;

use fret_compiler::semver_check::{AbiSnapshot, HostSlotPresence, diff_app_abi};
use fret_compiler::{
    CompilerDiagnostic, MemoryPackageFs, ResolvedLintConfig, Severity, blake3_64, parse_manifest,
};
use fret_loader::{
    BundleRole, ENTRY_PORT_FLAG_INOUT, ENTRY_PORT_FLAG_REQUIRED, EntryPortKind,
    SLOT_TYPE_TAG_DISCRETE_ENUM, SectionKind, verify_host_bus_bindings,
};
use support::{Bundle, compile};

const ROOT: &str = "dashboard";
const MANIFEST_PATH: &str = "dashboard/fret.toml";
const MANIFEST: &str = r#"
[package]
name = "dashboard"
version = "1.4.0"
role = "app"
entry = "src/dashboard.fret"

[exports]
"." = "src/dashboard.fret"
"#;

const SOURCE: &str = r#"@fret(1)
export enum Tone { Calm, Urgent }

export tokens DashboardTokens {
    ink: Color = #e2ecff
    tone: Tone = .Calm
}

skin PanelSkin {
    bg: $DashboardTokens.ink
}

extern readonly counter: Int = "dashboard.counter"
action submit(sequence: Int) = "dashboard.submit"

export component Dashboard(inout! selection: Int) {
    event changed(value: Int)
    out current: Int = selection
    state caption: String = "Status"

    frame &panel(pad: 8dp, skin: PanelSkin) as export part panel: Skin<Paint, Typography> {
        text(caption)
    }
}
"#;

const PANEL: &str = "as export part panel: Skin<Paint, Typography>";
const INK: &str = "DashboardTokens.ink";
const TONE: &str = "DashboardTokens.tone";

#[derive(Debug)]
struct CompiledApp {
    snapshot: AbiSnapshot,
    host_bus: Vec<u8>,
}

#[track_caller]
fn compile_app(source: &str) -> CompiledApp {
    let mut fs = MemoryPackageFs::new();
    fs.insert_text(MANIFEST_PATH, MANIFEST);
    fs.insert_text("dashboard/src/dashboard.fret", source);
    let output = compile(&fs, ROOT, None);
    let snapshot = output.abi_snapshot.expect("App ABI snapshot");
    let bundle = Bundle::verify(
        output.fretb.as_deref().expect("App .fretb"),
        BundleRole::App,
        Some(snapshot.host_schema_hash),
    );
    assert_eq!(snapshot.presentation_hash, bundle.header.presentation_hash);
    bundle.host_bus();
    CompiledApp {
        snapshot,
        host_bus: bundle
            .require_section(SectionKind::HostBusBindings)
            .to_vec(),
    }
}

#[track_caller]
fn edit(from: &str, to: &str) -> String {
    assert_eq!(SOURCE.matches(from).count(), 1, "fixture edit of {from:?}");
    SOURCE.replacen(from, to, 1)
}

fn diff(old: &CompiledApp, new: &CompiledApp) -> Vec<CompilerDiagnostic> {
    diff_app_abi(
        &old.snapshot,
        &new.snapshot,
        &ResolvedLintConfig::default(),
        MANIFEST_PATH,
    )
}

#[track_caller]
fn assert_diagnostic(
    old: &CompiledApp,
    new: &CompiledApp,
    rule: &str,
    severity: Severity,
    impact: &str,
) {
    let diagnostics = diff(old, new);
    let [diagnostic] = diagnostics.as_slice() else {
        panic!("expected only {rule}, got {diagnostics:#?}");
    };
    assert_eq!(diagnostic.code, rule, "{diagnostic}");
    assert_eq!(diagnostic.severity, severity, "{diagnostic}");
    assert_eq!(diagnostic.path, MANIFEST_PATH);
    assert!(diagnostic.message.contains(impact), "{diagnostic}");
}

#[test]
fn presentation_changes_preserve_the_host_schema() {
    let old = compile_app(SOURCE);
    for (from, to) in [
        ("pad: 8dp", "pad: 12dp"),
        ("bg: $DashboardTokens.ink", "bg: #1a253d"),
        ("#e2ecff", "#afbea6"),
        ("= .Calm", "= .Urgent"),
        (
            "state caption: String = \"Status\"",
            "state caption: String = \"Ready\"",
        ),
    ] {
        let new = compile_app(&edit(from, to));
        assert_ne!(
            old.snapshot.presentation_hash, new.snapshot.presentation_hash,
            "{from}"
        );
        assert_eq!(
            old.snapshot.host_schema_hash, new.snapshot.host_schema_hash,
            "{from}"
        );
        assert_eq!(old.host_bus, new.host_bus, "{from}");
        assert!(
            diff(&old, &new).is_empty(),
            "{from}: {:#?}",
            diff(&old, &new)
        );
    }
}

#[test]
fn removing_or_renaming_a_host_slot_breaks_host_attachments() {
    let attachment = "host_slot(key: \"sidebar\")";
    let old = compile_app(&edit("text(caption)", attachment));
    assert_eq!(
        old.snapshot.host_slots[&("Dashboard".into(), "sidebar".into())],
        HostSlotPresence::Unconditional
    );
    for replacement in ["text(caption)", "host_slot(key: \"drawer\")"] {
        let new = compile_app(&edit("text(caption)", replacement));
        assert_eq!(old.snapshot.host_schema_hash, new.snapshot.host_schema_hash);
        assert_diagnostic(
            &old,
            &new,
            "app_breaking_host_slot_removed",
            Severity::Error,
            "`sidebar`",
        );
    }
}

#[test]
fn additive_host_slots_and_color_changes_are_compatible() {
    let old_source = edit("text(caption)", "host_slot(key: \"sidebar\")");
    let old = compile_app(&old_source);
    let added = compile_app(&old_source.replace(
        "host_slot(key: \"sidebar\")",
        "col { host_slot(key: \"toast\"); host_slot(key: \"sidebar\") }",
    ));
    assert!(
        added
            .snapshot
            .host_slots
            .iter()
            .map(|((entry, key), &presence)| (entry.as_str(), key.as_str(), presence))
            .eq([
                ("Dashboard", "sidebar", HostSlotPresence::Unconditional),
                ("Dashboard", "toast", HostSlotPresence::Unconditional),
            ])
    );
    assert_eq!(
        old.snapshot.host_schema_hash,
        added.snapshot.host_schema_hash
    );
    assert!(diff(&old, &added).is_empty());

    let styled = compile_app(&old_source.replace("#e2ecff", "#afbea6"));
    assert_ne!(
        old.snapshot.presentation_hash,
        styled.snapshot.presentation_hash
    );
    assert_eq!(old.snapshot.host_slots, styled.snapshot.host_slots);
    assert_eq!(
        old.snapshot.host_schema_hash,
        styled.snapshot.host_schema_hash
    );
    assert!(diff(&old, &styled).is_empty());
}

#[test]
fn adding_or_reordering_tokens_is_compatible() {
    let old = compile_app(SOURCE);
    let fields = "ink: Color = #e2ecff\n    tone: Tone = .Calm";
    let new = compile_app(&edit(
        fields,
        "tone: Tone = .Calm\n    accent: Color = #cf9652\n    ink: Color = #e2ecff",
    ));
    assert_eq!(old.snapshot.exported_tokens.len(), 2);
    assert_eq!(new.snapshot.exported_tokens.len(), 3);
    assert!(
        new.snapshot
            .exported_tokens
            .contains_key("DashboardTokens.accent")
    );
    for (path, token) in &old.snapshot.exported_tokens {
        let retained = &new.snapshot.exported_tokens[path];
        assert_eq!(retained.slot_type_tag, token.slot_type_tag);
        assert_eq!(retained.type_abi_hash, token.type_abi_hash);
    }
    let diagnostics = diff(&old, &new);
    assert!(diagnostics.is_empty(), "{diagnostics:#?}");
}

#[test]
fn changing_or_removing_an_exported_token_alias_preserves_abi() {
    let with_alias = |alias: &str| {
        SOURCE
            .replace(
                "tokens DashboardTokens {",
                &format!("tokens DashboardTokens as {alias} {{"),
            )
            .replace("$DashboardTokens.ink", &format!("${alias}.ink"))
    };
    let old = compile_app(&with_alias("dashboard"));
    for new in [compile_app(&with_alias("palette")), compile_app(SOURCE)] {
        let diagnostics = diff(&old, &new);
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        assert_eq!(new.snapshot.exported_tokens, old.snapshot.exported_tokens);
    }
    assert!(
        old.snapshot
            .exported_tokens
            .keys()
            .map(String::as_str)
            .eq([INK, TONE])
    );
}

#[test]
fn expanding_part_capabilities_is_compatible_and_narrowing_is_an_error() {
    let old = compile_app(SOURCE);
    let key = ("Dashboard".to_owned(), "panel".to_owned());
    let original = old.snapshot.export_parts[&key];
    assert_eq!(original.count_ones(), 2);

    let expanded = compile_app(&edit(
        PANEL,
        "as export part panel: Skin<Paint, Typography, Motion>",
    ));
    let expanded_mask = expanded.snapshot.export_parts[&key];
    assert_eq!(expanded_mask & original, original);
    assert_eq!((expanded_mask ^ original).count_ones(), 1);
    let diagnostics = diff(&old, &expanded);
    assert!(diagnostics.is_empty(), "{diagnostics:#?}");

    let narrowed = compile_app(&edit(PANEL, "as export part panel: Skin<Paint>"));
    let narrowed_mask = narrowed.snapshot.export_parts[&key];
    assert_eq!(narrowed_mask & original, narrowed_mask);
    assert_eq!((narrowed_mask ^ original).count_ones(), 1);
    assert_diagnostic(
        &old,
        &narrowed,
        "mod_breaking_cap_narrowed",
        Severity::Error,
        "W602",
    );
}

#[test]
fn removing_or_renaming_an_export_part_warns_about_stale_mods() {
    let old = compile_app(SOURCE);
    let key = ("Dashboard".to_owned(), "panel".to_owned());
    assert!(old.snapshot.export_parts.contains_key(&key));

    let removed = compile_app(&edit(PANEL, "as part panel: Skin<Paint, Typography>"));
    assert!(!removed.snapshot.export_parts.contains_key(&key));
    assert_diagnostic(
        &old,
        &removed,
        "mod_breaking_part_removed",
        Severity::Warning,
        "W601",
    );

    let renamed = compile_app(&edit(
        PANEL,
        "as export part chrome: Skin<Paint, Typography>",
    ));
    assert_eq!(
        renamed.snapshot.export_parts[&("Dashboard".to_owned(), "chrome".to_owned())],
        old.snapshot.export_parts[&key]
    );
    assert_diagnostic(
        &old,
        &renamed,
        "mod_breaking_part_removed",
        Severity::Warning,
        "W601",
    );
}

#[test]
fn removing_or_retyping_an_exported_token_breaks_mod_abi() {
    let old = compile_app(SOURCE);
    assert!(old.snapshot.exported_tokens.contains_key(INK));
    let source = SOURCE.replace("bg: $DashboardTokens.ink", "bg: #e2ecff");
    let removed = compile_app(&source.replace("    ink: Color = #e2ecff\n", ""));
    assert!(!removed.snapshot.exported_tokens.contains_key(INK));
    assert_diagnostic(
        &old,
        &removed,
        "mod_breaking_token_abi",
        Severity::Error,
        "E612",
    );

    let retyped = compile_app(&source.replace("ink: Color = #e2ecff", "ink: Length = 8dp"));
    assert_ne!(
        old.snapshot.exported_tokens[INK].slot_type_tag,
        retyped.snapshot.exported_tokens[INK].slot_type_tag
    );
    assert_diagnostic(
        &old,
        &retyped,
        "mod_breaking_token_abi",
        Severity::Error,
        "E612",
    );
}

#[test]
fn discrete_enum_variant_additions_and_reordering_break_token_abi() {
    let old = compile_app(SOURCE);
    let original = &old.snapshot.exported_tokens[TONE];
    assert_eq!(original.slot_type_tag, SLOT_TYPE_TAG_DISCRETE_ENUM);
    assert_ne!(original.type_abi_hash, 0);

    for variants in ["Calm, Urgent, Critical", "Urgent, Calm"] {
        let new = compile_app(&edit("Calm, Urgent", variants));
        let changed = &new.snapshot.exported_tokens[TONE];
        assert_eq!(changed.slot_type_tag, original.slot_type_tag);
        assert_ne!(changed.type_abi_hash, original.type_abi_hash, "{variants}");
        assert_eq!(old.snapshot.host_schema_hash, new.snapshot.host_schema_hash);
        assert_diagnostic(
            &old,
            &new,
            "mod_breaking_token_abi",
            Severity::Error,
            "E612",
        );
    }
}

#[test]
fn extern_and_action_contract_changes_require_host_rebuilds() {
    let old = compile_app(SOURCE);
    for (from, to) in [
        (
            "extern readonly counter: Int = \"dashboard.counter\"",
            "extern readonly counter: Int = \"dashboard.counter\"\nextern readonly paused: Bool = \"dashboard.paused\"",
        ),
        ("counter: Int", "counter: Number"),
        (
            "action submit(sequence: Int) = \"dashboard.submit\"",
            "action submit(sequence: Int) = \"dashboard.submit\"\naction dismiss() = \"dashboard.dismiss\"",
        ),
        ("submit(sequence: Int)", "submit(sequence: Number)"),
    ] {
        let new = compile_app(&edit(from, to));
        assert_ne!(old.host_bus, new.host_bus, "{from}");
        assert_ne!(
            old.snapshot.host_schema_hash, new.snapshot.host_schema_hash,
            "{from}"
        );
        assert_diagnostic(
            &old,
            &new,
            "host_schema_hash_changed",
            Severity::Warning,
            "FFI",
        );
    }
}

#[test]
fn entry_port_signatures_are_bound_to_the_host_schema() {
    let old = compile_app(SOURCE);
    let bindings = verify_host_bus_bindings(&old.host_bus).unwrap();
    assert_eq!(bindings.header.entry_port_count, 3);
    for (index, (name, kind)) in [
        ("changed", EntryPortKind::Event),
        ("current", EntryPortKind::Out),
        ("selection", EntryPortKind::CompParam),
    ]
    .into_iter()
    .enumerate()
    {
        let port = bindings.entry_port(index).expect("entry port");
        assert_eq!(port.comp_name_hash, blake3_64(b"Dashboard"));
        assert_eq!(port.port_name_hash, blake3_64(name.as_bytes()));
        assert_eq!(port.port_kind, kind);
        if kind == EntryPortKind::CompParam {
            assert_eq!(port.flags, ENTRY_PORT_FLAG_INOUT | ENTRY_PORT_FLAG_REQUIRED);
        }
    }

    for (from, to) in [
        ("selection: Int)", "selection: Int, compact: Bool = false)"),
        ("event changed(value: Int)", "event changed(value: Number)"),
        (
            "out current: Int = selection",
            "out current: Bool = selection > 0",
        ),
    ] {
        let new = compile_app(&edit(from, to));
        assert_ne!(old.host_bus, new.host_bus, "{from}");
        assert_ne!(
            old.snapshot.host_schema_hash, new.snapshot.host_schema_hash,
            "{from}"
        );
        assert_diagnostic(
            &old,
            &new,
            "host_schema_hash_changed",
            Severity::Warning,
            "FFI",
        );
    }
}

#[test]
fn semver_check_respects_manifest_lint_levels() {
    let old = compile_app(SOURCE);
    let new = compile_app(&edit(PANEL, ""));
    let fs = MemoryPackageFs::new();
    for (level, severity) in [
        ("allow", None),
        ("deny", Some(Severity::Error)),
        ("forbid", Some(Severity::Error)),
    ] {
        let (manifest, _, diagnostics) = parse_manifest(
            &fs,
            ROOT,
            &format!("{MANIFEST}\n[lints]\nmod_breaking_part_removed = \"{level}\"\n"),
            None,
        );
        assert!(diagnostics.is_empty(), "{diagnostics:#?}");
        let diagnostics = diff_app_abi(
            &old.snapshot,
            &new.snapshot,
            &manifest.unwrap().lints,
            MANIFEST_PATH,
        );
        match severity {
            None => assert!(diagnostics.is_empty(), "{diagnostics:#?}"),
            Some(expected) => {
                assert_eq!(diagnostics.len(), 1, "{diagnostics:#?}");
                assert_eq!(diagnostics[0].code, "mod_breaking_part_removed");
                assert_eq!(diagnostics[0].severity, expected);
            }
        }
    }
}
