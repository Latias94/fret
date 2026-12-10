use fret_core::{
    ChangeSource, CommitPolicy, EditMode, EditPhase, InputEvent, KeyCode, KeyStroke, UiAction,
    UiTree, ValueEdit,
};
use fret_data::{
    DataStore, UiValue, parse_blueprint,
    patch::{mount_blueprint, patch_blueprint},
};

#[test]
fn optional_forwarding_selects_the_first_supplied_writer_through_wrappers() {
    let source = r#"@fret(1)
        extern primary: String = "document.primary"
        extern secondary: String = "document.secondary"
        component Field(inout value: String = "Local") {
            text &input(value <=>? value)
        }
        component Inner(inout outer_param: String,
                        inout inner_param: String) {
            Field(value <=>? FORWARD)
        }
        component Wrapper(inout first: String,
                          inout second: String) {
            Inner(outer_param <=>? first, inner_param <=>? second)
        }
        export component Main() { Wrapper(ACTUALS) }
    "#;
    for (actuals, primary, display, writer, policy) in [
        (
            "first <=> primary using .enter, second <=> secondary using .blur",
            Some("Primary"),
            "Primary",
            "document.primary",
            CommitPolicy::Enter,
        ),
        (
            "second <=> secondary using .blur",
            Some("Primary"),
            "Secondary",
            "document.secondary",
            CommitPolicy::Blur,
        ),
        ("", Some("Primary"), "Local", "", CommitPolicy::Change),
    ] {
        for forwarding in [
            r#"outer_param ?? inner_param ?? "Local""#,
            r#"(outer_param ?? (inner_param ?? "Local"))"#,
        ] {
            let context = (actuals, primary, forwarding);
            let blueprint = parse_blueprint(
                &source
                    .replace("FORWARD", forwarding)
                    .replace("ACTUALS", actuals),
            )
            .unwrap();
            let mut tree = UiTree::new();
            let mut store = DataStore::new();
            let [first, second] =
                ["document.primary", "document.secondary"].map(|name| store.path(name));
            let primary_value = primary.map_or(UiValue::Null, UiValue::from);
            let _ = store.set(first, primary_value.clone());
            assert_eq!(store.get(first), Some(&primary_value));
            assert!(store.set(second, "Secondary".into()));
            let mount = mount_blueprint(&mut tree, &mut store, blueprint, "Main", None)
                .unwrap_or_else(|error| panic!("{context:?}: {error:?}"));
            let [input]: [_; 1] = tree.children(mount.root()).try_into().unwrap();
            assert_eq!(
                tree.text_content(input).map(|text| text.as_str()),
                Some(display),
                "{context:?}"
            );
            let binding = mount.write_binding(input, "value");
            if writer.is_empty() {
                assert!(binding.is_none(), "{context:?}");
            } else {
                let binding = binding.unwrap();
                assert_eq!(binding.commit, policy, "{context:?}");
                assert_eq!(
                    store.resolve_path(binding.path),
                    Some(writer),
                    "{context:?}"
                );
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
            component Field(inout value: String = "") {{
                text_input &input(value <=>? value)
            }}
            component Inner(inout value: String = "") {{
                Field &field(value <=>? value)
            }}
            component Outer(inout value: String = "") {{
                Inner &inner(value <=>? (value ?? a) using .enter)
            }}
            export component Main() {{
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
        blueprint("value <=> b using .enter"),
        "Main",
        None,
    )
    .unwrap();
    let root = mount.root();
    let [field]: [_; 1] = tree.children(root).try_into().unwrap();
    let assert_display = |tree: &UiTree, text: &str| {
        assert_eq!(
            tree.text_content(field).map(|text| text.as_str()),
            Some(text)
        );
    };
    assert_display(&tree, "B");

    assert!(store.set(a, "A updated".into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_display(&tree, "B");
    assert!(store.set(b, "B updated".into()));
    mount.flush(&mut tree, &mut store).unwrap();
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
    mount.flush(&mut tree, &mut store).unwrap();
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
            component Field(inout value: String = "Default") {{
                text_input &input(default_value: "Default", value <=>? value using .enter)
            }}
            component Wrapper(inout value: String = "Default") {{
                {inner}
            }}
            export component Main() {{ Wrapper &wrapper({arguments}) }}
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
    assert_eq!(
        tree.text_content(field).map(|text| text.as_str()),
        Some("Original")
    );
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
        assert_eq!(
            tree.text_content(field).map(|text| text.as_str()),
            Some(display)
        );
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
fn required_inout_keeps_the_exact_numeric_type_and_write_target() {
    for component in ["Field", "Wrapper"] {
        let source = format!(
            r#"@fret(1)
extern amount: Number = "document.amount"
component Field(inout! value: Number) {{
    slider &slider(value <=> value)
    text(f"{{value}}")
}}
component Wrapper(inout! value: Number) {{
    Field(value <=> value)
}}
export component Main() {{
    {component}(value <=> amount)
}}
"#
        );
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let amount = store.path("document.amount");
        assert!(store.set(amount, UiValue::F64(1.0)));
        let mut mount = mount_blueprint(
            &mut tree,
            &mut store,
            parse_blueprint(&source).unwrap(),
            "Main",
            None,
        )
        .unwrap();
        let [slider, label]: [_; 2] = tree.children(mount.root()).try_into().unwrap();
        assert_eq!(tree.text_content(label).unwrap().as_str(), "1");
        assert!(tree.edit_bound_value(
            slider,
            "value",
            ValueEdit {
                mode: EditMode::Absolute(UiValue::F64(7.5)),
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
        let [
            UiAction::SetPath {
                path,
                mode: EditMode::Absolute(value),
                phase: EditPhase::Commit,
                ..
            },
        ] = actions.as_slice()
        else {
            panic!("expected one write from {component}: {actions:?}");
        };
        assert_eq!((*path, value), (amount, &UiValue::F64(7.5)));
        assert!(store.set(*path, value.clone()));
        mount.flush(&mut tree, &mut store).unwrap();
        assert_eq!(tree.text_content(label).unwrap().as_str(), "7.5");
    }
}
