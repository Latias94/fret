use fret_core::{ChangeSource, EditMode, EditPhase, NodeKind, UiTree};
use fret_data::{
    DataStore, SandboxPolicy, UiValue, ValueKey, parse_blueprint,
    patch::{
        CompiledIr, CompiledModule, CustomTagSpec, MountOptions, VirtualAdapterSnapshot,
        VirtualAdapters, VirtualRowSize,
    },
    schema::{
        AdapterDescriptor, AdapterTopology, ControlPortSpec, EngineRegistryPins, PartRole,
        PartSpec, PortDomainSpec, PortKind, PropSpec, PropType, PropertyCoercion,
        PropertyCoercionSpec, ResetSpec, VirtualSourcePolicy,
    },
};

const NUMBER: ControlPortSpec = ControlPortSpec::value(PortKind::Number);
const ROW_KEY: ControlPortSpec = ControlPortSpec::value(PortKind::Value);
const TAGS: &[CustomTagSpec] = &[
    CustomTagSpec::new("third_party_scrubber", &[])
        .with_properties(&[
            NUMBER.value_properties()[0],
            NUMBER.value_properties()[1],
            PropSpec::new("whole", PropType::Bool),
            PropSpec::new("can-clear", PropType::Bool),
        ])
        .with_control_metadata(&[NUMBER], &[])
        .with_port_domains(&[PortDomainSpec::new("value")
            .with_integer_prop("whole")
            .with_nullable_prop("can-clear")])
        .with_projected_contract("third-party", 1),
    CustomTagSpec::new("third_party_tooltip", &[])
        .with_parts(&[PartSpec::required("opener")
            .with_max_count(1)
            .with_role(PartRole::Decorator)
            .with_routes(&["context"])])
        .with_root_part(PartRole::Primary, &["context"])
        .with_properties(&[PropSpec::new("inset-px", PropType::Scalar)])
        .with_property_coercions(&[PropertyCoercionSpec::new(
            "tip-inset",
            "inset-px",
            PropertyCoercion::LengthPxToF64,
        )])
        .with_projected_contract("third-party", 1),
    CustomTagSpec::new("third_party_tree", &[])
        .with_properties(&[
            ROW_KEY.value_properties()[0],
            ROW_KEY.value_properties()[1],
            PropSpec::new("item-view", PropType::Text),
        ])
        .with_control_metadata(&[ROW_KEY], &[])
        .with_port_domains(&[PortDomainSpec::new("value").with_row_key()])
        .with_template_ref_props(&["item-view"])
        .with_projected_contract("third-party", 1),
    CustomTagSpec::new("third_party_table", &[])
        .with_properties(&[
            PropSpec::new("placement-inset", PropType::Length),
            PropSpec::new("backdrop-blur", PropType::Length),
        ])
        .with_virtual_source_policy(VirtualSourcePolicy::SlotThenRows {
            slot: "tile",
            rows: "items",
        })
        .with_adapters(table_adapters)
        .with_projected_contract("third-party", 1),
    CustomTagSpec::new("third_party_hold", &[])
        .with_properties(&[PropSpec::new("wait-ms", PropType::Scalar)])
        .with_property_coercions(&[PropertyCoercionSpec::new(
            "wait",
            "wait-ms",
            PropertyCoercion::DurationToMs,
        )])
        .with_reset_contract(ResetSpec {
            id: "third-party.reset",
            revoke: &["input"],
            restore: &["local"],
        })
        .with_projected_contract("third-party", 1),
];

fn table_adapters() -> Vec<AdapterDescriptor> {
    vec![AdapterDescriptor {
        id: "third-party.rows".into(),
        viewport: "root".into(),
        topology: AdapterTopology::Bounded,
        dimensions: 1,
        capacity: 2,
        row_type: Some("String".into()),
        cell_type: None,
        writable_fields: Default::default(),
        reset: "third-party.reset".into(),
        lease: "third-party.lease".into(),
    }]
}

const SOURCE: &str = r#"@fret(1)
extern readonly caption: String = "host.caption"
extern readonly hold_time: Duration = "host.hold"
state amount: Int = 2
state optional: Number? = 3.0
state selected: RowKey = 1

template ItemView { text { value: caption; } }
template Main {
    button &button { key: "button"; }
    text_input &editor { key: "editor"; }
    box &surface { key: "surface"; }
    third_party_tooltip &tip @attach-to(&button, route: context) { key: "tip"; tip-inset: 3px; }
    third_party_tooltip @attach-to(&tip, route: context) { key: "cascade"; }
    third_party_tooltip @attach-to(&editor) {}
    third_party_tooltip @attach-to(&surface) {}
    third_party_scrubber { key: "count"; whole: true; value <=> amount; }
    third_party_scrubber { key: "optional"; can-clear: true; value <=> optional; }
    third_party_tree { key: "picker"; item-view: "ItemView"; value <=> selected; }
    third_party_table @virtual(adapter: "third-party.rows") {
        key: "rows"
        placement-inset: 7px
        backdrop-blur: 2px
        for row @virtual(adapter: "third-party.rows", capacity: 2) {
            third_party_hold { wait: hold_time; text { value: row; } }
        }
    }
}
"#;

