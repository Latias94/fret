use std::collections::BTreeMap;

use fret_core::{
    ChangeSource, EventKind, InputEvent, SeatId, TransactionId, UiTree, layout::DisplayMode,
};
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
fn event_reachability_reuses_forwarding_paths_and_matches_executor_depth() {
    use std::fmt::Write as _;

    let mut source = String::from(
        "@fret(1)\nextern branch: Bool\naction delivered()\n\
         component Relay0() {\n    event forward()\n    button {\n\
         on click => emit self::forward()\n    }\n}\n",
    );
    for index in 1..24 {
        writeln!(
            source,
            "component Relay{index}() {{\n    event forward()\n    Relay{} {{\n\
             on forward => {{\n    if branch {{ emit self::forward() }}\n\
             else {{ emit self::forward() }}\n    }}\n    }}\n}}",
            index - 1
        )
        .unwrap();
    }
    let nested = format!(
        "{}emit delivered(){}",
        "if branch {\n".repeat(50),
        "\n}".repeat(50),
    );
    writeln!(
        source,
        "export component Main() {{\n col &body {{\n\
         Relay23 {{ on forward => {{ if false {{ emit delivered() }} }} }}\n\
         button &deep {{ on click => {{ {nested} }} }}\n }}\n}}"
    )
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let branch = store.path("branch");
    assert!(store.set(branch, true.into()));
    let mut mount = parse_blueprint(&source)
        .unwrap()
        .compile(&[])
        .unwrap()
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap();
    let relay = tree.children(mount.named_node("body").unwrap())[0];
    let deep = mount.named_node("deep").unwrap();
    assert!(!store.has_deliverable_event(&tree, relay, &EventKind::Click));
    assert!(store.has_deliverable_event(&tree, deep, &EventKind::Click));
    assert!(tree.trigger(deep, &EventKind::Click, ChangeSource::Programmatic));
    let actions: Vec<_> = store
        .publish_frame(&mut tree, [&mut mount])
        .unwrap()
        .into_actions()
        .collect();
    assert!(
        matches!(actions.as_slice(), [UiAction::Trigger { action, payload: None, .. }]
        if store.action_interner().resolve(*action) == Some("delivered"))
    );
}

#[test]
fn handler_match_reads_staged_values_and_isolates_a_faulting_emit() {
    let source = r#"@fret(1)
extern readonly divisor: Int = "host.divisor"
action report(value: Int, observed: Int) = "host.report"
enum Phase { Idle, Active(Int), Done }
export component Main() {
    state phase: Phase = .Idle
    state count: Int = 0
    out clicks: Int = count
    out finished: Bool = phase == .Done
    button &run {
        on click => {
            set phase = .Active(count + 2)
            match (phase, count) {
                (.Active(payload), previous) => {
                    set count = count + 1
                    match payload {
                        captured => emit report(observed: count, value: captured + previous)
                    }
                    let _ = 4
                    emit report(value: 3 % divisor, observed: count)
                    set phase = .Done
                }
                _ => {}
            }
        }
    }
}"#;
    let program = parse_blueprint(source).unwrap().compile(&[]).unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let divisor = store.path("host.divisor");
    assert!(store.set(divisor, 1_i64.into()));
    let mut mount = program
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap();
    let run = mount.named_node("run").unwrap();
    assert_eq!(mount.output("clicks"), Some(&0_i64.into()));
    assert_eq!(mount.output("finished"), Some(&false.into()));
    let checkpoint = store.action_interner().checkpoint();

    for (denominator, count, expected_values) in [(0, 1, vec![2]), (2, 2, vec![4, 1])] {
        assert!(store.set(divisor, UiValue::I64(denominator)));
        assert!(tree.trigger(run, &EventKind::Click, ChangeSource::Programmatic));
        let actions: Vec<_> = store
            .publish_frame(&mut tree, [&mut mount])
            .unwrap()
            .into_actions()
            .collect();
        assert_eq!(actions.len(), expected_values.len(), "{actions:?}");
        for (action, expected) in actions.iter().zip(expected_values) {
            let UiAction::Trigger {
                action,
                payload: Some(payload),
                ..
            } = action
            else {
                panic!("{action:?}");
            };
            assert_eq!(
                store.action_interner().resolve(*action),
                Some("host.report")
            );
            assert_eq!(
                *payload,
                fields([
                    ("value", UiValue::I64(expected)),
                    ("observed", UiValue::I64(count))
                ])
            );
        }
        assert_eq!(mount.output("clicks"), Some(&UiValue::I64(count)));
        assert_eq!(mount.output("finished"), Some(&true.into()));
        assert_eq!(store.action_interner().checkpoint(), checkpoint);
    }
    assert!(
        store
            .inspect_paths(usize::MAX)
            .all(|(_, name, _)| !name.ends_with(":_"))
    );
}

