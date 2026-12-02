use fret_core::{
    ChangeSource, CommitPolicy, EditMode, EditPhase, InputEvent, KeyCode, KeyStroke, NodeKind,
    UiAction, UiTree, ValueEdit,
};
use fret_data::{
    DataStore, UiValue,
    expr::VectorChannel,
    parse_blueprint,
    patch::{mount_blueprint, patch_blueprint},
};

#[test]
fn text_value_forwarded_through_wrappers_owns_its_subscription_write_target_and_commit_policy() {
    let blueprint = |forwarded| {
        parse_blueprint(&format!(
            r#"
            extern a string
            extern b string
            template Field {{
                text_input id=input bind:value="{{a}}" commit=change ...rest
            }}
            template Inner {{
                param default_value
                use Field id=field bind:value="{{default_value}}" commit=blur ...rest
            }}
            template Outer {{
                use Inner id=inner default_value="{{a}}" ...rest
            }}
            template Main {{
                use Outer id=outer {forwarded}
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
        blueprint(r#"bind:value="{b}" commit=enter"#),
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
    assert!(store.drain_actions(&mut tree).is_empty());
    assert_eq!(store.get(b).and_then(UiValue::as_str), Some("B updated"));

    dispatch(&mut tree, enter());
    let actions = store.drain_actions(&mut tree);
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
        blueprint(r#"text="Literal" commit=enter"#),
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
    assert!(store.drain_actions(&mut tree).is_empty());
    dispatch(&mut tree, enter());
    assert!(store.drain_actions(&mut tree).is_empty());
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
    let blueprint = |arguments, inner_override| {
        parse_blueprint(&format!(
            r#"
            extern document.name string
            extern document.preview string
            template Field {{
                param value: string = "Default"
                text_input id=input value="{{value}}" commit=change ...rest
            }}
            template Wrapper {{
                param value: string
                use Field id=field value="{{value}}" {inner_override} ...rest
            }}
            template Main {{ use Wrapper id=wrapper {arguments}; }}
            "#
        ))
        .unwrap()
    };
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let [name, preview] = ["document.name", "document.preview"].map(|path| store.path(path));
    assert!(store.set(name, "Original".into()));
    assert!(store.set(preview, "Preview".into()));
    let mut mount = mount_blueprint(
        &mut tree,
        &mut store,
        blueprint(
            r#"value="old" bind:value="{document.name}" commit=enter"#,
            "",
        ),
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
    assert!(store.drain_actions(&mut tree).is_empty());
    assert_eq!(store.get(name).and_then(UiValue::as_str), Some("Original"));
    dispatch(&mut tree, enter());
    let actions = store.drain_actions(&mut tree);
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

    let writable = r#"bind:value="{document.name}" commit=enter"#;
    for (arguments, inner_override, display) in [
        (
            r#"bind:value="{document.name}" value="{document.preview}" commit=enter"#,
            "",
            "Preview",
        ),
        (
            r#"bind:value="{document.name}" value="Literal" commit=enter"#,
            "",
            "Literal",
        ),
        (
            r#"bind:value="{document.name}" text="Forwarded" commit=enter"#,
            "",
            "Forwarded",
        ),
        (writable, r#"value="{document.preview}""#, "Preview"),
        (writable, r#"value="Literal""#, "Literal"),
    ] {
        tree.set_focus(None);
        patch_blueprint(
            &mut tree,
            &mut store,
            &mut mount,
            blueprint(arguments, inner_override),
        )
        .unwrap();
        assert_eq!(tree.children(root), &[field]);
        assert_eq!(tree.kind(field), Some(&NodeKind::Text(display.into())));
        assert!(tree.set_focus_in(root, field));
        dispatch(&mut tree, InputEvent::TextCommit(" ignored".into()));
        assert!(store.drain_actions(&mut tree).is_empty());
        dispatch(&mut tree, enter());
        assert!(store.drain_actions(&mut tree).is_empty());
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
            extern point vec3
            template Field {{
                param value: float
                text_input value="{{value}}" ...rest
            }}
            template Relay {{ use Field ...rest; }}
            template Wrapper {{
                param value: float
                use Relay value="{{value}}" ...rest
            }}
            template Main {{ use {template} bind:value="{{point[0]}}"; }}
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
        let actions = store.drain_actions(&mut tree);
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
