use fret_core::{
    ChangeSource, CommitPolicy, EditMode, EditPhase, InputEvent, KeyCode, KeyStroke, NodeKind,
    UiAction, UiTree, ValueEdit,
};
use fret_data::{
    BlueprintDraft, DataStore, MountId, SandboxPolicy, UiValue,
    expr::VectorChannel,
    parse_blueprint,
    patch::{mount_blueprint, patch_blueprint},
};

#[test]
fn optional_forwarding_selects_the_first_supplied_writer_through_wrappers() {
    let source = r#"@fret(1)
        extern primary: String? = "document.primary"
        extern secondary: String? = "document.secondary"
        template Field {
            param inout value: String? = null
            text_input &input { value <=>? value }
        }
        template Inner {
            param inout outer_param: String? = "Unused outer default"
            param inout inner_param: String? = "Unused inner default"
            state local_value: String = "Local"
            Field(value <=>? FORWARD)
        }
        template Wrapper {
            param inout first: String? = null
            param inout second: String? = null
            Inner(outer_param <=>? first, inner_param <=>? second)
        }
        template Main { Wrapper(ACTUALS) }
    "#;
    for (actuals, primary, display, writer, policy) in [
        (
            "first <=> primary using enter, second <=> secondary using blur",
            Some("Primary"),
            "Primary",
            "document.primary",
            CommitPolicy::Enter,
        ),
        (
            "second <=> secondary using blur",
            Some("Primary"),
            "Secondary",
            "document.secondary",
            CommitPolicy::Blur,
        ),
        (
            "",
            Some("Primary"),
            "Local",
            "local_value",
            CommitPolicy::Change,
        ),
        (
            "first <=> primary using enter, second <=> secondary using blur",
            None,
            "Secondary",
            "document.primary",
            CommitPolicy::Enter,
        ),
    ] {
        for forwarding in [
            "outer_param ?? inner_param ?? local_value",
            "(outer_param ?? (inner_param ?? local_value))",
        ] {
            let context = (actuals, primary, forwarding);
            let blueprint = parse_blueprint(
                &source
                    .replace("FORWARD", forwarding)
                    .replace("ACTUALS", actuals),
            )
            .unwrap();
            let manifest = blueprint
                .clone()
                .compile(&[])
                .unwrap()
                .manifest("Main")
                .unwrap();
            let mut writes = manifest
                .write_paths
                .iter()
                .map(|path| path.name.as_str())
                .collect::<Vec<_>>();
            writes.sort_unstable();
            writes.dedup();
            assert_eq!(writes, [writer], "{context:?}");

            let mut tree = UiTree::new();
            let mut store = DataStore::new();
            let namespace = MountId("mod.editor".into());
            let mut sandbox = SandboxPolicy::for_mount(namespace.clone());
            sandbox.allow_read("document.primary");
            sandbox.allow_read("document.secondary");
            for (actual, path) in [
                ("first <=>", "document.primary"),
                ("second <=>", "document.secondary"),
            ] {
                if actuals.contains(actual) {
                    sandbox.allow_write(path);
                }
            }
            let [first, second] =
                ["document.primary", "document.secondary"].map(|name| store.path(name));
            let primary_value = primary.map_or(UiValue::Null, UiValue::from);
            let _ = store.set(first, primary_value.clone());
            assert_eq!(store.get(first), Some(&primary_value));
            assert!(store.set(second, "Secondary".into()));
            let mount = BlueprintDraft::new(blueprint)
                .mount(&mut tree, &mut store, "Main", Some(namespace), &sandbox)
                .unwrap_or_else(|error| panic!("{context:?}: {error:?}"));
            let [input]: [_; 1] = tree.children(mount.root()).try_into().unwrap();
            assert_eq!(
                tree.kind(input),
                Some(&NodeKind::Text(display.into())),
                "{context:?}"
            );
            let binding = mount.write_binding(input, "value").unwrap();
            assert_eq!(binding.commit, policy, "{context:?}");
            let path = store.resolve_path(binding.path).unwrap();
            if writer == "local_value" {
                assert!(path.ends_with(".local_value"), "{path}");
            } else {
                assert_eq!(path, writer, "{context:?}");
            }
        }
    }
}