#[test]
fn a_secret_second_scrutinee_cannot_gate_a_public_action() {
    let source = r#"@fret(1)
extern readonly gate: Bool
action ping()
export component Main() {
    button &run {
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
    let mut mount = program
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap();
    let run = mount.named_node("run").unwrap();
    assert!(tree.trigger(run, &EventKind::Click, ChangeSource::Programmatic));
    assert_eq!(
        store
            .publish_frame(&mut tree, [&mut mount])
            .unwrap()
            .actions
            .len(),
        1
    );
    assert!(store.set_privacy(gate, PathPrivacy::Secret));
    assert!(tree.trigger(run, &EventKind::Click, ChangeSource::Programmatic));
    assert!(
        store
            .publish_frame(&mut tree, [&mut mount])
            .unwrap()
            .actions
            .is_empty()
    );
}

#[test]
fn named_component_payloads_bind_by_name_and_manifest_audits_each_argument() {
    let source = r#"@fret(1)
extern readonly amount: Int = "host.amount"
extern readonly suffix: String = "host.suffix"
action selected(src: String, dst: String, amount: Int, suffix: String) = "host.selected"
component Picker() {
    event choose(src: String, dst: String, auto: Bool)
    button &pick { on click => emit self::choose(dst: "destination", auto: false, src: "source") }
}
export component Main() {
    Picker &pick() {
        on choose(dst: destination, auto: _, src: origin) => emit selected(suffix: suffix, src: origin, dst: destination, amount: amount)
    }
}"#;
    let blueprint = parse_blueprint(source).unwrap();
    let extracted = blueprint.extract_manifest().unwrap();
    let program = blueprint.compile(&[]).unwrap();
    let linked = program.manifest("Main").unwrap();
    for manifest in [&extracted, &linked] {
        let mut reads: Vec<_> = manifest
            .read_paths
            .iter()
            .map(|read| read.name.as_str())
            .collect();
        reads.sort_unstable();
        assert_eq!(reads, ["host.amount", "host.suffix"]);
        assert!(
            manifest
                .actions
                .iter()
                .any(|action| action.name == "host.selected")
        );
    }

    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let amount = store.path("host.amount");
    let suffix = store.path("host.suffix");
    assert!(store.set(amount, 7_i64.into()));
    assert!(store.set(suffix, "done".into()));
    let mut mount = program
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap();
    let pick = mount.named_node("pick").unwrap();
    assert!(tree.trigger(pick, &EventKind::Click, ChangeSource::Programmatic));
    let actions: Vec<_> = store
        .publish_frame(&mut tree, [&mut mount])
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
component NamedInput() wraps headless::NamedInput {
    event select(auto: Bool, row: u64)
    named_input &input
}
export component Main() {
    NamedInput &input() { on select(row: selected_row, ...) => emit selected(selected_row) }
}"#;
    let tag = CustomTagSpec::new("named_input", &[]).with_authoring_descriptor(named_input);
    let program = parse_blueprint(source).unwrap().compile(&[tag]).unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = program
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap();
    let node = mount.named_node("input").unwrap();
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
            .publish_frame(&mut tree, [&mut mount])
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
component NamedInput() wraps headless::NamedInput {
    event select(auto: Bool, row: u64)
    named_input &input
}
export component Main() { NamedInput &input() { on select(row: _, ...) => emit ping() } }
"#,
    )
    .unwrap()
    .compile(&[tag])
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = program
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap();
    let node = mount.named_node("input").unwrap();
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
                .publish_frame(&mut tree, [&mut mount])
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
component Picker() {
    event choose(save: Int)
    button &picker { on click => emit self::choose(save: 7) }
}
export component Main() { Picker &picker() { on choose(save: save) => emit relay(save) } }
"#;
    let module = parse_blueprint(source).unwrap().compile(&[]).unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = module
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap();
    let button = mount.named_node("picker").unwrap();
    tree.set_control_focus_mode(button, Some(fret_core::FocusMode::All));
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
        matches!(store.publish_frame(&mut tree, [&mut mount]).unwrap().into_actions().collect::<Vec<_>>().as_slice(),
        [UiAction::Trigger { action, payload: Some(UiValue::I64(7)), .. }]
            if store.action_interner().resolve(*action) == Some("relay"))
    );
}

