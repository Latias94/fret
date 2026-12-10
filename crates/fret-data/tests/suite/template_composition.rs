use fret_core::{
    ChangeSource, EditMode, EditPhase, EventKind, NodeKind, UiAction, UiTree, layout::Length,
};
use fret_data::{
    DataStore, UiValue,
    blueprint::parse_blueprint,
    patch::{CustomTagSpec, MountOptions, mount_blueprint},
    schema::{ControlPortSpec, PortDomainSpec, PortKind, PropSpec, PropType},
};

#[test]
fn numeric_edit_ports_validate_strict_and_forwarded_write_domains() {
    const NUMBER: ControlPortSpec = ControlPortSpec::value(PortKind::Number);
    const TAGS: &[CustomTagSpec] = &[CustomTagSpec::new("drag_number", &[])
        .with_properties(&[
            NUMBER.value_properties()[0],
            NUMBER.value_properties()[1],
            PropSpec::new("integer", PropType::Bool),
            PropSpec::new("allow-empty", PropType::Bool),
        ])
        .with_control_metadata(&[NUMBER], &[])
        .with_port_domains(&[PortDomainSpec::new("value")
            .with_integer_prop("integer")
            .with_nullable_prop("allow-empty")])];
    let direct = "drag_number { value <=> amount; @flags }";
    let wrapper = r#"
        template Inner {
            param inout input: Number? = null
            drag_number { value <=>? input; @flags }
        }
        template Outer {
            param inout value: Number? = null
            Inner(input <=>? value)
        }
    "#;
    for (kind, flags, accepted) in [
        ("Int", "", false),
        ("Int", "integer: true;", true),
        ("Number", "", true),
        ("Number", "allow-empty: true;", false),
        ("Number?", "allow-empty: true;", true),
    ] {
        for (templates, body) in [("", direct), (wrapper, "Outer(value <=> amount)")] {
            let source = format!(
                "@fret(1)\nstate amount: {kind} = 2\n{templates}\ntemplate Main {{ {body} }}"
            )
            .replace("@flags", flags);
            let result = parse_blueprint(&source).unwrap().compile(TAGS);
            if accepted {
                let program = result.unwrap();
                program
                    .mount(
                        &mut UiTree::new(),
                        &mut DataStore::new(),
                        "Main",
                        MountOptions::default(),
                    )
                    .unwrap();
            } else {
                let error = result.unwrap_err();
                assert!(error.message.contains("two-way write domain"), "{error}");
            }
        }
    }

    let error = parse_blueprint(
        r#"@fret(1)
        template ReadOnly {
            param width: Length = 8px
            drag_number { value <=>? width }
        }
        template Main { ReadOnly() }"#,
    )
    .unwrap()
    .compile(TAGS)
    .unwrap_err();
    assert!(
        error.message.contains("`drag_number` property `value`")
            && error.message.contains("length"),
        "{error}"
    );
}

#[test]
fn a_forwarded_value_port_preserves_typed_row_keys() {
    const PICK: ControlPortSpec = ControlPortSpec::value(PortKind::Value);
    const TAGS: &[CustomTagSpec] = &[CustomTagSpec::new("picker", &[])
        .with_properties(&PICK.value_properties())
        .with_control_metadata(&[PICK], &[])];
    let program = parse_blueprint(
        r#"@fret(1)
        state selected: RowKey? = 1
        template Picker {
            param inout selected: RowKey? = null
            picker { value <=>? selected }
        }
        template Main { Picker(selected <=> selected) }
        "#,
    )
    .unwrap()
    .compile(TAGS)
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = program
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap();
    let picker = tree.children(mount.root())[0];
    let path = mount.write_binding(picker, "value").unwrap().path;
    assert_eq!(
        mount.active_prop(&store, picker, "value"),
        Some(UiValue::I64(1))
    );
    let selected = UiValue::U64(u64::MAX);
    tree.emit_path_edit(
        picker,
        path,
        EditMode::Absolute(selected.clone()),
        EditPhase::Commit,
        ChangeSource::Programmatic,
    );
    assert!(
        store
            .publish_frame(&mut tree, [])
            .unwrap()
            .actions
            .is_empty()
    );
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(mount.active_prop(&store, picker, "value"), Some(selected));
}

