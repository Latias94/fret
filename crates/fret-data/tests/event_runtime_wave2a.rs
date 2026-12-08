use std::collections::BTreeMap;

use fret_core::{ChangeSource, EventKind, InputEvent, NodeKind, SeatId, TransactionId, UiTree};
use fret_data::patch::{
    CustomTagSpec, MountOptions, VirtualAdapterSnapshot, VirtualAdapters, VirtualRowSize,
    patch_blueprint,
};
use fret_data::schema::{
    AdapterDescriptor, AdapterTopology, EventDescriptor, NamedPayloadField, PayloadDescriptor,
    TagDescriptor,
};
use fret_data::{DataStore, PathPrivacy, UiAction, UiValue, ValueKey, parse_blueprint};

fn fields<const N: usize>(values: [(&str, UiValue); N]) -> UiValue {
    UiValue::from(BTreeMap::from_iter(
        values.into_iter().map(|(name, value)| (name.into(), value)),
    ))
}

#[test]
fn handler_match_reads_staged_values_and_rolls_back_on_a_later_fault() {
    let source = r#"@fret(1)
extern divisor: Int = "host.divisor"
action report(value: Int, observed: Int) = "host.report"
enum Phase { Idle, Active(Int), Done }
template Main {
    state phase: Phase = Phase::Idle
    state count: Int = 0
    button &run {
        key: "run"
        on click => {
            set phase = Phase::Active(count + 2)
            match (phase, count) {
                (Phase::Active(payload), previous) => {
                    set count = count + 1
                    set phase = Phase::Done
                    match (payload) {
                        captured => emit report(observed: count, value: captured + previous)
                    }
                    let _ = 4
                    let _ = 1 / divisor
                }
                _ => { let _ = 1 / 0 }
            }
        }
    }
}"#;
    let program = parse_blueprint(source).unwrap().compile(&[]).unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let divisor = store.path("host.divisor");
    assert!(store.set(divisor, 0_i64.into()));
    let mount = program
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap();
    let run = tree.find_by_key(mount.root(), "run").unwrap();
    let instance = mount.instance(run).unwrap();
    let count = mount.local_path(instance, "count").unwrap();
    let phase = mount.local_path(instance, "phase").unwrap();
    let checkpoint = store.action_interner().checkpoint();

    assert!(tree.trigger(run, &EventKind::Click, ChangeSource::Programmatic));
    assert!(
        store
            .publish_frame(&mut tree, [])
            .unwrap()
            .actions
            .is_empty()
    );
    assert_eq!(store.get(count), Some(&0_i64.into()));
    assert_eq!(store.get(phase), Some(&"Idle".into()));
    assert_eq!(store.action_interner().checkpoint(), checkpoint);

    assert!(store.set(divisor, 1_i64.into()));
    assert!(tree.trigger(run, &EventKind::Click, ChangeSource::Programmatic));
    let actions: Vec<_> = store
        .publish_frame(&mut tree, [])
        .unwrap()
        .into_actions()
        .collect();
    let [
        UiAction::Trigger {
            action,
            payload: Some(payload),
            ..
        },
    ] = actions.as_slice()
    else {
        panic!("{actions:?}");
    };
    assert_eq!(
        store.action_interner().resolve(*action),
        Some("host.report")
    );
    assert_eq!(
        *payload,
        fields([("value", 2_i64.into()), ("observed", 1_i64.into())])
    );
    assert_eq!(store.get(count), Some(&1_i64.into()));
    assert_eq!(store.get(phase), Some(&"Done".into()));
    assert!(
        store
            .inspect_paths(usize::MAX)
            .all(|(_, name, _)| !name.ends_with(":_"))
    );
}