fn pins() -> EngineRegistryPins {
    let digest = "0".repeat(64);
    EngineRegistryPins {
        intrinsics: digest.clone(),
        codecs: digest.clone(),
        directives: digest.clone(),
        capabilities: digest.clone(),
        reflection: digest,
    }
}

fn round_trip(program: &CompiledModule) -> std::sync::Arc<CompiledModule> {
    let manifest = program.engine_schema_manifest(1, pins()).unwrap();
    let (ir, _) = program.compiled_ir().unwrap();
    let bytes = ir.to_fretb(&manifest, program.custom_tags()).unwrap();
    CompiledIr::load_fretb(
        &bytes,
        &manifest,
        program.custom_tags(),
        &SandboxPolicy::trusted(),
        None,
    )
    .unwrap()
}

fn adapters() -> VirtualAdapters {
    let mut adapters = VirtualAdapters::default();
    adapters
        .insert(
            "third-party.rows",
            VirtualAdapterSnapshot::new(
                1,
                1,
                vec![(ValueKey::U64(1), "adapter row".into())],
                0..1,
                VirtualRowSize::Fixed(20.0),
            )
            .unwrap(),
        )
        .unwrap();
    adapters
}

#[test]
fn renamed_controls_use_their_declared_contracts_in_source_and_fretb() {
    let source = parse_blueprint(SOURCE).unwrap().compile(TAGS).unwrap();
    let portable = round_trip(&source);
    for program in [source, portable] {
        let manifest = program.manifest("Main").unwrap();
        assert!(
            manifest
                .templates
                .iter()
                .any(|entry| entry.name == "ItemView")
        );
        assert!(
            manifest
                .read_paths
                .iter()
                .any(|entry| entry.name == "host.caption")
        );
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let duration = store.path("host.hold");
        assert!(store.set(duration, UiValue::F64(250.0)));
        let mut mounted = program
            .mount_with_virtual_adapters(
                &mut tree,
                &mut store,
                "Main",
                MountOptions::default(),
                adapters(),
            )
            .unwrap();
        let find = |key| tree.find_by_key(mounted.root(), key).unwrap();
        let [
            tip,
            cascade,
            button,
            editor,
            surface,
            rows,
            count,
            optional,
            picker,
        ] = [
            "tip", "cascade", "button", "editor", "surface", "rows", "count", "optional", "picker",
        ]
        .map(find);
        let attachments = mounted.decorator_attachments();
        assert_eq!(attachments.len(), 4);
        for (decorator, primary) in [(tip, button), (cascade, tip)] {
            assert!(
                attachments
                    .iter()
                    .any(|attachment| attachment.decorator == decorator
                        && attachment.primary == primary
                        && attachment.route.as_deref() == Some("context"))
            );
        }
        for primary in [editor, surface] {
            assert!(
                attachments
                    .iter()
                    .any(|attachment| attachment.primary == primary && attachment.route.is_none())
            );
        }
        assert_eq!(
            mounted.active_prop(&store, tip, "inset-px"),
            Some(UiValue::F64(3.0))
        );
        assert_eq!(
            mounted.resolve_entry_template(picker, "ItemView"),
            Some("ItemView")
        );
        let hold = tree.children(rows)[0];
        let label = tree.children(hold)[0];
        assert_eq!(
            tree.kind(label),
            Some(&NodeKind::Text("adapter row".into()))
        );
        assert_eq!(
            mounted.active_prop(&store, hold, "wait-ms"),
            Some(UiValue::F64(250.0))
        );
        assert!(store.set(duration, UiValue::F64(500.0)));
        for (node, value) in [
            (count, UiValue::I64(9)),
            (optional, UiValue::Null),
            (picker, UiValue::U64(u64::MAX)),
        ] {
            let path = mounted.write_binding(node, "value").unwrap().path;
            tree.emit_path_edit(
                node,
                path,
                EditMode::Absolute(value),
                EditPhase::Commit,
                ChangeSource::Programmatic,
            );
        }
        assert!(
            store
                .publish_frame(&mut tree, [])
                .unwrap()
                .actions
                .is_empty()
        );
        mounted.flush(&mut tree, &mut store).unwrap();
        assert_eq!(
            mounted.active_prop(&store, count, "value"),
            Some(UiValue::I64(9))
        );
        assert!(
            mounted
                .active_prop(&store, optional, "value")
                .is_none_or(|value| value == UiValue::Null)
        );
        assert_eq!(
            mounted.active_prop(&store, picker, "value"),
            Some(UiValue::U64(u64::MAX))
        );
        assert_eq!(
            mounted.active_prop(&store, hold, "wait-ms"),
            Some(UiValue::F64(500.0))
        );
    }
}

