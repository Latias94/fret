mod support;

use fret_compiler::{
    CompileOutput, HostSlotPresence, MemoryPackageFs, ResolvedLintConfig, Severity, diff_app_abi,
};
use fret_loader::{BundleRole, SafeBytes, SectionKind};
use fret_syntax::SyntaxKind as K;
use support::{Bundle, compile};

fn app(source: &str, library: &str) -> CompileOutput {
    let mut fs = MemoryPackageFs::new();
    fs.insert_text("app/fret.toml", "[package]\nname = 'app'\nversion = '1.0.0'\nrole = 'app'\nentry = 'main.fret'\n[dependencies]\nwidgets = { path = '../widgets' }\n");
    fs.insert_text("app/main.fret", source);
    fs.insert_text("widgets/fret.toml", "[package]\nname = 'widgets'\nversion = '1.0.0'\nrole = 'library'\n[exports]\n'.' = 'widgets.fret'\n");
    fs.insert_text("widgets/widgets.fret", library);
    compile(&fs, "app", None)
}

fn app_records(output: &CompileOutput) -> Vec<SafeBytes<'_>> {
    let snapshot = output.abi_snapshot.as_ref().unwrap();
    let bundle = Bundle::verify(
        output.fretb.as_deref().unwrap(),
        BundleRole::App,
        Some(snapshot.host_schema_hash),
    );
    bundle.host_bus();
    let app = output
        .node_sources
        .iter()
        .find(|node| node.path == "app/main.fret" && node.record == 0)
        .unwrap();
    let rom = SafeBytes(bundle.require_section(SectionKind::TemplateRom));
    let mut offset = 16;
    for _ in 0..rom.u32_le(0).unwrap() {
        let owner = rom.u16_le(offset).unwrap();
        let values = rom.u32_le(offset + 8).unwrap() as usize;
        let records = rom.u32_le(offset + 12).unwrap();
        offset += 16;
        let records: Vec<_> = (0..records)
            .map(|_| {
                let refs = usize::from(rom.u16_le(offset + 2).unwrap());
                let words = usize::from(rom.u16_le(offset + 18).unwrap());
                let len = 20 + (refs + words) * 4;
                let record = SafeBytes(rom.slice(offset, len).unwrap());
                offset += len;
                record
            })
            .collect();
        if owner == app.owner {
            return records;
        }
        offset += values * 20;
    }
    panic!("App template missing from ROM");
}

#[test]
fn reordering_library_payload_fields_preserves_named_binding_and_swaps_positional_binding() {
    for (payload, named_index) in [
        ("label: \"Label\", hint: \"Hint\"", 0),
        ("hint: \"Hint\", label: \"Label\"", 1),
    ] {
        let library =
            format!("@fret(1)\nexport component Field() {{ col {{ slot editor({payload}) }} }}\n");
        let output = app(
            r#"@fret(1)
import { Field } from "widgets"
export component App() {
    col {
        Field() { fill editor(label: named) { text(named) } }
        Field() { fill editor(positional, _) { text(positional) } }
    }
}
"#,
            &library,
        );
        let bindings: Vec<_> = app_records(&output)
            .into_iter()
            .filter(|record| {
                record.u16_le(0) == Some(K::FillArg as u16) && record.u16_le(18) == Some(2)
            })
            .map(|record| {
                record
                    .u32_le(20 + 4 * usize::from(record.u16_le(2).unwrap()))
                    .unwrap()
            })
            .collect();
        // The first fill names its field. The second fill consumes both positions, including `_`.
        assert_eq!(bindings, [named_index, 0, 1], "{payload}");
    }
}

#[test]
fn host_slot_key_rename_in_a_library_breaks_the_app_attachment() {
    let source =
        "@fret(1)\nimport { Panel } from \"widgets\"\nexport component App() { Panel() }\n";
    let library = "@fret(1)\nexport component Panel() { host_slot(key: \"footer\") }\n";
    let old = app(source, library).abi_snapshot.unwrap();
    let new = app(source, &library.replace("footer", "status"))
        .abi_snapshot
        .unwrap();
    assert_eq!(
        old.host_slots,
        [(attachment("App", "footer"), HostSlotPresence::Unconditional)].into()
    );
    assert_eq!(
        new.host_slots,
        [(attachment("App", "status"), HostSlotPresence::Unconditional)].into()
    );
    let diagnostics = diff_app_abi(&old, &new, &ResolvedLintConfig::default(), "app/fret.toml");
    assert_eq!(diagnostics.len(), 1, "{diagnostics:#?}");
    assert_eq!(diagnostics[0].severity, Severity::Error);
    assert_eq!(diagnostics[0].code, "app_breaking_host_slot_removed");
    assert!(diagnostics[0].message.contains("`footer`"));
}