#[test]
fn static_actions_validate_payload_shape_and_type() {
    let source = r#"@fret(1)
struct Request { value: Int }
action resize(value: Int)
action rename(String)
action accept(Request)
export component Main() { button &invoke { on click => emit accept({ value: 1 }) } }
"#;
    for invalid in [
        "resize(value: \"one\")",
        "rename({ value: 1 })",
        "accept({})",
    ] {
        let wrong = source.replace("accept({ value: 1 })", invalid);
        assert!(parse_blueprint(&wrong).is_err(), "{invalid}");
    }
    let module = parse_blueprint(source).unwrap().compile(&[]).unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = module
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap();
    let button = mount.named_node("invoke").unwrap();
    tree.set_control_focus_mode(button, Some(fret_core::FocusMode::All));
    assert!(tree.set_focus_for_seat(mount.root(), SeatId::PRIMARY, button));
    let _ = tree.dispatch(
        mount.root(),
        InputEvent::Confirm {
            seat: SeatId::PRIMARY,
            device: fret_core::ActiveInputDevice::Keyboard,
        },
        Default::default(),
    );
    let actions: Vec<_> = store
        .publish_frame(&mut tree, [&mut mount])
        .unwrap()
        .into_actions()
        .collect();
    assert!(
        matches!(actions.as_slice(), [UiAction::Trigger { action, payload: Some(payload), .. }]
        if store.action_interner().resolve(*action) == Some("accept") && *payload == fields([("value", 1_i64.into())]))
    );
}