#[test]
fn registration_metadata_constrains_write_domains_routes_and_conversion() {
    for (before, after, diagnostic) in [
        ("whole: true;", "whole: false;", "two-way write domain"),
        (
            "state optional: Number?",
            "state optional: Number",
            "two-way write domain",
        ),
        (
            "state selected: RowKey",
            "state selected: Number",
            "property requires a RowKey",
        ),
        ("tip-inset: 3px", "tip-inset: 3%", "unit conversion"),
        (
            "&button, route: context",
            "&button, route: other",
            "attachment route",
        ),
        (
            "&button, route: context",
            "&cascade, route: context",
            "unknown lexical attachment target",
        ),
    ] {
        let error = parse_blueprint(&SOURCE.replace(before, after))
            .unwrap()
            .compile(TAGS)
            .unwrap_err();
        assert!(error.message.contains(diagnostic), "{error}");
    }
    let mut tags = TAGS.to_vec();
    tags[1] = CustomTagSpec::new("third_party_tooltip", &[]);
    assert!(
        parse_blueprint(SOURCE)
            .unwrap()
            .compile(&tags)
            .unwrap_err()
            .message
            .contains("attachment owner")
    );
    let mut tags = TAGS.to_vec();
    tags[4] = tags[4].with_property_coercions(&[]);
    let source = parse_blueprint(SOURCE).unwrap().compile(TAGS).unwrap();
    let manifest = source.engine_schema_manifest(1, pins()).unwrap();
    let bytes = source
        .compiled_ir()
        .unwrap()
        .0
        .to_fretb(&manifest, TAGS)
        .unwrap();
    assert!(matches!(
        CompiledIr::load_fretb(&bytes, &manifest, &tags, &SandboxPolicy::trusted(), None),
        Err(fret_data::patch::FretbError::Manifest)
    ));
}

#[test]
fn arbitrary_slot_and_rows_names_override_the_adapter_in_priority_order() {
    let source = r#"@fret(1)
    struct Item { id: RowKey; label: String }
    template Table {
        param items: List<Item>? = null
        third_party_table @virtual(adapter: "third-party.rows") {
            key: "viewport"
            slot tile {
                if (items != null) {
                    for item in (items) key (item.id) { text { value: item.label; } }
                }
            }
            for row @virtual(adapter: "third-party.rows", capacity: 2) { text { value: row; } }
        }
    }
    template Main { @call }
    "#;
    let rows = r#"Table(items: [{ id: 1, label: "authored row" }])"#;
    for (call, expected) in [
        (
            format!(r#"{rows} {{ slot tile {{ text("slot row"); }} }}"#),
            Some("slot row"),
        ),
        (format!("{rows} {{ slot tile {{}} }}"), None),
        (rows.to_owned(), Some("authored row")),
        ("Table()".to_owned(), Some("adapter row")),
    ] {
        let program = parse_blueprint(&source.replace("@call", &call))
            .unwrap()
            .compile(TAGS)
            .unwrap();
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let mounted = program
            .mount_with_virtual_adapters(
                &mut tree,
                &mut store,
                "Main",
                MountOptions::default(),
                adapters(),
            )
            .unwrap();
        let viewport = tree.find_by_key(mounted.root(), "viewport").unwrap();
        let label = tree
            .children(viewport)
            .first()
            .and_then(|&id| tree.kind(id));
        assert_eq!(
            label,
            expected.map(|text| NodeKind::Text(text.into())).as_ref()
        );
        assert_eq!(
            mounted.virtual_viewport_snapshot(viewport).is_some(),
            expected == Some("adapter row")
        );
    }
}

#[test]
fn mutually_exclusive_if_else_and_match_attachment_owners_are_unambiguous() {
    let valid = r#"@fret(1)
    template BranchButton {
        param native: Bool = false
        if (native) {
            button { text("Native"); }
        } else {
            third_party_tooltip {
                box @part(opener) { text("Custom"); }
            }
        }
    }
    template MatchButton {
        param kind: String = "a"
        match (kind) {
            "a" => { button { text("A"); } }
            _ => {
                third_party_tooltip {
                    box @part(opener) { text("B"); }
                }
            }
        }
    }
    template Main {
        BranchButton &b1(native: false)
        third_party_tooltip @attach-to(&b1, route: context) {
            box @part(opener) {}
        }
        MatchButton &b2(kind: "a")
        third_party_tooltip @attach-to(&b2, route: context) {
            box @part(opener) {}
        }
    }
    "#;
    parse_blueprint(valid).unwrap().compile(TAGS).unwrap();

    let ambiguous = r#"@fret(1)
    template TwoIfs {
        param a: Bool = true
        param b: Bool = true
        if (a) { button { text("A"); } }
        if (b) { button { text("B"); } }
    }
    template Main {
        TwoIfs &ambig()
        third_party_tooltip @attach-to(&ambig, route: context) {
            box @part(opener) {}
        }
    }
    "#;
    let err = parse_blueprint(ambiguous)
        .unwrap()
        .compile(TAGS)
        .unwrap_err();
    assert!(
        err.to_string()
            .contains("attachment requires one unambiguous owner"),
        "unexpected error: {err}"
    );
}