fn attachment(entry: &str, key: &str) -> (String, String) {
    (entry.to_owned(), key.to_owned())
}

#[test]
fn host_slot_contracts_follow_reexported_entries_not_unused_templates() {
    let source = r#"@fret(1)
export { Panel as Sidebar } from "widgets"
export component Dashboard() { host_slot(key: "footer") }
component Internal() { host_slot(key: "internal") }
"#;
    let library = r#"@fret(1)
export component Panel() { host_slot(key: "footer") }
export component Unused() { host_slot(key: "unused") }
"#;
    let old = app(source, library).abi_snapshot.unwrap();
    assert_eq!(
        old.host_slots,
        [
            (
                attachment("Dashboard", "footer"),
                HostSlotPresence::Unconditional
            ),
            (
                attachment("Sidebar", "footer"),
                HostSlotPresence::Unconditional
            ),
        ]
        .into()
    );
    let new = app(
        source,
        &library.replace(
            "Panel() { host_slot(key: \"footer\") }",
            "Panel() { frame }",
        ),
    )
    .abi_snapshot
    .unwrap();
    assert_eq!(
        new.host_slots,
        [(
            attachment("Dashboard", "footer"),
            HostSlotPresence::Unconditional
        )]
        .into()
    );
    assert_eq!(new.host_schema_hash, old.host_schema_hash);
    let diagnostics = diff_app_abi(&old, &new, &ResolvedLintConfig::default(), "app/fret.toml");
    let [diagnostic] = diagnostics.as_slice() else {
        panic!("{diagnostics:#?}");
    };
    assert_eq!(diagnostic.code, "app_breaking_host_slot_removed");
    assert!(diagnostic.message.contains("`Sidebar`"));
    assert!(diagnostic.message.contains("`footer`"));
}

#[test]
fn attachment_presence_follows_branches_and_caller_fills() {
    let library = r#"@fret(1)
export component Panel(show: Bool) {
    col {
        if show { slot editor { host_slot(key: "fallback") } }
        else { slot editor { host_slot(key: "fallback") } }
    }
}
"#;
    let source = r#"@fret(1)
import { Panel } from "widgets"
export component App(show: Bool = true) {
    Panel(show: show) { fill editor { host_slot(key: "mounted") } }
}
"#;
    let old = app(source, library).abi_snapshot.unwrap();
    let key = attachment("App", "mounted");
    assert_eq!(
        old.host_slots,
        [(key.clone(), HostSlotPresence::Unconditional)].into()
    );
    let conditional_library = library.replace(
        "else { slot editor { host_slot(key: \"fallback\") } }",
        "else { frame }",
    );
    let conditional = app(source, &conditional_library).abi_snapshot.unwrap();
    assert_eq!(
        conditional.host_slots,
        [(key, HostSlotPresence::Conditional)].into()
    );
    let removed = app(
        &source.replace(" { fill editor { host_slot(key: \"mounted\") } }", ""),
        &conditional_library,
    )
    .abi_snapshot
    .unwrap();
    assert_eq!(
        removed.host_slots,
        [(attachment("App", "fallback"), HostSlotPresence::Conditional)].into()
    );
    for (before, after, change) in [
        (&old, &conditional, "no longer unconditional"),
        (&conditional, &removed, "was removed"),
    ] {
        assert_eq!(before.host_schema_hash, after.host_schema_hash);
        let diagnostics = diff_app_abi(
            before,
            after,
            &ResolvedLintConfig::default(),
            "app/fret.toml",
        );
        let [diagnostic] = diagnostics.as_slice() else {
            panic!("{diagnostics:#?}");
        };
        assert_eq!(diagnostic.code, "app_breaking_host_slot_removed");
        assert!(diagnostic.message.contains(change));
    }
    assert!(
        diff_app_abi(
            &conditional,
            &old,
            &ResolvedLintConfig::default(),
            "app/fret.toml"
        )
        .is_empty()
    );
}

#[test]
fn omitted_and_explicitly_empty_caption_bodies_stay_distinct_in_the_bundle() {
    let library = "@fret(1)\nexport component Caption() { col { slot { text(\"Fallback\") } } }\n";
    for (call, expected_children) in [("Caption()", 0), ("Caption() {}", 1)] {
        let output = app(
            &format!(
                "@fret(1)\nimport {{ Caption }} from \"widgets\"\nexport component App() {{ {call} }}\n"
            ),
            library,
        );
        let records = app_records(&output);
        let bodies: Vec<_> = records
            .iter()
            .filter(|record| record.u16_le(0) == Some(K::NodeBody as u16))
            .collect();
        assert_eq!(bodies.len(), expected_children, "{call}");
        for body in bodies {
            assert_eq!(
                body.u32_le(4),
                Some(1),
                "explicit body has no child records"
            );
        }
    }
}