#[test]
fn structural_match_retains_the_selected_component_across_arm_reordering() {
    let declarations = r#"@fret(1)
enum Choice { Empty, Label(String), AlternateLabel(String), Alias(String) }
extern readonly caption: String
extern readonly alternate: Bool
extern readonly show: Bool
computed selected: Choice = alternate ? Choice::Alias(caption) : Choice::Label(caption)
component Editor(caption: String) {
    state draft: String = "initial"
    row &editor {
        text &caption(caption)
        text &draft_label(draft)
        text_input &input(value <=> draft)
        button &edit { on click => set draft = "edited" }
    }
}
"#;
    let original = r#"export component Main() {
    match (selected, show) {
        (.Label(label), true) | (.AlternateLabel(label), true) => { Editor &editor_call(caption: label) }
        (.Alias(label), true) => { Editor &alias_call(caption: label) }
        (.Empty, true) => { text("empty") }
        (_, false) => { text("hidden") }
    }
}"#;
    let updated = r#"export component Main() {
    match (selected, show) {
        (.Empty, true) => { text("empty") }
        (_, false) => { text("hidden") }
        (.Alias(value), true) => { Editor &alias_call(caption: value) }
        (.AlternateLabel(value), true) | (.Label(value), true) => { Editor &editor_call(caption: value) }
    }
}"#;
    let program = parse_blueprint(&format!("{declarations}{original}"))
        .unwrap()
        .compile(&[])
        .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let caption_path = store.path("caption");
    let alternate = store.path("alternate");
    let show = store.path("show");
    assert!(store.set(caption_path, "first".into()));
    assert!(store.set(alternate, false.into()));
    assert!(store.set(show, true.into()));
    let mut mount = program
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap();
    let editor = mount.named_node("editor_call").expect("selected editor");
    let controls = |tree: &UiTree, node| {
        let [caption, draft, input, edit] = tree.children(node) else {
            panic!("expected editor controls")
        };
        (*caption, *draft, *input, *edit)
    };
    let (caption, draft, input, edit) = controls(&tree, editor);
    assert!(tree.trigger(edit, &EventKind::Click, ChangeSource::Programmatic));
    store.publish_frame(&mut tree, [&mut mount]).unwrap();
    assert_eq!(tree.text_content(draft).unwrap().as_str(), "edited");
    tree.set_control_focus_mode(input, Some(fret_core::FocusMode::All));
    assert!(tree.set_focus_for_seat(mount.root(), SeatId::PRIMARY, input));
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

    for revision in [updated, original, updated] {
        patch_blueprint(
            &mut tree,
            &mut store,
            &mut mount,
            parse_blueprint(&format!("{declarations}{revision}")).unwrap(),
        )
        .unwrap();
        assert_eq!(mount.named_node("editor_call"), Some(editor));
        assert_eq!(controls(&tree, editor), (caption, draft, input, edit));
        assert_eq!(tree.focused_for_seat(SeatId::PRIMARY), Some(input));
        assert_eq!(tree.marked_range_utf16(input), marked);
        assert_eq!(tree.text_content(draft).unwrap().as_str(), "edited");
    }
    assert!(store.set(caption_path, "second".into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.text_content(caption).unwrap().as_str(), "second");
    assert!(store.set(alternate, true.into()));
    assert!(store.set(caption_path, "third".into()));
    mount.flush(&mut tree, &mut store).unwrap();
    let replacement = mount.named_node("alias_call").unwrap();
    let (caption, draft, input_after, _) = controls(&tree, replacement);
    assert_ne!(input_after, input);
    assert!(tree.is_available(input_after));
    assert!(!tree.is_available(input));
    assert_eq!(tree.text_content(caption).unwrap().as_str(), "third");
    assert_eq!(tree.text_content(draft).unwrap().as_str(), "initial");
    assert!(store.set(show, false.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert!(tree.kind(replacement).is_none());
    assert!(mount.named_node("alias_call").is_none());
    assert!(!tree.is_available(input_after));
}

const BOUNDED_DIRECTIVES: [&str; 2] = ["@bounded(max: 2)", "\n        @bounded(max: 2)"];

fn bounded_loop_source(suffix: &str) -> String {
    format!(
        r#"@fret(1)
extern entries: List<Int>
const groups: List<Int> = [0]
action ping()
component Source() {{
    event select(Int)
    button &dispatch {{ on click => emit self::select(42) }}
}}
export component Main() {{
    let _ = 12
    let _ = 14
    for group in groups key group {{
        for entry, _ in entries key entry {suffix} {{
            text("entry")
        }}
    }}
    Source &dispatch() {{ on select(_) => emit ping() }}
}}"#
    )
}

#[test]
fn discards_in_bounded_loops_and_event_patterns_still_dispatch() {
    for suffix in BOUNDED_DIRECTIVES {
        let blueprint = parse_blueprint(&bounded_loop_source(suffix)).unwrap();
        let manifest = blueprint.extract_manifest().unwrap();
        assert_eq!(manifest.read_paths.len(), 1);
        assert_eq!(manifest.read_paths[0].name, "entries");
        let program = blueprint.compile(&[]).unwrap();
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let entries = store.path("entries");
        assert!(store.set(entries, UiValue::from(vec![1_i64.into(), 2_i64.into()])));
        let mut mount = program
            .mount(&mut tree, &mut store, "Main", MountOptions::default())
            .unwrap();
        assert_eq!(tree.children(mount.root()).len(), 3);
        let button = mount.named_node("dispatch").unwrap();
        assert!(tree.trigger(button, &EventKind::Click, ChangeSource::Programmatic));
        let actions: Vec<_> = store
            .publish_frame(&mut tree, [&mut mount])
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
    }
}

#[test]
fn bounded_loops_reject_an_over_budget_list_at_mount() {
    for suffix in BOUNDED_DIRECTIVES {
        let program = parse_blueprint(&bounded_loop_source(suffix))
            .unwrap()
            .compile(&[])
            .unwrap();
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
fn eager_loop_keys_preserve_rows_with_a_discarded_index() {
    let source = r#"@fret(1)
const rows: List<String> = ["a", "b"]
export component Main() {
    col &container {
        for entry, _ in rows key entry { text(entry) }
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
    let container = mount.named_node("container").unwrap();
    let labels: Vec<_> = tree
        .children(container)
        .iter()
        .map(|&node| tree.text_content(node).unwrap().as_str())
        .collect();
    assert_eq!(labels, ["a", "b"]);
    assert!(
        store
            .inspect_paths(usize::MAX)
            .all(|(_, name, _)| !matches!(name, "_" | "rows"))
    );
}

#[test]
fn virtual_loops_can_discard_both_the_item_and_index() {
    let source = r#"@fret(1)
extern readonly rows: VirtualAdapter<Int>
export component Main() {
    scroll_view &viewport(w: 100px, h: 36px) {
        for _, _ in @virtual(rows, extent: 18px, capacity: 2) {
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
    let viewport = mount.named_node("viewport").unwrap();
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
export component Main() {
    col &content {
        text(ready ? "present" : "absent")
        match (ready, true) {
            (can_project, true) => {
                let visible = can_project
                if visible { slot body { text("Fallback") } }
            }
            _ => {}
        }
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
    let content = mount.named_node("content").unwrap();
    let &[probe] = tree.children(content) else {
        panic!("expected only the probe")
    };
    assert_eq!(tree.text_content(probe).unwrap().as_str(), "absent");
    assert!(store.set(ready, true.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.text_content(probe).unwrap().as_str(), "present");
    let &[retained, fallback] = tree.children(content) else {
        panic!("expected the retained probe and the new fallback")
    };
    assert_eq!(retained, probe);
    assert_eq!(
        tree.style(fallback).unwrap().display_mode,
        DisplayMode::Auto
    );
    assert_eq!(tree.text_content(fallback).unwrap().as_str(), "Fallback");
}

#[test]
fn a_projected_slot_can_match_its_aliased_export() {
    let source = r#"@fret(1)
export component Main() {
    col &projected {
        Picker() {
            fill body(value: selected) {
                match (selected, true) {
                    (true, _) => { text("selected") }
                    (false, _) => { text("unselected") }
                }
            }
        }
    }
}
component Picker() {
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
    let projected = mount.named_node("projected").unwrap();
    let visible_labels: Vec<_> = tree
        .children(projected)
        .iter()
        .filter(|&&node| tree.style(node).unwrap().display_mode != DisplayMode::None)
        .map(|&node| tree.text_content(node).unwrap().as_str())
        .collect();
    assert_eq!(visible_labels, ["selected"]);
}

#[test]
fn sibling_matches_keep_distinct_sites_when_their_products_agree() {
    let source = r#"@fret(1)
extern readonly a: Bool
extern readonly b: Bool
export component Main() {
    row &owner {
        match (a) {
            true => { match (b) { true => { row }; false => {} } }
            false => {}
        }
        match (a, b) { (true, true) => { row }; _ => {} }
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
    let mut mount = program
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap();
    let owner = mount.named_node("owner").unwrap();
    let &[first, second] = tree.children(owner) else {
        panic!("expected a row from each match");
    };
    assert_ne!(first, second);
    let b = store.find_path("b").unwrap();
    assert!([first, second].into_iter().all(|id| tree.is_available(id)));
    assert!(store.set(b, false.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert!(tree.children(owner).is_empty());
    assert!(
        [first, second]
            .into_iter()
            .all(|id| tree.kind(id).is_none())
    );
    assert!(store.set(b, true.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    let &[left, right] = tree.children(owner) else {
        panic!("expected both matches to remount their rows");
    };
    assert_ne!(left, right);
    assert!([left, right].into_iter().all(|id| tree.is_available(id)));
}

#[test]
fn source_and_manifest_reject_invalid_handler_patterns_and_named_calls() {
    for operation in [
        "match (condition, condition) { (true, true) => emit save(value: 1) }",
        "match (condition, condition) { (true, false, true) => emit save(value: 1); _ => emit save(value: 2) }",
        "match (condition) { (true) => emit save(value: 1); _ => emit save(value: 2) }",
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
export component Main() {{ button {{ on click => {{ {operation} }} }} }}"#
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
        let source = format!(
            "@fret(1)\nexport component Main() {{ button {{ on click => {{ {operations} }} }} }}"
        );
        let error = parse_blueprint(&source).unwrap_err();
        assert!(
            error.message.contains("E407") && error.message.contains("read-only"),
            "{error}"
        );
    }
}