fn mount(source: &str) -> (UiTree, DataStore, fret_data::patch::MountedBlueprint) {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mount = mount_blueprint(
        &mut tree,
        &mut store,
        parse_blueprint(source).unwrap(),
        "Main",
        None,
    )
    .unwrap();
    (tree, store, mount)
}

#[test]
fn parameter_names_with_underscores_are_distinct_from_subtraction() {
    let (tree, _, mount) = mount(
        r#"
        @fret(1)

        template Row {
            param row_template: String = "DefaultRow"
            param row: Int = 42
            param template: Int = 12
            text &name {
                key: "name"
                value: row_template
            }
            box &spaced {
                key: "spaced"
                width: row - template
            }
        }
        template Arithmetic {
            param row: Int = 44
            param template: Int = 12
            box &unspaced {
                key: "unspaced"
                width: row-template
            }
        }
        template Main {
            Row(row_template: "CustomRow")
            Arithmetic()
        }
        "#,
    );
    let name = tree.find_by_key(mount.root(), "name").unwrap();
    assert_eq!(tree.kind(name), Some(&NodeKind::Text("CustomRow".into())));
    for (id, width) in [("spaced", 30.0), ("unspaced", 32.0)] {
        let node = tree.find_by_key(mount.root(), id).unwrap();
        assert_eq!(tree.style(node).unwrap().width, Length::Px(width));
    }
}

#[test]
fn placement_metrics_are_not_writable_routes() {
    let source = r#"
        @fret(1)

        template Main {
            param available_width: Int = 100
            text_input {
                value <=> $(self.available-width)
            }
        }
        "#;
    let error = parse_blueprint(source).unwrap_err();
    assert!(source[error.span.start..].starts_with("$(self.available-width)"));
}

#[test]
fn caller_handlers_link_to_the_templates_declared_events() {
    let source = r#"@fret(1)
action acknowledge()
template Child {
    event confirm()
    button("Confirm")
}
template Main { Child { on confirm => emit acknowledge() } }
"#;
    parse_blueprint(source).unwrap().compile(&[]).unwrap();
    for (source, diagnostic) in [
        (
            source.replace("on confirm", "on click"),
            "unknown template event `click`",
        ),
        (
            source.replace("event confirm()", "event confirm(); event confirm()"),
            "duplicate template event",
        ),
    ] {
        let error = parse_blueprint(&source).unwrap().compile(&[]).unwrap_err();
        assert!(error.message.contains(diagnostic), "{error}");
    }
}

