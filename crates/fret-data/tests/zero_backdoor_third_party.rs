use fret_compiler::{CompileOptions, CompileOutput, MemoryPackageFs, Severity, compile_package};
use fret_core::{
    ChangeSource, CommitPolicy, EditMode, EditPhase, FocusMode, NodeKind, UiAction, UiTree,
    ValueEdit,
    layout::{DisplayMode, Overflow},
    semantics::{SemanticsNode, SemanticsRole},
};
use fret_data::{
    DataStore, UiValue,
    patch::CustomTagSpec,
    runtime::{BundleMountOptions, FretBundle},
    schema::PartSpec,
};
use fret_loader::{MountProfile, blake3_64};

const TAG: CustomTagSpec = CustomTagSpec::new("acme_scrubber", &[])
    .with_parts(&[PartSpec::required("track").with_max_count(1)])
    .with_default_kind(|| NodeKind::Text(Default::default()))
    .with_default_focusable(true)
    .with_default_overflow(Overflow::Clip, Overflow::Visible)
    .with_default_semantics(|| {
        let mut semantics = SemanticsNode::default();
        semantics.role = SemanticsRole::Slider;
        semantics.label = Some("Acme scrubber".into());
        semantics
    })
    .with_projected_contract("acme", 1);

const SOURCE: &str = r#"@fret(1)
extern value: Number = "editor.value"
extern readonly caption: String = "editor.caption"

component Scrubber(inout! amount: Number, title: String = "Level") wraps acme::Scrubber {
    acme_scrubber(value <=> amount using .enter) {
        row as part track {
            slot label { text("Track") }
        }
    }
}

export component Main() {
    Scrubber &control(amount <=> value) {
        fill label { text &label("Caller track") }
    }
    text &mirror(caption)
}
"#;

fn compile(source: &str) -> CompileOutput {
    let mut fs = MemoryPackageFs::new();
    fs.insert_text(
        "fret.toml",
        "[package]\nname = 'custom_controls'\nversion = '1.0.0'\nrole = 'app'\nentry = 'main.fret'\n",
    );
    fs.insert_text("main.fret", source);
    compile_package(&fs, "", None, &CompileOptions::default())
}

fn bundle(source: &str) -> FretBundle {
    let output = compile(source);
    let bytes = output
        .fretb
        .unwrap_or_else(|| panic!("{:#?}", output.diagnostics));
    FretBundle::from_fretb(&bytes, &MountProfile::default()).unwrap()
}