#[test]
fn a_secret_second_scrutinee_cannot_gate_a_public_action() {
    let source = r#"@fret(1)
extern gate: Bool
action ping()
template Main {
    button {
        key: "run"
        on click => {
            match (true, gate) {
                (true, true) => emit ping()
                _ => { let _ = 0 }
            }
        }
    }
}"#;
    let program = parse_blueprint(source).unwrap().compile(&[]).unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let gate = store.path("gate");
    assert!(store.set(gate, true.into()));
    let mount = program
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap();
    let run = tree.find_by_key(mount.root(), "run").unwrap();
    assert!(tree.trigger(run, &EventKind::Click, ChangeSource::Programmatic));
    assert_eq!(store.publish_frame(&mut tree, []).unwrap().actions.len(), 1);
    assert!(store.set_privacy(gate, PathPrivacy::Secret));
    assert!(tree.trigger(run, &EventKind::Click, ChangeSource::Programmatic));
    assert!(
        store
            .publish_frame(&mut tree, [])
            .unwrap()
            .actions
            .is_empty()
    );
}

#[test]
fn named_template_payloads_bind_by_name_and_manifest_audits_each_argument() {
    let source = r#"@fret(1)
extern amount: Int = "host.amount"
extern suffix: String = "host.suffix"
action selected(src: String, dst: String, amount: Int, suffix: String) = "host.selected"
template Picker {
    event choose(src: String, dst: String, auto: Bool)
    button { key: "pick"; on click => emit self::choose(dst: "destination", auto: false, src: "source") }
}
template Main {
    Picker() {
        on choose(dst, auto: _, src: origin) => emit selected(suffix: suffix, src: origin, dst: dst, amount: amount)
    }
}"#;
    let blueprint = parse_blueprint(source).unwrap();
    let extracted = blueprint.extract_manifest().unwrap();
    let program = blueprint.compile(&[]).unwrap();
    let linked = program.manifest("Main").unwrap();
    let body_start = source.find("template Picker").unwrap();
    for manifest in [&extracted, &linked] {
        let mut reads: Vec<_> = manifest
            .read_paths
            .iter()
            .filter(|read| read.span.start >= body_start)
            .map(|read| read.name.as_str())
            .collect();
        reads.sort_unstable();
        assert_eq!(reads, ["host.amount", "host.suffix"]);
        assert!(
            manifest
                .actions
                .iter()
                .any(|action| action.name == "host.selected" && action.span.start >= body_start)
        );
    }

    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let amount = store.path("host.amount");
    let suffix = store.path("host.suffix");
    assert!(store.set(amount, 7_i64.into()));
    assert!(store.set(suffix, "done".into()));
    let mount = program
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap();
    let pick = tree.find_by_key(mount.root(), "pick").unwrap();
    assert!(tree.trigger(pick, &EventKind::Click, ChangeSource::Programmatic));
    let actions: Vec<_> = store
        .publish_frame(&mut tree, [])
        .unwrap()
        .into_actions()
        .collect();
    let [
        UiAction::Trigger {
            action,
            payload: Some(payload),
            ..
        },
    ] = actions.as_slice()
    else {
        panic!("{actions:?}");
    };
    assert_eq!(
        store.action_interner().resolve(*action),
        Some("host.selected")
    );
    assert_eq!(
        *payload,
        fields([
            ("src", "source".into()),
            ("dst", "destination".into()),
            ("amount", 7_i64.into()),
            ("suffix", "done".into()),
        ])
    );
    assert!(
        store
            .inspect_paths(usize::MAX)
            .all(|(_, name, _)| !name.ends_with(":_"))
    );
}

fn named_input() -> TagDescriptor {
    let mut descriptor =
        CustomTagSpec::new("named_input", &[]).descriptor("test", 1, "test.named_input");
    descriptor.events.push(EventDescriptor {
        key: "select".into(),
        owner: "root".into(),
        payload: PayloadDescriptor::Fields {
            fields: vec![
                NamedPayloadField {
                    name: "auto".into(),
                    kind: "Bool".into(),
                    nullable: false,
                },
                NamedPayloadField {
                    name: "row".into(),
                    kind: "u64".into(),
                    nullable: false,
                },
            ],
        },
    });
    descriptor
}

