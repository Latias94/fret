use fret_bindgen::{EntryPortKind, Options, TargetLanguage, abi_signatures, generate};
use fret_data::{UiBlueprint, patch::CompiledModule};

use super::support;

mod generated {
    include!("../fixtures/contracts.rs");
}

const SOURCE: &str = include_str!("../fixtures/contracts.fret");

fn blueprint(source: &str) -> UiBlueprint {
    UiBlueprint::from_package_files(
        "",
        [
            ("fret.toml", "[package]\nname = 'bindgen-fixture'\nversion = '0.0.0'\nrole = 'app'\nentry = 'src/contracts.fret'\n"),
            ("src/contracts.fret", source),
            ("src/contracts-local.fret", include_str!("../fixtures/contracts-local.fret")),
            ("src/contracts-external.fret", include_str!("../fixtures/contracts-external.fret")),
        ].map(|(path, source)| (path.to_owned(), source.as_bytes().to_vec())),
    ).unwrap()
}

#[test]
fn generated_contracts_cover_all_five_verified_tables() {
    let app = blueprint(SOURCE);
    let options = Options::default();
    let bindings = generate(&app, &options).unwrap();
    support::assert_fixture("contracts.rs", &bindings);
    let module = app.compile(&[]).unwrap();
    let bundle = support::bundle(&module);
    let bus = bundle.host_bus().unwrap();
    assert_eq!(bus.header.extern_count, 4);
    assert_eq!(bus.header.action_count, 3);
    assert_eq!(bus.header.control_wrap_count, 1);
    assert_eq!(bus.header.material_count, 1);
    assert_eq!(bus.header.entry_port_count, 6);
    assert_eq!(generated::HOST_SCHEMA_HASH, bundle.header().binding_hash);
    assert_eq!(bindings.manifest.schema_hash, generated::HOST_SCHEMA_HASH);
    generated::Bindings::verify_schema(&bundle).unwrap();

    let contract = &bindings.manifest;
    assert_eq!(contract.paths.len(), 3);
    assert!(!contract.paths.iter().any(|path| path.name == "hud.token"));
    assert!(!bindings.code.contains("hud.token"));
    assert!(!bindings.code.contains("taffy"));
    assert_eq!(contract.entry_ports.len(), generated::ENTRY_PORTS.len());
    for (index, (port, rust)) in contract
        .entry_ports
        .iter()
        .zip(generated::ENTRY_PORTS)
        .enumerate()
    {
        let verified = bus.entry_port(index).unwrap();
        assert_eq!(rust.id, verified.port_id);
        assert_eq!(port.id, verified.port_id);
        assert_eq!(rust.entry_hash, verified.comp_name_hash);
        assert_eq!(rust.name_hash, verified.port_name_hash);
        assert_eq!(rust.type_layout_hash, verified.type_layout_hash);
        assert_eq!(rust.kind as u8, verified.port_kind as u8);
        assert_eq!(port.kind as u8, verified.port_kind as u8);
        assert_eq!(rust.required, verified.flags & 1 != 0);
        assert_eq!(rust.inout, verified.flags & 2 != 0);
    }
    let parameters: Vec<_> = contract
        .entry_ports
        .iter()
        .filter(|port| port.kind == EntryPortKind::Parameter)
        .map(|port| (port.required, port.inout))
        .collect();
    assert_eq!(parameters, [(false, false), (true, false), (true, true)]);
    assert_eq!(
        contract
            .entry_ports
            .iter()
            .filter(|port| port.kind == EntryPortKind::Event)
            .count(),
        2
    );
    assert_eq!(
        contract
            .entry_ports
            .iter()
            .filter(|port| port.kind == EntryPortKind::Output)
            .count(),
        1
    );
    let signatures = abi_signatures(&module, &options).unwrap();
    for (prefix, count) in [
        ("extern:", 4),
        ("host-action:", 3),
        ("wraps:", 1),
        ("material:", 1),
        ("entry-port:", 6),
    ] {
        assert_eq!(
            signatures
                .keys()
                .filter(|key| key.starts_with(prefix))
                .count(),
            count,
            "{prefix}"
        );
    }
}

