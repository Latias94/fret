use fret_core::{ChangeSource, EventKind, NodeKind, UiAction, UiTree, layout::Length};
use fret_data::{DataStore, blueprint::parse_blueprint, patch::mount_blueprint};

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
fn direct_bindings_resolve_hyphenated_template_parameters_without_changing_subtraction() {
    let (tree, _, mount) = mount(
        r#"
        template Row {
            param row-template "DefaultRow"
            param row 42
            param template 12
            text id=name value="{row-template}"
            box id=spaced width="{row - template}"
        }
        template Arithmetic {
            param row 44
            param template 12
            box id=unspaced width="{row-template}"
        }
        template Main {
            use Row row-template="CustomRow"
            use Arithmetic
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
fn a_hyphenated_parameter_does_not_make_a_placement_metric_writable() {
    let error = parse_blueprint(
        r#"
        template Main {
            param "--available-width" 100
            text_input bind:value="{--available-width}"
        }
        "#,
    )
    .unwrap()
    .compile(&[])
    .unwrap_err();
    assert!(error.message.contains("layout metrics are read-only"));
}

#[test]
fn wrappers_accumulate_classes_and_forward_ordered_handlers() {
    let (mut tree, mut store, mut mount) = mount(
        r#"
        state variant "outer"
        style ".outer.middle.leaf" { width 93; }
        style ".other.middle.leaf" { width 94; }
        template Leaf {
            button "Run" class="leaf middle" on-click=leaf
        }
        template Wrapper {
            use Leaf class=middle { on click=middle; }
        }
        template Main {
            use Wrapper class="middle {variant}" { on click { emit outer; }; }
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
    let actions = store.drain_actions(&mut tree);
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
fn forwarded_event_blocks_keep_independent_atomic_boundaries() {
    use fret_core::EditMode;
    use fret_data::UiValue;

    let (mut tree, mut store, mounted) = mount(
        r#"
        extern score int
        template Button {
            button "Run" { on click { set score "{7}"; }; }
        }
        template Main {
            use Button {
                on click { emit snapshot arg="{score}"; }
                on click { set score "{8}"; emit invalid arg="{score}"; }
                on click { emit last; }
            }
        }
        "#,
    );
    let score = store.path("score");
    assert!(store.set(score, 3_i64.into()));
    let button = tree.children(mounted.root())[0];
    assert!(tree.trigger(button, &EventKind::Click, ChangeSource::Programmatic));
    let actions = store.drain_actions(&mut tree);
    let [
        UiAction::SetPath {
            path,
            mode: EditMode::Absolute(UiValue::I64(7)),
            tx: write_tx,
            ..
        },
        UiAction::Trigger {
            action: snapshot,
            payload: Some(UiValue::I64(3)),
            tx: snapshot_tx,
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
    assert_eq!(snapshot_tx, last_tx);
    assert_eq!(store.action_interner().resolve(*snapshot), Some("snapshot"));
    assert_eq!(store.action_interner().resolve(*last), Some("last"));
}

#[test]
fn manifest_traces_context_aliases_through_projected_slots_and_wrapper_calls() {
    let blueprint = parse_blueprint(
        r#"
        template Edit {
            consume shared as=value
            button "Run" { on click { set value "{value + 1}"; }; }
        }
        template Wrapper { use Edit; }
        template Compound {
            param target
            provide shared "{target}" writable=#true
            box {
                provide shared "{unrelated}" writable=#true
                slot actions
            }
        }
        template Main {
            use Compound target="{score}" { slot actions { use Wrapper; }; }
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
        r#"if "{false}" { use Reader; }"#,
        r#"use Card { slot actions { if "{false}" { use Reader; }; }; }"#,
    ] {
        let source = format!(
            r#"
            template Reader {{ consume missing; box; }}
            template Card {{ box {{ provide missing "{{true}}"; slot actions; }}; }}
            template Main {{ {body}; }}
            "#,
        );
        let error = parse_blueprint(&source).unwrap().compile(&[]).unwrap_err();
        assert!(error.message.contains("no lexical provider for `missing`"));
        assert!(source[error.span.start..].starts_with("consume missing"));
        let valid = source.replace(
            "template Main {",
            "template Main { provide missing \"{true}\";",
        );
        parse_blueprint(&valid).unwrap().compile(&[]).unwrap();
    }
}

#[test]
fn writable_context_aliases_keep_vector_component_access() {
    use fret_core::{CommitPolicy, EditMode, EditPhase, ValueEdit, value::VectorChannel};
    use fret_data::UiValue;

    let source = r#"
        extern position vec2
        template Edit {
            consume shared as=point
            button "Set" { on click { set point.x "{7}"; }; }
            text_input bind:value="{point.x}"
        }
        template Main { provide shared "{position}" writable=#true; use Edit; }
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
    let actions = store.drain_actions(&mut tree);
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
fn slot_merge_applies_bound_style_and_appends_click_handlers_to_the_button() {
    let (mut tree, mut store, mut mount) = mount(
        r#"
        state size 18
        template Trigger {
            slot merge-props=#true role=button aria-label="Open dialog" width="{size}" on-click=slot_inline {
                on click=slot_block
            }
        }
        template Button { button "Open" on-click=child; }
        template Main { use Trigger { use Button { on click=projected_call; }; }; }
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
    let actions = store.drain_actions(&mut tree);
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
fn merging_a_slot_keeps_the_child_and_its_winning_write_binding() {
    let (mut tree, mut store, mut mount) = mount(
        r#"
        state wrapper "default"
        state caller "provided"
        style ".control.custom[data-source='slot']::part(trigger)" { width 74; }
        template Field {
            slot trigger merge-props=#true role=textbox aria-label="Field label" part=trigger \
                data-source=slot class=control bind:value="{wrapper}" height=20 {
                text "Fallback"
            }
        }
        template Main {
            use Field { slot trigger { text_input class=custom bind:value="{caller}" height=30; }; }
            use Field { slot trigger {} }
            use Field { slot trigger { text_input; }; }
            use Field { slot trigger { text_input value="literal"; }; }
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
fn nested_compounds_export_only_their_declared_slot_context() {
    let (mut tree, mut store, mut mount) = mount(
        r#"
        template Dialog.Root {
            state open #false
            provide "dialog.open" "{open}" writable=#true
            computed caption "{open ? 'open' : 'closed'}"
            box {
                text "{caption}"
                use Card { slot; }
            }
        }
        template Card {
            box {
                provide "dialog.open" "{true}"
                slot
            }
        }
        template Dialog.Trigger {
            consume "dialog.open" as=dialog_open
            button "Open" { on click { set dialog_open "{!dialog_open}"; }; }
        }
        template Main {
            use Dialog.Root {
                use Dialog.Trigger
                use Dialog.Root { use Dialog.Trigger; }
                use Dialog.Trigger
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
    assert!(store.drain_actions(&mut tree).is_empty());
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.kind(caption), Some(&NodeKind::Text("open".into())));
    assert_eq!(
        tree.kind(inner_caption),
        Some(&NodeKind::Text("closed".into()))
    );
    assert!(tree.trigger(inner_trigger, &EventKind::Click, ChangeSource::Programmatic));
    assert!(tree.trigger(last, &EventKind::Click, ChangeSource::Programmatic));
    assert!(store.drain_actions(&mut tree).is_empty());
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
        ("use Field", "required argument `label`", "use Field"),
        (
            "use Field label=ok { slot missing { box; }; }",
            "unknown slot `missing`",
            "slot missing",
        ),
        (
            "use Field label=ok { button first; button second; }",
            "exactly one projected element",
            "use Field",
        ),
        (
            "use Field label=ok { if \"{show}\" { button first; }; }",
            "exactly one projected element",
            "use Field",
        ),
        (
            "use NeedsContext",
            "no lexical provider for `missing`",
            "consume",
        ),
    ] {
        let source = format!(
            "template Field {{ param label required=#true; slot merge-props=#true; }}\n\
             template NeedsContext {{ consume missing; box; }}\n\
             template Main {{ {body}; }}"
        );
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let error = parse_blueprint(&source)
            .and_then(|document| mount_blueprint(&mut tree, &mut store, document, "Main", None))
            .unwrap_err();
        assert!(error.message.contains(message), "{error:?}");
        assert!(source[error.span.start..error.span.start + error.span.len].starts_with(located));
        assert!(tree.is_empty());
    }
}

#[test]
fn read_only_context_cannot_be_reexported_or_bound_for_write() {
    for (body, located) in [
        ("text_input bind:value=\"{value}\"", "bind:value"),
        (
            "provide relay \"{value}\" writable=#true; box",
            "\"{value}\"",
        ),
    ] {
        let source = format!(
            "template Reader {{ consume shared as=value; {body}; }}\n\
             template Main {{ state backing \"seed\"; provide shared \"{{backing}}\"; use Reader; }}"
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
fn declared_row_fields_are_checked_even_when_the_list_is_empty() {
    for (property, message) in [
        (
            r#"width="{row.meta.missing}""#,
            "unknown field `meta.missing`",
        ),
        (r#"disabled="{row.meta.id}""#, "expects Bool, got `int`"),
    ] {
        let source = format!(
            "template Main {{ for item=row in=\"{{rows}}\" key=meta.id field:meta.id=int {{ box {property}; }}; }}"
        );
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let rows = store.path("rows");
        assert!(store.set(rows, fret_data::UiValue::List(Vec::new().into())));
        let error = parse_blueprint(&source)
            .and_then(|document| mount_blueprint(&mut tree, &mut store, document, "Main", None))
            .unwrap_err();
        assert!(error.message.contains(message), "{error:?}");
        assert_eq!(
            &source[error.span.start..error.span.start + error.span.len],
            property
        );
        assert!(tree.is_empty());
    }
}