#[test]
fn descriptor_event_validates_the_snapshot_before_projecting_bound_fields() {
    let source = r#"@fret(1)
action selected(u64)
template Main {
    named_input { key: "input"; on select(row) => emit selected(row) }
}"#;
    let tag = CustomTagSpec::new("named_input", &[]).with_authoring_descriptor(named_input);
    let program = parse_blueprint(source).unwrap().compile(&[tag]).unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mount = program
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap();
    let node = tree.find_by_key(mount.root(), "input").unwrap();
    let event = EventKind::named("select");
    let route = mount.event_route(&tree, node, &event).unwrap();
    for (payload, accepted) in [
        (fields([("row", u64::MAX.into())]), false),
        (
            fields([("row", u64::MAX.into()), ("auto", false.into())]),
            true,
        ),
    ] {
        let tx = TransactionId::allocate();
        let surface = tree.surface_origin(mount.root());
        assert!(route.dispatch(
            &mut tree,
            node,
            node,
            &event,
            fret_core::input::AuthoredEventInput {
                source_kind: ChangeSource::Programmatic,
                seat: SeatId::PRIMARY,
                surface,
                tx,
                point: None,
                command_context: None,
                payload: Some(payload),
            },
        ));
        let actions: Vec<_> = store
            .publish_frame(&mut tree, [])
            .unwrap()
            .into_actions()
            .collect();
        if accepted {
            assert!(matches!(actions.as_slice(), [UiAction::Trigger {
                payload: Some(UiValue::U64(u64::MAX)), tx: actual, ..
            }] if *actual == tx));
        } else {
            assert!(actions.is_empty());
        }
    }
}

#[test]
fn discarded_event_fields_still_require_the_complete_snapshot() {
    let tag = CustomTagSpec::new("named_input", &[]).with_authoring_descriptor(named_input);
    let program = parse_blueprint(
        r#"@fret(1)
action ping()
template Main { named_input { key: "input"; on select(row: _) => emit ping() } }
"#,
    )
    .unwrap()
    .compile(&[tag])
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mount = program
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap();
    let node = tree.find_by_key(mount.root(), "input").unwrap();
    let event = EventKind::named("select");
    let route = mount.event_route(&tree, node, &event).unwrap();
    let surface = tree.surface_origin(mount.root());
    for (payload, expected) in [
        (fields([("row", 9_u64.into())]), 0),
        (fields([("row", 9_u64.into()), ("auto", true.into())]), 1),
    ] {
        assert!(route.dispatch(
            &mut tree,
            node,
            node,
            &event,
            fret_core::input::AuthoredEventInput {
                source_kind: ChangeSource::Programmatic,
                seat: SeatId::PRIMARY,
                surface,
                tx: TransactionId::allocate(),
                point: None,
                command_context: None,
                payload: Some(payload),
            }
        ));
        assert_eq!(
            store
                .publish_frame(&mut tree, [])
                .unwrap()
                .into_actions()
                .count(),
            expected
        );
    }
}

#[test]
fn handler_fields_shadow_action_aliases() {
    let source = r#"@fret(1)
action save() = "host.save"
action relay(Int)
template Picker {
    event choose(save: Int)
    button { key: "picker"; on click => emit self::choose(save: 7) }
}
template Main { Picker() { on choose(save) => emit relay(save) } }
"#;
    let module = parse_blueprint(source).unwrap().compile(&[]).unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mount = module
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap();
    let button = tree.find_by_key(mount.root(), "picker").unwrap();
    assert!(tree.set_focus_for_seat(mount.root(), SeatId::PRIMARY, button));
    let _ = tree.dispatch(
        mount.root(),
        InputEvent::Confirm {
            seat: SeatId::PRIMARY,
            device: fret_core::ActiveInputDevice::Keyboard,
        },
        Default::default(),
    );
    assert!(
        matches!(store.publish_frame(&mut tree, []).unwrap().into_actions().collect::<Vec<_>>().as_slice(),
        [UiAction::Trigger { action, payload: Some(UiValue::I64(7)), .. }]
            if store.action_interner().resolve(*action) == Some("relay"))
    );
}