#[test]
fn every_entry_port_kind_changes_the_host_fingerprint_and_its_signature() {
    let original = blueprint(SOURCE).compile(&[]).unwrap();
    let options = Options::default();
    let base = abi_signatures(&original, &options).unwrap();
    let ports = |module: &CompiledModule| {
        abi_signatures(module, &options)
            .unwrap()
            .into_iter()
            .filter(|(key, _)| key.starts_with("entry-port:"))
            .collect::<Vec<_>>()
    };
    for (old, new) in [
        ("inout! selection: Int", "selection: Int"),
        ("label: String", "label: String = \"Player\""),
        ("event confirmed()", "event confirmed(Bool)"),
        ("out total: Number", "out subtotal: Number"),
    ] {
        let source = SOURCE
            .replace(old, new)
            .replace("{total:.2}", "{energy:.2}");
        let altered = blueprint(&source).compile(&[]).unwrap();
        assert_ne!(abi_signatures(&altered, &options).unwrap(), base);
        assert_ne!(ports(&altered), ports(&original));
        assert!(generated::Bindings::verify_schema(&support::bundle(&altered)).is_err());
    }
    let source = SOURCE.replace("w: 320dp", "w: 360dp");
    let visual = blueprint(&source).compile(&[]).unwrap();
    assert_eq!(abi_signatures(&visual, &options).unwrap(), base);
    for target in [
        TargetLanguage::Rust,
        TargetLanguage::C99,
        TargetLanguage::Cpp20,
        TargetLanguage::CSharp,
    ] {
        let options = Options {
            target,
            ..Options::default()
        };
        let first = generate(original.documents(), &options).unwrap();
        let next = generate(visual.documents(), &options).unwrap();
        assert_eq!(first.code, next.code);
    }
}

#[test]
fn ratio_and_size_codecs_enforce_abi_value_domains() {
    let source = r#"@fret(1)
action adjust(alpha: Ratio, width: Size)
export component Panel() {
    frame(w: 100dp, h: 40dp) {
        on click => emit adjust(alpha: ratio(0.5), width: 100dp)
    }
}
"#;
    let output = generate(&blueprint(source), &Options::default()).unwrap();
    assert!(
        output.code.contains("(0.0..=1.0).contains"),
        "Ratio codec must enforce 0.0..=1.0 bounds:\n{}",
        output.code
    );
    assert!(
        output
            .code
            .contains("<::fret_core::layout::Length as ::fret_data::UiValueCodec>::decode"),
        "Size codec must validate Length instead of accepting arbitrary UiValue:\n{}",
        output.code
    );
}

#[test]
fn reexported_entries_generate_named_entry_bindings() {
    let files = [
        (
            "fret.toml",
            "[package]\nname = 'reexport_bindgen'\nversion = '1.0.0'\nrole = 'app'\nentry = 'src/main.fret'\n",
        ),
        (
            "src/main.fret",
            r#"@fret(1)
export import { HoverCard, Badge as StatusBadge } from "./parts.fret"
import { Hidden } from "./parts.fret"
component Private() { Hidden() }
"#,
        ),
        (
            "src/parts.fret",
            r#"@fret(1)
export component HoverCard() { frame(w: 120dp, h: 40dp) }
export component Badge() { frame(w: 40dp, h: 20dp) }
export component Hidden() { frame(w: 10dp, h: 10dp) }
"#,
        ),
    ];
    let bp = fret_data::UiBlueprint::from_package_files(
        "",
        files.map(|(path, text)| (path.to_owned(), text.as_bytes().to_vec())),
    )
    .unwrap();
    let all = generate(&bp, &Options::default()).unwrap();
    assert!(
        all.code
            .contains("pub const HOVERCARD: &str = \"HoverCard\";")
    );
    assert!(
        all.code
            .contains("pub const STATUSBADGE: &str = \"StatusBadge\";")
    );
    assert!(!all.code.contains("PRIVATE"));
    assert!(!all.code.contains("HIDDEN"));
    let selected = generate(
        &bp,
        &Options {
            entry: Some("HoverCard".into()),
            ..Options::default()
        },
    )
    .unwrap();
    assert!(
        selected
            .code
            .contains("pub const HOVERCARD: &str = \"HoverCard\";")
    );
    assert!(!selected.code.contains("STATUSBADGE"));
}

#[test]
fn virtual_adapter_extern_emits_adapter_signature_without_field_collision() {
    let source =
        include_str!("../../../../docs/ai-authoring-eval/tasks/virtual-asset-list/reference.fret");
    let generated = generate(
        &blueprint(source),
        &Options {
            entry: Some("AssetList".into()),
            ..Options::default()
        },
    )
    .unwrap();
    assert!(
        generated
            .manifest
            .paths
            .iter()
            .any(|path| path.name == "assets.catalog" && !path.writable)
    );
    assert!(generated.manifest.type_signatures.contains_key("AssetRow"));
    let compiled = blueprint(source).compile(&[]).unwrap();
    let signatures = abi_signatures(
        &compiled,
        &Options {
            entry: Some("AssetList".into()),
            ..Options::default()
        },
    )
    .unwrap();
    assert!(
        signatures
            .values()
            .any(|sig| sig.contains("VirtualAdapter<AssetRow>")),
        "expected VirtualAdapter<AssetRow> in {signatures:?}"
    );
}