#[test]
fn text_value_forwarded_through_wrappers_owns_its_subscription_write_target_and_commit_policy() {
    let blueprint = |forwarded| {
        parse_blueprint(&format!(
            r#"
            @fret(1)
            extern a: String
            extern b: String
            template Field {{
                param inout value: String
                text_input &input {{ value <=>? value; }}
            }}
            template Inner {{
                param inout value: String
                Field &field(value <=>? value)
            }}
            template Outer {{
                param inout value: String? = null
                Inner &inner(value <=>? (value ?? a) using enter)
            }}
            template Main {{
                Outer &outer({forwarded})
            }}
            "#
        ))
        .unwrap()
    };
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let [a, b] = ["a", "b"].map(|name| store.path(name));
    assert!(store.set(a, "A".into()));
    assert!(store.set(b, "B".into()));
    let mut mount = mount_blueprint(
        &mut tree,
        &mut store,
        blueprint("value <=> b using enter"),
        "Main",
        None,
    )
    .unwrap();
    let root = mount.root();
    let [field]: [_; 1] = tree.children(root).try_into().unwrap();
    let assert_display = |tree: &UiTree, text: &str| {
        assert_eq!(tree.kind(field), Some(&NodeKind::Text(text.into())));
    };
    assert_display(&tree, "B");

    assert!(store.set(a, "A updated".into()));
    assert_eq!(
        mount
            .flush(&mut tree, &mut store)
            .unwrap()
            .bindings_evaluated,
        0
    );
    assert_display(&tree, "B");
    assert!(store.set(b, "B updated".into()));
    assert_eq!(
        mount.flush(&mut tree, &mut store).unwrap().bindings_patched,
        1
    );
    assert_display(&tree, "B updated");

    let dispatch = |tree: &mut UiTree, event| {
        assert!(tree.dispatch(root, event, Default::default()).consumed);
    };
    let enter = || InputEvent::KeyDown {
        stroke: KeyStroke::logical(KeyCode::Enter, Default::default()),
        repeat: false,
    };
    assert!(tree.set_focus_in(root, field));
    dispatch(&mut tree, InputEvent::TextCommit(" edited".into()));
    assert_eq!(tree.text_edit(field).unwrap().draft(), "B updated edited");
    assert!(
        store
            .publish_frame(&mut tree, [])
            .unwrap()
            .actions
            .is_empty()
    );
    assert_eq!(store.get(b).and_then(UiValue::as_str), Some("B updated"));

    dispatch(&mut tree, enter());
    let actions = store
        .publish_frame(&mut tree, [])
        .unwrap()
        .into_actions()
        .collect::<Vec<_>>();
    let [
        UiAction::SetPath {
            source,
            path,
            mode: EditMode::Absolute(value),
            phase: EditPhase::Commit,
            source_kind: ChangeSource::Keyboard,
            channel: None,
            ..
        },
    ] = actions.as_slice()
    else {
        panic!("expected one Enter commit, got {actions:?}");
    };
    assert_eq!((*source, *path), (field, b));
    assert_eq!(value.as_str(), Some("B updated edited"));
    assert!(store.set(*path, value.clone()));
    assert_eq!(store.get(a).and_then(UiValue::as_str), Some("A updated"));

    tree.set_focus(None);
    patch_blueprint(
        &mut tree,
        &mut store,
        &mut mount,
        blueprint(r#"value: "Literal""#),
    )
    .unwrap();
    assert_eq!(tree.children(root), &[field]);
    assert_display(&tree, "Literal");
    assert!(store.set(a, "A after reload".into()));
    assert!(store.set(b, "B after reload".into()));
    assert_eq!(
        mount
            .flush(&mut tree, &mut store)
            .unwrap()
            .bindings_evaluated,
        0
    );
    assert_display(&tree, "Literal");

    assert!(tree.set_focus_in(root, field));
    dispatch(&mut tree, InputEvent::TextCommit(" draft".into()));
    assert_eq!(tree.text_edit(field).unwrap().draft(), "Literal draft");
    assert!(
        store
            .publish_frame(&mut tree, [])
            .unwrap()
            .actions
            .is_empty()
    );
    dispatch(&mut tree, enter());
    assert!(
        store
            .publish_frame(&mut tree, [])
            .unwrap()
            .actions
            .is_empty()
    );
    assert_eq!(
        store.get(a).and_then(UiValue::as_str),
        Some("A after reload")
    );
    assert_eq!(
        store.get(b).and_then(UiValue::as_str),
        Some("B after reload")
    );
}

#[test]
fn bound_value_parameter_writes_back_to_the_document_on_enter() {
    let blueprint = |arguments, inner| {
        parse_blueprint(&format!(
            r#"
            @fret(1)
            extern name: String = "document.name"
            extern preview: String = "document.preview"
            template Field {{
                param inout value: String = "Default"
                text_input &input {{ default-value: "Default"; value <=>? value using enter; }}
            }}
            template Wrapper {{
                param inout value: String
                {inner}
            }}
            template Main {{ Wrapper &wrapper({arguments}) }}
            "#
        ))
        .unwrap()
    };
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let [name, preview] = ["document.name", "document.preview"].map(|path| store.path(path));
    assert!(store.set(name, "Original".into()));
    assert!(store.set(preview, "Preview".into()));
    let writable = "value <=> name";
    let forwarded = "Field &field(value <=>? value)";
    let mut mount = mount_blueprint(
        &mut tree,
        &mut store,
        blueprint(writable, forwarded),
        "Main",
        None,
    )
    .unwrap();
    let root = mount.root();
    let [field]: [_; 1] = tree.children(root).try_into().unwrap();
    assert_eq!(tree.kind(field), Some(&NodeKind::Text("Original".into())));
    let dispatch = |tree: &mut UiTree, event| {
        assert!(tree.dispatch(root, event, Default::default()).consumed);
    };
    let enter = || InputEvent::KeyDown {
        stroke: KeyStroke::logical(KeyCode::Enter, Default::default()),
        repeat: false,
    };
    assert!(tree.set_focus_in(root, field));
    dispatch(&mut tree, InputEvent::TextCommit(" edited".into()));
    assert_eq!(tree.text_edit(field).unwrap().draft(), "Original edited");
    assert!(
        store
            .publish_frame(&mut tree, [])
            .unwrap()
            .actions
            .is_empty()
    );
    assert_eq!(store.get(name).and_then(UiValue::as_str), Some("Original"));
    dispatch(&mut tree, enter());
    let actions = store
        .publish_frame(&mut tree, [])
        .unwrap()
        .into_actions()
        .collect::<Vec<_>>();
    let [
        UiAction::SetPath {
            path,
            mode: EditMode::Absolute(value),
            phase: EditPhase::Commit,
            channel: None,
            ..
        },
    ] = actions.as_slice()
    else {
        panic!("expected one document edit, got {actions:?}");
    };
    assert_eq!(*path, name);
    assert!(store.set(*path, value.clone()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(
        store.get(name).and_then(UiValue::as_str),
        Some("Original edited")
    );

    for (arguments, inner, display) in [
        ("value: preview", forwarded, "Preview"),
        (r#"value: "Literal""#, forwarded, "Literal"),
        (writable, "Field &field(value: preview)", "Preview"),
        (writable, r#"Field &field(value: "Literal")"#, "Literal"),
    ] {
        tree.set_focus(None);
        patch_blueprint(
            &mut tree,
            &mut store,
            &mut mount,
            blueprint(arguments, inner),
        )
        .unwrap();
        assert_eq!(tree.children(root), &[field]);
        assert_eq!(tree.kind(field), Some(&NodeKind::Text(display.into())));
        assert!(tree.set_focus_in(root, field));
        dispatch(&mut tree, InputEvent::TextCommit(" ignored".into()));
        assert!(
            store
                .publish_frame(&mut tree, [])
                .unwrap()
                .actions
                .is_empty()
        );
        dispatch(&mut tree, enter());
        assert!(
            store
                .publish_frame(&mut tree, [])
                .unwrap()
                .actions
                .is_empty()
        );
        assert_eq!(
            store.get(name).and_then(UiValue::as_str),
            Some("Original edited")
        );
        assert_eq!(
            store.get(preview).and_then(UiValue::as_str),
            Some("Preview")
        );
    }
}

#[test]
fn typed_float_parameters_preserve_writable_vector_channels() {
    for template in ["Field", "Wrapper"] {
        let blueprint = parse_blueprint(&format!(
            r#"
@fret(1)

extern point: Vec3 = "point"
template Field {{
    param inout! value: Number
    text_input {{ value <=> value }}
}}
template Wrapper {{
    param inout! value: Number
    Field(value <=> value)
}}
template Main {{
    {template}(value <=> point[0])
}}
            "#
        ))
        .unwrap();
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let point = store.path("point");
        assert!(store.set(point, UiValue::Vec3([1., 2., 3.])));
        let mut mount = mount_blueprint(&mut tree, &mut store, blueprint, "Main", None).unwrap();
        let manifest = mount.module().manifest("Main").unwrap();
        let [write] = manifest.write_paths.as_slice() else {
            panic!("expected one manifest write from {template}");
        };
        assert_eq!(
            (write.name.as_str(), write.channel),
            ("point", Some(VectorChannel::X))
        );
        let [field]: [_; 1] = tree.children(mount.root()).try_into().unwrap();
        assert_eq!(tree.kind(field), Some(&NodeKind::Text("1".into())));
        let baseline = store.get(point).unwrap().clone();
        assert!(
            tree.edit_bound_value(
                field,
                "value",
                ValueEdit {
                    mode: EditMode::Absolute(UiValue::F64(7.5)),
                    phase: EditPhase::Commit,
                    trigger: CommitPolicy::Change,
                    source_kind: ChangeSource::Keyboard,
                },
            ),
            "{template}"
        );
        let actions = store
            .publish_frame(&mut tree, [])
            .unwrap()
            .into_actions()
            .collect::<Vec<_>>();
        let [
            UiAction::SetPath {
                path,
                channel: Some(channel),
                mode,
                phase: EditPhase::Commit,
                ..
            },
        ] = actions.as_slice()
        else {
            panic!("expected one channel edit from {template}, got {actions:?}");
        };
        assert_eq!((*path, *channel), (point, VectorChannel::X));
        assert!(store.set(point, UiValue::Vec3([1., 42., 3.])));
        let next = mode
            .apply_channel(*channel, &baseline, store.get(point).unwrap())
            .unwrap();
        assert!(store.set(*path, next));
        mount.flush(&mut tree, &mut store).unwrap();
        assert_eq!(store.get(point), Some(&UiValue::Vec3([7.5, 42., 3.])));
        assert_eq!(tree.kind(field), Some(&NodeKind::Text("7.5".into())));
    }
}