#[test]
fn wrappers_accumulate_classes_and_forward_ordered_handlers() {
    let (mut tree, mut store, mut mount) = mount(
        r#"
        @fret(1)

        action leaf() = "leaf"
        action middle() = "middle"
        action outer() = "outer"
        state variant: "outer" | "other" = "outer"
        style (.outer.middle.leaf) {
            width: 93px
        }
        style (.other.middle.leaf) {
            width: 94px
        }
        template Leaf {
            event activate()
            param variant: "outer" | "other"
            forward root: Props<Paint>
            button ...root {
                value: "Run"
                class: f"leaf {variant}"
                on click => {
                    emit leaf()
                    emit self::activate()
                }
            }
        }
        template Wrapper {
            event activate()
            param variant: "outer" | "other"
            Leaf(variant: variant) {
                root { class: "middle" }
                on activate => {
                    emit middle()
                    emit self::activate()
                }
            }
        }
        template Main {
            Wrapper(variant: variant) {
                on activate => emit outer()
            }
        }
        "#,
    );
    let [button]: [_; 1] = tree.children(mount.root()).try_into().unwrap();
    assert_eq!(tree.style(button).unwrap().width, Length::Px(93.0));
    let variant = store
        .find_path(&mount.namespace().qualify("variant"))
        .unwrap();
    assert!(store.set(variant, "other".into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.style(button).unwrap().width, Length::Px(94.0));
    assert!(tree.trigger(button, &EventKind::Click, ChangeSource::Programmatic));
    let actions = store
        .publish_frame(&mut tree, [])
        .unwrap()
        .into_actions()
        .collect::<Vec<_>>();
    let names: Vec<_> = actions
        .iter()
        .filter_map(|action| match action {
            UiAction::Trigger { action, .. } => store.action_interner().resolve(*action),
            _ => None,
        })
        .collect();
    assert_eq!(names, ["leaf", "middle", "outer"]);
}

#[test]
fn forwarded_event_block_keeps_all_effects_atomic() {
    use fret_core::EditMode;
    use fret_data::UiValue;

    let (mut tree, mut store, mounted) = mount(
        r#"
        @fret(1)

        action checked(List<u64>)
        action last() = "last"
        action snapshot(Value) = "snapshot"
        extern score: Int = "score"
        extern incoming: Value
        template Button {
            event activate()
            button("Run") { on click => emit self::activate() }
        }
        template Main {
            Button {
                on activate => {
                    emit snapshot(score)
                    emit write_intent(score, 7)
                    emit checked([incoming[0]])
                    emit last()
                }
            }
        }
        "#,
    );
    let score = store.path("score");
    let incoming = store.path("incoming");
    assert!(store.set(score, 3_i64.into()));
    let button = tree.children(mounted.root())[0];
    assert!(store.set(incoming, UiValue::List([].into())));
    assert!(tree.trigger(button, &EventKind::Click, ChangeSource::Programmatic));
    assert!(
        store
            .publish_frame(&mut tree, [])
            .unwrap()
            .actions
            .is_empty()
    );

    let valid = UiValue::List([UiValue::U64(8)].into());
    assert!(store.set(incoming, valid.clone()));
    assert!(tree.trigger(button, &EventKind::Click, ChangeSource::Programmatic));
    let actions = store
        .publish_frame(&mut tree, [])
        .unwrap()
        .into_actions()
        .collect::<Vec<_>>();
    let [
        UiAction::Trigger {
            action: snapshot,
            payload: Some(UiValue::I64(3)),
            tx: snapshot_tx,
            ..
        },
        UiAction::SetPath {
            path,
            mode: EditMode::Absolute(UiValue::I64(7)),
            tx: write_tx,
            ..
        },
        UiAction::Trigger {
            action: checked,
            payload: Some(payload),
            tx: checked_tx,
            ..
        },
        UiAction::Trigger {
            action: last,
            tx: last_tx,
            ..
        },
    ] = actions.as_slice()
    else {
        panic!("unexpected forwarded actions: {actions:?}");
    };
    assert_eq!(*path, score);
    assert_eq!(write_tx, snapshot_tx);
    assert_eq!(checked_tx, snapshot_tx);
    assert_eq!(snapshot_tx, last_tx);
    assert_eq!(store.action_interner().resolve(*snapshot), Some("snapshot"));
    assert_eq!(store.action_interner().resolve(*checked), Some("checked"));
    assert_eq!(payload, &valid);
    assert_eq!(store.action_interner().resolve(*last), Some("last"));
}

#[test]
fn manifest_traces_context_aliases_through_projected_slots_and_wrapper_calls() {
    let blueprint = parse_blueprint(
        r#"
        @fret(1)

        context shared: Int
        extern score: Int
        extern unrelated: Int
        template Edit {
            consume inout! shared as value
            button {
                value: "Run"
                on click => {
                    set value = value + 1
                }
            }
        }
        template Wrapper {
            Edit()
        }
        template Compound {
            param inout! target: Int
            provide shared <=> target
            box {
                box {
                    provide shared <=> unrelated
                    box
                }
                slot actions
            }
        }
        template Main {
            Compound(target <=> score) {
                slot actions {
                    Wrapper()
                }
            }
        }
        "#,
    )
    .unwrap();
    for manifest in [
        blueprint.extract_manifest().unwrap(),
        blueprint.compile(&[]).unwrap().manifest("Main").unwrap(),
    ] {
        let writes: Vec<_> = manifest
            .write_paths
            .iter()
            .map(|entry| entry.name.as_str())
            .collect();
        assert_eq!(writes, ["score"]);
        assert!(
            manifest
                .read_paths
                .iter()
                .any(|entry| entry.name == "score")
        );
        assert!(
            !manifest
                .read_paths
                .iter()
                .any(|entry| entry.name == "value")
        );
    }
}

#[test]
fn compile_checks_context_in_inactive_branches_and_projected_slots() {
    for body in [
        "if (false) { Reader }",
        "Card { slot actions { if (false) { Reader } } }",
    ] {
        let source = format!(
            r#"
@fret(1)

context missing: Bool
template Reader {{
    consume inout! missing as missing
    box
}}
template Card {{
    box {{
        box {{ provide missing: true; box }}
        slot actions
    }}
}}
template Main {{
    {body}
}}
            "#,
        );
        let error = parse_blueprint(&source).unwrap().compile(&[]).unwrap_err();
        assert!(
            error
                .message
                .contains("no writable lexical provider for `missing`")
        );
        assert!(source[error.span.start..].starts_with("consume inout! missing"));
        let valid = source.replace(
            "template Main {",
            "template Main { state backing: Bool = true; provide missing <=> backing;",
        );
        parse_blueprint(&valid).unwrap().compile(&[]).unwrap();
    }
}

#[test]
fn writable_context_aliases_keep_vector_component_access() {
    use fret_core::{CommitPolicy, EditMode, EditPhase, ValueEdit, value::VectorChannel};
    use fret_data::UiValue;

    let source = r#"
        @fret(1)

        context shared: Vec2
        extern position: Vec2 = "position"
        template Edit {
            consume inout! shared as point
            button {
                value: "Set"
                on click => {
                    emit write_intent(point.x, 7)
                }
            }
            text_input {
                value <=> point.x
            }
        }
        template Main {
            provide shared <=> position
            Edit()
        }
    "#;
    let (mut tree, mut store, mut mounted) = mount(source);
    let position = store.path("position");
    assert!(store.set(position, UiValue::Vec2([1.0, 2.0])));
    mounted.flush(&mut tree, &mut store).unwrap();
    let [button, field]: [_; 2] = tree.children(mounted.root()).try_into().unwrap();
    assert_eq!(tree.kind(field), Some(&NodeKind::Text("1".into())));
    let manifest = mounted.module().manifest("Main").unwrap();
    assert!(
        manifest
            .write_paths
            .iter()
            .any(|entry| { entry.name == "position" && entry.channel == Some(VectorChannel::X) })
    );
    assert!(
        !manifest
            .write_paths
            .iter()
            .any(|entry| entry.name.starts_with("point"))
    );
    assert!(tree.trigger(button, &EventKind::Click, ChangeSource::Programmatic));
    assert!(tree.edit_bound_value(
        field,
        "value",
        ValueEdit {
            mode: EditMode::Absolute(UiValue::F64(9.0)),
            phase: EditPhase::Commit,
            trigger: CommitPolicy::Change,
            source_kind: ChangeSource::Keyboard,
        }
    ));
    let actions = store
        .publish_frame(&mut tree, [])
        .unwrap()
        .into_actions()
        .collect::<Vec<_>>();
    assert_eq!(actions.len(), 2);
    let baseline = UiValue::Vec2([1.0, 2.0]);
    for (action, expected) in actions.iter().zip([7.0, 9.0]) {
        let UiAction::SetPath {
            path,
            channel: Some(channel),
            mode,
            ..
        } = action
        else {
            panic!("expected a component write: {action:?}");
        };
        assert_eq!((*path, *channel), (position, VectorChannel::X));
        assert!(store.set(position, UiValue::Vec2([1.0, 42.0])));
        let next = mode
            .apply_channel(*channel, &baseline, store.get(position).unwrap())
            .unwrap();
        assert_eq!(next, UiValue::Vec2([expected, 42.0]));
        assert!(store.set(position, next));
    }
}

#[test]
fn slot_exports_drive_projected_style_and_click_handlers() {
    let (mut tree, mut store, mut mount) = mount(
        r#"
        @fret(1)

        action child() = "child"
        action projected_call() = "projected_call"
        action slot_block() = "slot_block"
        action slot_inline() = "slot_inline"
        state size: Int = 18
        template Trigger {
            slot default(width: size)
        }
        template Button {
            event activate()
            param width: Int
            button {
                value: "Open"
                role: "button"
                aria-label: "Open dialog"
                width: width
                on click => {
                    emit child()
                    emit self::activate()
                }
            }
        }
        template Main {
            Trigger {
                slot default(width: control_width) {
                    Button(width: control_width) {
                        on activate => {
                            emit projected_call()
                            emit slot_inline()
                            emit slot_block()
                        }
                    }
                }
            }
        }
        "#,
    );
    let [button]: [_; 1] = tree.children(mount.root()).try_into().unwrap();
    assert_eq!(mount.tag(button), Some("button"));
    assert!(tree.children(button).is_empty());
    let semantics = tree.semantic_node(button).unwrap();
    assert_eq!(semantics.role, fret_core::semantics::SemanticsRole::Button);
    assert_eq!(semantics.label.as_deref(), Some("Open dialog"));
    assert_eq!(tree.style(button).unwrap().width, Length::Px(18.0));
    let size = store.find_path(&mount.namespace().qualify("size")).unwrap();
    assert!(store.set(size, 26_i64.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.style(button).unwrap().width, Length::Px(26.0));
    assert!(tree.trigger(button, &EventKind::Click, ChangeSource::Programmatic));
    let actions = store
        .publish_frame(&mut tree, [])
        .unwrap()
        .into_actions()
        .collect::<Vec<_>>();
    let names: Vec<_> = actions
        .iter()
        .filter_map(|action| match action {
            UiAction::Trigger { action, .. } => store.action_interner().resolve(*action),
            _ => None,
        })
        .collect();
    assert_eq!(
        names,
        ["child", "projected_call", "slot_inline", "slot_block"]
    );
}

#[test]
fn projected_editors_keep_their_supplied_or_default_write_routes() {
    let (mut tree, mut store, mut mount) = mount(
        r#"
@fret(1)

state wrapper: String = "default"
state caller: String = "provided"
@style-facts { source: String }
style (.control.custom[source="slot"]) {
    width: 74px
}
template Field {
    slot trigger {
        text { value: "Fallback" }
    }
}
template Editor {
    param inout value: String? = null
    param extra_class: "" | "custom" = ""
    param height: Int = 20
    text_input @fact(source, "slot") {
        role: "textbox"
        aria-label: "Field label"
        class: f"control {extra_class}"
        value <=>? (value ?? wrapper)
        height: height
    }
}
template Main {
    Field {
        slot trigger {
            Editor(value <=> caller, extra_class: "custom", height: 30)
        }
    }
    Field
    Field {
        slot trigger {}
    }
    Field {
        slot trigger {
            Editor
        }
    }
    Field {
        slot trigger {
            Editor(value: "literal")
        }
    }
}
        "#,
    );
    let [editor, fallback, inherited, literal]: [_; 4] =
        tree.children(mount.root()).try_into().unwrap();
    assert_eq!(mount.tag(editor), Some("text_input"));
    assert!(tree.children(editor).is_empty());
    assert_eq!(
        tree.kind(fallback),
        Some(&NodeKind::Text("Fallback".into()))
    );
    assert_eq!(tree.style(editor).unwrap().width, Length::Px(74.0));
    assert_eq!(tree.style(editor).unwrap().height, Length::Px(30.0));
    assert_eq!(tree.kind(editor), Some(&NodeKind::Text("provided".into())));
    let wrapper = store
        .find_path(&mount.namespace().qualify("wrapper"))
        .unwrap();
    let caller = store
        .find_path(&mount.namespace().qualify("caller"))
        .unwrap();
    assert_eq!(mount.write_binding(editor, "value").unwrap().path, caller);
    assert_eq!(
        mount.write_binding(inherited, "value").unwrap().path,
        wrapper
    );
    assert!(mount.write_binding(literal, "value").is_none());
    assert!(store.set(wrapper, "unused".into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.kind(editor), Some(&NodeKind::Text("provided".into())));
    assert_eq!(tree.kind(inherited), Some(&NodeKind::Text("unused".into())));
    assert_eq!(tree.kind(literal), Some(&NodeKind::Text("literal".into())));
}

#[test]
fn nested_compounds_use_the_nearest_slot_context_provider() {
    let (mut tree, mut store, mut mount) = mount(
        r#"
        @fret(1)

        context dialog_open: Bool
        template DialogRoot {
            state open: Bool = false
            provide dialog_open <=> open
            computed caption: Value = open ? "open" : "closed"
            box {
                text {
                    value: caption
                }
                Card() {
                    slot default
                }
            }
        }
        template Card {
            box {
                slot default
            }
        }
        template DialogTrigger {
            consume inout! dialog_open as dialog_open
            button {
                value: "Open"
                on click => {
                    set dialog_open = !dialog_open
                }
            }
        }
        template Main {
            DialogRoot() {
                DialogTrigger()
                DialogRoot() {
                    DialogTrigger()
                }
                DialogTrigger()
            }
        }
        "#,
    );
    let outer = tree.children(mount.root())[0];
    let [caption, content]: [_; 2] = tree.children(outer).try_into().unwrap();
    let [first, inner, last]: [_; 3] = tree.children(content).try_into().unwrap();
    let [inner_caption, inner_content]: [_; 2] = tree.children(inner).try_into().unwrap();
    let inner_trigger = tree.children(inner_content)[0];
    assert!(tree.trigger(first, &EventKind::Click, ChangeSource::Programmatic));
    assert!(
        store
            .publish_frame(&mut tree, [])
            .unwrap()
            .actions
            .is_empty()
    );
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.kind(caption), Some(&NodeKind::Text("open".into())));
    assert_eq!(
        tree.kind(inner_caption),
        Some(&NodeKind::Text("closed".into()))
    );
    assert!(tree.trigger(inner_trigger, &EventKind::Click, ChangeSource::Programmatic));
    assert!(tree.trigger(last, &EventKind::Click, ChangeSource::Programmatic));
    assert!(
        store
            .publish_frame(&mut tree, [])
            .unwrap()
            .actions
            .is_empty()
    );
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.kind(caption), Some(&NodeKind::Text("closed".into())));
    assert_eq!(
        tree.kind(inner_caption),
        Some(&NodeKind::Text("open".into()))
    );
}

#[test]
fn malformed_template_calls_report_the_authored_location() {
    for (body, message, located) in [
        ("Field", "required argument `label`", "Field"),
        (
            r#"Field(label: "ok") { slot missing { box } }"#,
            "unknown slot `missing`",
            "slot missing",
        ),
        (
            r#"Field(label: "ok", label: "duplicate")"#,
            "duplicate canonical binding",
            "duplicate",
        ),
        (
            r#"Field(label: "ok", typo: 9)"#,
            "unknown argument `typo`",
            "9",
        ),
        (
            "NeedsContext",
            "no writable lexical provider for `missing`",
            "consume",
        ),
    ] {
        let source = format!(
            r#"
@fret(1)

context missing: Bool
template Field {{
    param label: Value
    slot default
}}
template NeedsContext {{
    consume inout! missing as missing
    box
}}
template Main {{
    {body}
}}
"#
        );
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let error = parse_blueprint(&source)
            .and_then(|document| mount_blueprint(&mut tree, &mut store, document, "Main", None))
            .unwrap_err();
        assert!(error.message.contains(message), "{error:?}");
        let span = error.span;
        let lexeme = &source[span.start..span.start + span.len];
        assert!(lexeme.contains(located), "{body}: {lexeme:?} at {span:?}");
        assert!(tree.is_empty());
    }
}

#[test]
fn read_only_context_cannot_be_reexported_or_bound_for_write() {
    for (body, located) in [
        ("text_input { value <=> value }", "value"),
        ("provide relay <=> value; box", "value"),
    ] {
        let source = format!(
            r#"
@fret(1)

context shared: String = "fallback"
context relay: String
template Reader {{
    consume shared as value
    {body}
}}
template Main {{
    state backing: String = "seed"
    provide shared: backing
    Reader()
}}
"#
        );
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let error = parse_blueprint(&source)
            .and_then(|document| mount_blueprint(&mut tree, &mut store, document, "Main", None))
            .unwrap_err();
        assert!(error.message.contains("read-only"), "{error:?}");
        assert!(source[error.span.start..error.span.start + error.span.len].contains(located));
        assert!(tree.is_empty());
    }
}

#[test]
fn invalid_loop_keys_and_body_properties_are_rejected_for_empty_lists() {
    for (key, property, message, located) in [
        (
            "row.meta.id + 1",
            "width: 10px",
            "loop key must be a stable field",
            "row.meta.id + 1",
        ),
        (
            "row.meta.id",
            "width: 10px; width: 20px",
            "duplicate canonical binding",
            "20px",
        ),
    ] {
        let source = format!(
            r"
@fret(1)

state rows: List<Value> = []
template Main {{
    for row in (rows) key ({key}) {{
        box {{
            {property}
        }}
    }}
}}
"
        );
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let error = parse_blueprint(&source)
            .and_then(|document| mount_blueprint(&mut tree, &mut store, document, "Main", None))
            .unwrap_err();
        assert!(error.message.contains(message), "{error:?}");
        assert_eq!(
            &source[error.span.start..error.span.start + error.span.len],
            located
        );
        assert!(tree.is_empty());
    }
}