#[test]
fn dynamic_actions_validate_the_resolved_payload_shape_and_type() {
    let source = r#"@fret(1)
extern host_action: Action<Value>
action resize(value: Int)
action rename(String)
action accept(Object)
template Main { button { key: "invoke"; on click => emit (host_action)({ value: 1 }) } }
"#;
    let module = parse_blueprint(source).unwrap().compile(&[]).unwrap();
    for (target, expected) in [("resize", 0), ("rename", 0), ("accept", 1)] {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let action = store.path("host_action");
        assert!(store.set(action, UiValue::from(target)));
        let mount = module
            .mount(&mut tree, &mut store, "Main", MountOptions::default())
            .unwrap();
        let button = tree.find_by_key(mount.root(), "invoke").unwrap();
        assert!(tree.set_focus_for_seat(mount.root(), SeatId::PRIMARY, button));
        let _ = tree.dispatch(
            mount.root(),
            InputEvent::Confirm {
                seat: SeatId::PRIMARY,
                device: fret_core::ActiveInputDevice::Keyboard,
            },
            Default::default(),
        );
        assert_eq!(
            store
                .publish_frame(&mut tree, [])
                .unwrap()
                .into_actions()
                .count(),
            expected,
            "{target}"
        );
    }
}

#[test]
fn structural_match_retains_the_selected_component_across_arm_reordering() {
    let source = r#"@fret(1)
enum Choice { Empty, Label(String), Alias(String) }
extern selected: Choice
extern show: Bool
template Editor {
    param caption: String
    state draft: String = "initial"
    row {
        key: "editor"
        text { key: "caption"; value: caption }
        text_input { key: "input"; value <=> draft }
    }
}
template Main {
    match (selected, show) @key("selection") {
        (Choice::Label(label), true) | (Choice::Alias(label), true) => { Editor(caption: label) @key("editor-call") }
        (Choice::Empty, true) => @key("empty") { text("empty") }
        (_, false) => { text("hidden") }
    }
}"#;
    let program = parse_blueprint(source).unwrap().compile(&[]).unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let selected = store.path("selected");
    let show = store.path("show");
    assert!(store.set(selected, fields([("Label", "first".into())])));
    assert!(store.set(show, true.into()));
    let mut mount = program
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap();
    let input = tree.find_by_key(mount.root(), "input").unwrap();
    let caption = tree.find_by_key(mount.root(), "caption").unwrap();
    let editor = mount.instance(input).unwrap();
    assert!(tree.set_focus_for_seat(mount.root(), SeatId::PRIMARY, input));
    assert!(mount.set_local(&mut store, editor, "draft", "edited".into()));
    mount.flush(&mut tree, &mut store).unwrap();
    let _ = tree.dispatch(
        mount.root(),
        InputEvent::ImePreedit {
            text: "入力".into(),
            selection_utf16: None,
        },
        Default::default(),
    );
    let marked = tree.marked_range_utf16(input);
    assert!(marked.is_some());

    let updated = source.replace(
        r#"match (selected, show) @key("selection") {
        (Choice::Label(label), true) | (Choice::Alias(label), true) => { Editor(caption: label) @key("editor-call") }
        (Choice::Empty, true) => @key("empty") { text("empty") }
        (_, false) => { text("hidden") }"#,
        r#"match (selected, show) {
        @key("selection")
        (Choice::Empty, true) => { @key("empty"); text("empty") }
        (_, false) => { text("hidden") }
        (Choice::Alias(value), true) | (Choice::Label(value), true) => { Editor(caption: value) @key("editor-call") }"#,
    );
    let (declarations, _) = source.split_once("template Main").unwrap();
    let nested = format!(
        r#"{declarations}
template Main {{
    match (selected) @key("selection") {{
        Choice::Alias(value) | Choice::Label(value) => {{
            match (show) {{
                true => {{ Editor(caption: value) @key("editor-call") }}
                false => {{ text("hidden") }}
            }}
        }}
        Choice::Empty => {{ text("empty") }}
    }}
}}"#
    );
    for revision in [&updated, &nested, &updated] {
        patch_blueprint(
            &mut tree,
            &mut store,
            &mut mount,
            parse_blueprint(revision).unwrap(),
        )
        .unwrap();
        assert_eq!(tree.find_by_key(mount.root(), "input"), Some(input));
        assert_eq!(tree.focused_for_seat(SeatId::PRIMARY), Some(input));
        assert_eq!(tree.marked_range_utf16(input), marked);
        assert_eq!(mount.instance(input), Some(editor));
        assert_eq!(
            mount.get_local(&store, editor, "draft"),
            Some(&"edited".into())
        );
    }

    assert!(store.set(selected, fields([("Label", "second".into())])));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.kind(caption), Some(&NodeKind::Text("second".into())));

    assert!(store.set(selected, fields([("Alias", "third".into())])));
    mount.flush(&mut tree, &mut store).unwrap();
    let replacement = tree.find_by_key(mount.root(), "input").unwrap();
    let replacement_editor = mount.instance(replacement).unwrap();
    assert_ne!(replacement, input);
    assert_ne!(replacement_editor, editor);
    assert_eq!(
        mount.get_local(&store, replacement_editor, "draft"),
        Some(&"initial".into())
    );
    assert!(store.set(show, false.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert!(tree.find_by_key(mount.root(), "input").is_none());
}

#[test]
fn discards_and_bounded_directives_work_in_both_loop_positions() {
    for (suffix, head) in [("@bounded(max: 2)", ""), ("", "@bounded(max: 2)")] {
        let source = format!(
            r#"@fret(1)
extern entries: List<Int>
action ping()
template Source {{
    event select(Int)
    button {{ key: "dispatch"; on click => emit self::select(42) }}
}}
template Main {{
    let _ = 12
    let _ = 14
    for entry, _ in (entries) key (entry.self) {suffix} {{
        {head}
        text("entry")
    }}
    Source() {{ on select(_) => emit ping() }}
}}"#
        );
        let blueprint = parse_blueprint(&source).unwrap();
        let manifest = blueprint.extract_manifest().unwrap();
        let loop_start = source.find("for entry").unwrap();
        assert!(
            manifest
                .read_paths
                .iter()
                .all(|read| read.name == "entries")
        );
        assert!(
            manifest
                .read_paths
                .iter()
                .any(|read| read.span.start >= loop_start)
        );
        let program = blueprint.compile(&[]).unwrap();
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let entries = store.path("entries");
        assert!(store.set(entries, UiValue::from(vec![1_i64.into(), 2_i64.into()])));
        let mount = program
            .mount(&mut tree, &mut store, "Main", MountOptions::default())
            .unwrap();
        assert_eq!(tree.children(mount.root()).len(), 3);
        let button = tree.find_by_key(mount.root(), "dispatch").unwrap();
        assert!(tree.trigger(button, &EventKind::Click, ChangeSource::Programmatic));
        let actions: Vec<_> = store
            .publish_frame(&mut tree, [])
            .unwrap()
            .into_actions()
            .collect();
        let [
            UiAction::Trigger {
                action,
                payload: None,
                ..
            },
        ] = actions.as_slice()
        else {
            panic!("{actions:?}");
        };
        assert_eq!(store.action_interner().resolve(*action), Some("ping"));
        assert!(
            store
                .inspect_paths(usize::MAX)
                .all(|(_, name, _)| !name.ends_with(":_"))
        );

        let mut over_budget = DataStore::new();
        let entries = over_budget.path("entries");
        assert!(over_budget.set(
            entries,
            UiValue::List([1_i64.into(), 2_i64.into(), 3_i64.into()].into()),
        ));
        let error = program
            .mount(
                &mut UiTree::new(),
                &mut over_budget,
                "Main",
                MountOptions::default(),
            )
            .unwrap_err();
        assert!(error.message.contains("@bounded maximum"), "{error:?}");
    }
}

fn viewport_descriptor() -> TagDescriptor {
    let mut descriptor = CustomTagSpec::new("viewport", &[]).descriptor("test", 1, "test.viewport");
    descriptor.adapters.push(AdapterDescriptor {
        id: "rows".into(),
        viewport: "root".into(),
        topology: AdapterTopology::Fixed,
        capacity: 2,
        dimensions: 1,
        row_type: Some("Int".into()),
        cell_type: None,
        writable_fields: Default::default(),
        reset: "test.reset".into(),
        lease: "test.lease".into(),
    });
    descriptor
}

#[test]
fn eager_loop_keys_do_not_require_storing_discarded_binders() {
    let source = r#"@fret(1)
struct Row { id: RowKey }
const rows: List<Row> = [{id: "a"}, {id: "b"}]
template Main {
    box {
        key: "container"
        for _, _ in (rows) key (id) @bounded(max: 2) { text("entry") }
    }
}
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mount = parse_blueprint(source)
        .unwrap()
        .compile(&[])
        .unwrap()
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap();
    let container = tree.find_by_key(mount.root(), "container").unwrap();
    assert_eq!(tree.children(container).len(), 2);
    assert!(
        store
            .inspect_paths(usize::MAX)
            .all(|(_, name, _)| !matches!(name, "_" | "rows"))
    );
}

#[test]
fn virtual_loops_can_discard_both_the_item_and_index() {
    let source = r#"@fret(1)
template Main {
    box {
        key: "viewport"
        for _, _ {
            @virtual(adapter: "rows", capacity: 2)
            text("entry")
        }
    }
}"#;
    let tag = CustomTagSpec::new("viewport", &[]).with_authoring_descriptor(viewport_descriptor);
    let program = parse_blueprint(source).unwrap().compile(&[tag]).unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut adapters = VirtualAdapters::default();
    let rows = vec![
        (ValueKey::U64(1), 1_i64.into()),
        (ValueKey::U64(2), 2_i64.into()),
    ];
    let snapshot =
        VirtualAdapterSnapshot::new(1, 1, rows, 0..2, VirtualRowSize::Fixed(18.0)).unwrap();
    adapters.insert("rows", snapshot).unwrap();
    let mount = program
        .mount_with_virtual_adapters(
            &mut tree,
            &mut store,
            "Main",
            MountOptions::default(),
            adapters,
        )
        .unwrap();
    let viewport = tree.find_by_key(mount.root(), "viewport").unwrap();
    assert_eq!(tree.children(viewport).len(), 2);
    assert!(
        store
            .inspect_paths(usize::MAX)
            .all(|(_, name, _)| !name.ends_with(":_"))
    );
}

#[test]
fn slot_output_uses_the_selected_product_arm_and_its_bindings() {
    let source = r#"@fret(1)
extern ready: Bool
template Main {
    text(f"{slot_has_output("body") ? "present" : "absent"}") { key: "probe" }
    match (ready, true) {
        (can_project, true) => {
            let visible = can_project
            if (visible) { slot body { text("Fallback") { key: "fallback" } } }
        }
        _ => {}
    }
}
"#;
    let mut store = DataStore::new();
    let ready = store.path("ready");
    assert!(store.set(ready, false.into()));
    let mut tree = UiTree::new();
    let mut mount = parse_blueprint(source)
        .unwrap()
        .compile(&[])
        .unwrap()
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap();
    let root = mount.root();
    let probe = tree.find_by_key(root, "probe").unwrap();
    assert_eq!(tree.kind(probe), Some(&NodeKind::Text("absent".into())));
    assert!(tree.find_by_key(root, "fallback").is_none());
    assert!(store.set(ready, true.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.kind(probe), Some(&NodeKind::Text("present".into())));
    assert!(tree.find_by_key(root, "fallback").is_some());
}

#[test]
fn a_projected_slot_can_match_its_aliased_export() {
    let source = r#"@fret(1)
template Main {
    Picker() {
        slot body(value: selected) {
            match (selected, true) {
                (true, _) => { text("selected") { key: "status" } }
                (false, _) => { text("unselected") }
            }
        }
    }
}
template Picker {
    let enabled = true
    slot body(value: enabled)
}
"#;
    let program = parse_blueprint(source).unwrap().compile(&[]).unwrap();
    let mut tree = UiTree::new();
    let mount = program
        .mount(
            &mut tree,
            &mut DataStore::new(),
            "Main",
            MountOptions::default(),
        )
        .unwrap();
    let status = tree.find_by_key(mount.root(), "status").unwrap();
    assert_eq!(tree.kind(status), Some(&NodeKind::Text("selected".into())));
}

#[test]
fn sibling_matches_keep_distinct_sites_when_their_products_agree() {
    let source = r#"@fret(1)
extern a: Bool
extern b: Bool
template Main {
    row { key: "owner"
        match (a) {
            true => { match (b) { true => { box { key: "leaf" } }; false => {} } }
            false => {}
        }
        match (a, b) { (true, true) => { box { key: "leaf" } }; _ => {} }
    }
}
"#;
    let program = parse_blueprint(source).unwrap().compile(&[]).unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    for name in ["a", "b"] {
        let path = store.path(name);
        assert!(store.set(path, true.into()));
    }
    let mount = program
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap();
    let owner = tree.find_by_key(mount.root(), "owner").unwrap();
    assert_eq!(tree.children(owner).len(), 2);
}

#[test]
fn source_and_manifest_reject_invalid_handler_patterns_and_named_calls() {
    for operation in [
        "match (condition, condition) { (true, true) => emit save(value: 1) }",
        "match (condition, condition) { (true, _) => emit save(value: 1); (_, true) => emit save(value: 2); _ => emit positional(0) }",
        "match (condition, condition) { _ => emit save(value: 1); (true, true) => emit save(value: 2) }",
        "match (condition, condition) { bound => emit save(value: 1) }",
        "match (condition, condition) { (true, false, true) => emit save(value: 1); _ => emit save(value: 2) }",
        "match (condition) { (true) => emit save(value: 1); _ => emit save(value: 2) }",
        "emit save(1)",
        "emit save({value: 1})",
        "emit positional(value: 1)",
        "emit save()",
        "emit save(wrong: 1)",
        "emit save(value: 1, value: 2)",
    ] {
        let source = format!(
            r#"@fret(1)
extern condition: Bool
action save(value: Int)
action positional(Int)
template Main {{ button {{ on click => {{ {operation} }} }} }}"#
        );
        assert!(
            parse_blueprint(&source)
                .and_then(|blueprint| blueprint.extract_manifest())
                .is_err(),
            "{operation}"
        );
        assert!(
            parse_blueprint(&source)
                .and_then(|blueprint| blueprint.compile(&[]))
                .is_err(),
            "{operation}"
        );
    }
}

#[test]
fn source_and_manifest_reject_writes_to_handler_captures() {
    for operations in [
        "match (true) { captured => set captured = false }",
        "let captured = true; set captured = false",
    ] {
        let source =
            format!("@fret(1)\ntemplate Main {{ button {{ on click => {{ {operations} }} }} }}");
        let blueprint = parse_blueprint(&source).unwrap();
        assert!(
            blueprint
                .extract_manifest()
                .unwrap_err()
                .message
                .contains("event capture is read-only")
        );
        assert!(
            blueprint
                .compile(&[])
                .unwrap_err()
                .message
                .contains("event capture is read-only")
        );
    }
}