#[test]
fn third_party_registration_projects_its_defaults_parts_and_write_channel() {
    let bundle = bundle(SOURCE);
    let bus = bundle.host_bus().unwrap();
    assert_eq!(bus.header.control_wrap_count, 1);
    let wrap = bus.control_wrap(0).unwrap();
    assert_eq!(wrap.controller_tag_hash, blake3_64(b"acme::Scrubber"));

    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let value = store.path("editor.value");
    let caption = store.path("editor.caption");
    let unrelated = store.path("editor.unrelated");
    assert!(store.set(value, 2.0.into()));
    assert!(store.set(caption, "Timeline".into()));
    assert!(store.set(unrelated, 91.0.into()));
    let paths = [value, caption];
    let mut mount = bundle
        .mount(
            "Main",
            &mut tree,
            &mut store,
            BundleMountOptions {
                extern_paths: &paths,
                tags: &[TAG],
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(mount.controller_wraps(), &[wrap]);
    let control = mount.named_node("control").unwrap();
    assert_eq!(mount.tag(control), Some("acme_scrubber"));
    assert!(matches!(tree.kind(control), Some(NodeKind::Text(_))));
    let style = tree.style(control).unwrap();
    assert_eq!(style.focus_mode, FocusMode::All);
    assert_eq!(style.overflow_x, Overflow::Clip);
    let semantics = tree.semantic_node(control).unwrap();
    assert_eq!(semantics.role, SemanticsRole::Slider);
    assert_eq!(semantics.label.as_deref(), Some("Acme scrubber"));
    let [track] = tree.children(control) else {
        panic!("expected one retained track");
    };
    assert_eq!(mount.part(*track), Some("track"));
    let [label] = tree.children(*track) else {
        panic!("expected one projected label");
    };
    let label = *label;
    assert_eq!(tree.text_content(label).unwrap().as_str(), "Caller track");

    let binding = mount.node_write_binding(control, "value").unwrap();
    assert_eq!((binding.path, binding.commit), (value, CommitPolicy::Enter));
    let mirror = mount.named_node("mirror").unwrap();
    assert!(mount.node_write_binding(mirror, "value").is_none());
    let edit = |trigger| ValueEdit {
        mode: EditMode::Absolute(UiValue::F64(9.0)),
        phase: EditPhase::Commit,
        trigger,
        source_kind: ChangeSource::Programmatic,
    };
    assert!(!tree.edit_bound_value(control, "value", edit(CommitPolicy::Change)));
    assert!(!tree.edit_bound_value(mirror, "value", edit(CommitPolicy::Enter)));
    assert!(tree.pending_actions().is_empty());
    assert!(tree.edit_bound_value(control, "value", edit(CommitPolicy::Enter)));
    let [
        UiAction::SetPath {
            source, path, mode, ..
        },
    ] = tree.pending_actions()
    else {
        panic!("expected one host edit");
    };
    assert_eq!((*source, *path), (control, value));
    assert_eq!(mode, &EditMode::Absolute(UiValue::F64(9.0)));
    assert_eq!(store.get(value), Some(&2.0.into()));
    assert_eq!(store.get(unrelated), Some(&91.0.into()));

    assert!(store.set(caption, "Playback".into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.text_content(label).unwrap().as_str(), "Caller track");
    mount.unmount(&mut tree, &mut store).unwrap();
    assert!(tree.is_empty());
}

#[test]
fn wrapper_protocol_tracks_port_types_and_modes_across_bundles() {
    let protocol = |source: &str| bundle(source).host_bus().unwrap().control_wrap(0).unwrap();
    let original = protocol(SOURCE);
    let restyled = protocol(&SOURCE.replace("row as part track", "row(w: 40dp) as part track"));
    assert_eq!(original, restyled);

    let retyped = SOURCE.replace(": Number", ": Int");
    assert_ne!(protocol(&retyped).protocol_hash, original.protocol_hash);
    let read_only = SOURCE
        .replace("inout! amount", "amount")
        .replace("value <=> amount using .enter", "value: amount")
        .replace("amount <=> value", "amount: value");
    assert_ne!(protocol(&read_only).protocol_hash, original.protocol_hash);
}

#[test]
fn wrapper_calls_cannot_invent_write_channels_or_slot_routes() {
    for (before, after, code) in [
        ("amount <=> value", "amount: value", "E407"),
        ("amount <=> value", "amount <=>? value", "E407"),
        ("amount <=> value", "amount <=> caption", "E407"),
        ("amount <=> value", "amount: true", "E407"),
        ("fill label {", "fill other {", "E410"),
        ("fill label {", "fill label(unknown: _) {", "E410"),
    ] {
        let output = compile(&SOURCE.replace(before, after));
        assert!(output.fretb.is_none(), "{after}: {:#?}", output.diagnostics);
        assert!(
            output.diagnostics.iter().any(|diagnostic| {
                diagnostic.code == code
                    && diagnostic.severity == Severity::Error
                    && diagnostic.path == "main.fret"
                    && diagnostic.span.is_some()
            }),
            "{after}: {:#?}",
            output.diagnostics
        );
    }
}

#[test]
fn projected_slot_contract_distinguishes_fallback_fill_and_exclusive_owners() {
    let source = r#"@fret(1)
component Decoration(use_row: Bool) {
    if use_row {
        row { slot body(anchor: true) { text("Row fallback") } }
    } else {
        col { slot body(anchor: true) { text("Column fallback") } }
    }
}
export component Main() {
    col &panel {
        Decoration(use_row: false)
        Decoration(use_row: true) { fill body { text("Caller fill") } }
    }
}
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mount = bundle(source)
        .mount("Main", &mut tree, &mut store, Default::default())
        .unwrap();
    let panel = mount.named_node("panel").unwrap();
    let captions: Vec<_> = tree
        .children(panel)
        .iter()
        .filter(|&&node| tree.style(node).unwrap().display_mode != DisplayMode::None)
        .map(|&node| {
            let [child] = tree.children(node) else {
                panic!("expected one projected slot root");
            };
            tree.text_content(*child).unwrap().as_str()
        })
        .collect();
    assert_eq!(captions, ["Column fallback", "Caller fill"]);
    for invalid in [
        source.replace("text(\"Caller fill\")", "text(\"First\"); text(\"Second\")"),
        source.replace("} else {", "}\n    if use_row {"),
    ] {
        let output = compile(&invalid);
        assert!(output.fretb.is_none());
        assert!(output.diagnostics.iter().any(|error| error.code == "E410"));
    }
}
