use fret_core::{
    ChangeSource, EditMode, EditPhase, InputEvent, KeyCode, KeyStroke, NodeKind, UiAction, UiTree,
};
use fret_data::{
    DataStore, UiValue, parse_blueprint,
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
