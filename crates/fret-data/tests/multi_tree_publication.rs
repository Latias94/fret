#![cfg(feature = "source")]

use fret_core::{
    ChangeSource, CommitPolicy, EditMode, EditPhase, EventKind, NodeKind, NodeStyle, UiAction,
    UiTree, ValueEdit,
};
#[cfg(feature = "hot-reload")]
use fret_data::patch::patch_blueprint;
use fret_data::{
    DataStore, MountId, UiValue, parse_blueprint,
    patch::{MountDelta, MountOptions, MountedBlueprint},
};

fn mount(
    tree: &mut UiTree,
    store: &mut DataStore,
    namespace: &str,
    source: &str,
) -> MountedBlueprint {
    parse_blueprint(source)
        .unwrap()
        .compile(&[])
        .unwrap()
        .mount(
            tree,
            store,
            "Main",
            MountOptions {
                namespace: Some(MountId(namespace.into())),
                track_changes: true,
                ..Default::default()
            },
        )
        .unwrap()
}

const CONDITIONAL: &str = r#"@fret(1)
extern readonly shown: Bool
export component Main() {
    if shown { row &detail }
}
"#;

#[test]
fn bounded_bundle_rejection_keeps_staged_values_and_input() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let rows = store.path("rows");
    let initial = UiValue::from(vec![1_i64.into()]);
    assert!(store.set(rows, initial.clone()));
    let mut mount = mount(
        &mut tree,
        &mut store,
        "bounded",
        r#"@fret(1)
extern readonly rows: List<Int>
action clicked()
export component Main() {
    button &button { on click => emit clicked() }
    col &list {
        for group in [0] key group {
            for entry, _ in rows key entry @bounded(max: 2) {
                text("entry")
            }
        }
    }
}"#,
    );
    let ingress = store.enable_ingress();
    let button = mount.named_node("button").unwrap();
    let list = mount.named_node("list").unwrap();
    let before = tree.children(list).to_vec();
    ingress.submit(
        rows,
        UiValue::from(vec![1_i64.into(), 2_i64.into(), 3_i64.into()]),
    );
    assert!(tree.trigger(button, &EventKind::Click, ChangeSource::Mouse));
    let error = store.publish_frame(&mut tree, [&mut mount]).unwrap_err();
    assert!(error.message.contains("@bounded maximum"), "{error}");
    assert_eq!(store.get(rows), Some(&initial));
    assert_eq!(tree.children(list), before);
    assert!(tree.has_input_output());
    assert!(!ingress.is_empty());

    ingress.submit(rows, UiValue::from(vec![1_i64.into(), 2_i64.into()]));
    let published = store.publish_frame(&mut tree, [&mut mount]).unwrap();
    assert_eq!(published.actions.len(), 1);
    assert_eq!(tree.children(list).len(), 2);
    assert_eq!(&tree.children(list)[..1], before);
    assert!(ingress.is_empty());
}

#[test]
fn rejected_bundle_reset_keeps_local_state_and_queued_edits() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let defaults = store.path("defaults");
    assert!(store.set(defaults, UiValue::from(vec![1_i64.into()])));
    let mut mount = mount(
        &mut tree,
        &mut store,
        "reset",
        r#"@fret(1)
extern readonly defaults: List<Int>
export component Main() {
    state rows: List<Int> = defaults
    state caption: String = "initial"
    text_input &editor(value <=> caption using .enter)
    col &list {
        for group in [0] key group {
            for entry, _ in rows key entry @bounded(max: 2) {
                text("entry")
            }
        }
    }
}"#,
    );
    let editor = mount.named_node("editor").unwrap();
    let caption = mount.write_binding(editor, "value").unwrap().path;
    assert!(store.set(caption, "accepted".into()));
    mount.flush(&mut tree, &mut store).unwrap();
    let nodes = tree.children(mount.root()).to_vec();
    assert!(store.set(
        defaults,
        UiValue::from(vec![1_i64.into(), 2_i64.into(), 3_i64.into()])
    ));
    assert!(tree.edit_bound_value(
        editor,
        "value",
        ValueEdit {
            mode: EditMode::Absolute("pending".into()),
            phase: EditPhase::Commit,
            trigger: CommitPolicy::Enter,
            source_kind: ChangeSource::Programmatic,
        }
    ));
    let error = mount.hard_reset_state(&mut tree, &mut store).unwrap_err();
    assert!(error.message.contains("@bounded maximum"), "{error}");
    assert_eq!(store.get(caption), Some(&"accepted".into()));
    assert_eq!(tree.children(mount.root()), nodes);
    assert!(tree.has_input_output());
    store.publish_frame(&mut tree, [&mut mount]).unwrap();
    assert_eq!(store.get(caption), Some(&"pending".into()));
    assert!(store.set(defaults, UiValue::from(vec![2_i64.into()])));
    mount.hard_reset_state(&mut tree, &mut store).unwrap();
    assert_eq!(store.get(caption), Some(&"initial".into()));
}

#[test]
fn single_tree_publication_requires_the_other_structural_reader() {
    let [mut left, mut right] = [UiTree::new(), UiTree::new()];
    let mut store = DataStore::new();
    let shown = store.path("shown");
    assert!(store.set(shown, false.into()));
    let ingress = store.enable_ingress();
    let mut a = mount(&mut left, &mut store, "left", CONDITIONAL);
    let mut b = mount(&mut right, &mut store, "right", CONDITIONAL);
    let revision = store.value_revision();

    ingress.submit(shown, true.into());
    for (tree, view) in [(&mut left, &mut a), (&mut right, &mut b)] {
        let error = store.publish_frame(tree, [&mut *view]).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("must participate in publication")
        );
        assert!(!tree.is_available(view.named_node("detail").unwrap()));
        assert_eq!(store.value_revision(), revision);
        assert_eq!(store.get(shown), Some(&false.into()));
        assert!(!ingress.is_empty());
    }
    let error = store
        .publish_frame(&mut left, [&mut a, &mut b])
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("mount belongs to a different UI tree")
    );
    assert_eq!(store.value_revision(), revision);
    assert!(!ingress.is_empty());
}

#[test]
fn shared_ingress_and_tree_input_publish_only_when_both_trees_admit() {
    const SOURCE: &str = r#"@fret(1)
extern readonly shown: Bool
action clicked(Int) = "clicked"
export component Main() {
    state count: String = "0"
    out value: String = count
    button &button { on click => emit clicked(1) }
    text_input &editor(value <=> count using .enter)
    if shown { col &detail { text("one"); text("two") } }
}
"#;
    for rejecting in [None, Some(0), Some(1)] {
        let [mut left, mut right] = [UiTree::new(), UiTree::new()];
        let mut store = DataStore::new();
        let shown = store.path("shown");
        assert!(store.set(shown, false.into()));
        let ingress = store.enable_ingress();
        let mut a = mount(&mut left, &mut store, "left", SOURCE);
        let mut b = mount(&mut right, &mut store, "right", SOURCE);
        let counts = [&a, &b].map(|view| {
            view.write_binding(view.named_node("editor").unwrap(), "value")
                .unwrap()
                .path
        });
        let mut guard = rejecting.map(|index| {
            let tree = if index == 0 { &mut left } else { &mut right };
            mount(tree, &mut store, "structural_guard", CONDITIONAL)
        });
        let event = a.host_action("clicked").unwrap();
        let occupants = [(&mut left, &a), (&mut right, &b)].map(|(tree, view)| {
            let button = view.named_node("button").unwrap();
            assert!(tree.trigger(button, &EventKind::Click, ChangeSource::Mouse));
            assert!(tree.edit_bound_value(
                view.named_node("editor").unwrap(),
                "value",
                ValueEdit {
                    mode: EditMode::Absolute("1".into()),
                    phase: EditPhase::Commit,
                    trigger: CommitPolicy::Enter,
                    source_kind: ChangeSource::Programmatic,
                }
            ));
            view.take_delta(&mut store);
            tree.occupant_id(button).unwrap()
        });
        let revision = store.value_revision();
        let paths = [shown, counts[0], counts[1]];
        let revisions = paths.map(|path| store.revision(path));
        ingress.submit(shown, true.into());
        if rejecting.is_some() {
            let error = store
                .publish_frames([(&mut left, [&mut a]), (&mut right, [&mut b])])
                .unwrap_err();
            assert!(
                error.message.contains("must participate in publication"),
                "{error}"
            );
            assert_eq!(store.publication_stage(), None);
            assert_eq!(store.value_revision(), revision);
            assert_eq!(paths.map(|path| store.revision(path)), revisions);
            assert_eq!(store.get(shown), Some(&false.into()));
            assert!(!ingress.is_empty());
            for ((tree, view), path) in [(&left, &a), (&right, &b)].into_iter().zip(counts) {
                assert_eq!(store.get(path), Some(&"0".into()));
                assert_eq!(view.output("value"), Some(&"0".into()));
                assert!(!tree.is_available(view.named_node("detail").unwrap()));
                assert!(tree.has_input_output());
                assert_eq!(view.take_delta(&mut store), MountDelta::default());
            }
        }

        let mut left_mounts = vec![&mut a];
        let mut right_mounts = vec![&mut b];
        if let Some(guard) = &mut guard {
            if rejecting == Some(0) {
                left_mounts.push(guard);
            } else {
                right_mounts.push(guard);
            }
        }
        let published = store
            .publish_frames([(&mut left, left_mounts), (&mut right, right_mounts)])
            .unwrap();
        let [first, second] = published.as_slice() else {
            panic!("expected one batch per tree");
        };
        assert_eq!(first.id, second.id);
        assert_eq!(store.publication_stage(), None);
        assert!(ingress.is_empty());
        assert_eq!(store.get(shown), Some(&true.into()));
        for (index, (tree, view)) in [(&left, &a), (&right, &b)].into_iter().enumerate() {
            assert_eq!(store.get(counts[index]), Some(&"1".into()));
            assert_eq!(view.output("value"), Some(&"1".into()));
            assert_eq!(
                store.revision(counts[index]),
                revisions[index + 1].map(|revision| revision + 1)
            );
            assert!(!tree.has_input_output());
            let detail = view.named_node("detail").unwrap();
            assert!(tree.is_available(detail));
            assert_eq!(tree.children(detail).len(), 2);
            let mut triggers = published[index]
                .actions
                .iter()
                .filter(|action| matches!(action.action, UiAction::Trigger { .. }));
            let action = triggers.next().expect("one trigger per tree");
            assert!(triggers.next().is_none());
            assert_eq!(action.occupant, Some(occupants[index]));
            assert!(occupants[index].is_live_in(tree));
            assert!(
                matches!(&action.action, UiAction::Trigger { action, payload: Some(value), .. }
                if *action == event && value.as_i64() == Some(1))
            );
        }
    }
}

#[cfg(feature = "hot-reload")]
#[test]
fn removing_a_host_slot_retires_an_omitted_child_unless_it_has_moved() {
    const PARENT: &str = r#"@fret(1)
export component Main() {
    host_slot &old(key: "old")
    host_slot &kept(key: "kept")
}
"#;
    const REPLACEMENT: &str = r#"@fret(1)
export component Main() { host_slot &kept(key: "kept") }
"#;
    const CHILD: &str = r#"@fret(1)
export component Main() {
    state saved: String = "draft"
    out caption: String = saved
    text &editor(saved)
    row
}
"#;

    for (moved, supplied) in [(true, false), (false, false), (false, true)] {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let mut parent = mount(&mut tree, &mut store, "parent", PARENT);
        let mut child = mount(&mut tree, &mut store, "child", CHILD);
        let root = child.root();
        let mut authored = child.live_nodes().collect::<Vec<_>>();
        authored.sort_unstable();
        assert_eq!(child.output("caption"), Some(&"draft".into()));
        let old = parent.named_node("old").unwrap();
        let kept = parent.named_node("kept").unwrap();
        let wrapper = tree
            .spawn_child(old, NodeKind::Box, NodeStyle::default())
            .unwrap();
        tree.append_child(wrapper, root).unwrap();
        child.take_delta(&mut store);
        if moved {
            tree.append_child(kept, root).unwrap();
        }

        let replacement = parse_blueprint(REPLACEMENT).unwrap();
        if supplied {
            store
                .reload_mount_group_with(&mut tree, &mut parent, replacement, [&mut child], &mut ())
                .unwrap();
        } else {
            patch_blueprint(&mut tree, &mut store, &mut parent, replacement).unwrap();
        }

        assert_eq!(parent.named_node("kept"), Some(kept));
        assert!(tree.kind(old).is_none());
        assert!(tree.kind(wrapper).is_none());
        if moved {
            assert_eq!(tree.parent(root), Some(kept));
            assert!(child.tracks_changes(&store));
            assert_eq!(child.output("caption"), Some(&"draft".into()));
            assert!(child.take_delta(&mut store).removed.is_empty());
        } else {
            assert!(tree.kind(root).is_none());
            let retired = !child.tracks_changes(&store);
            let replacement = mount(&mut tree, &mut store, "child", CHILD);
            assert!(retired);
            assert!(child.flush(&mut tree, &mut store).is_err());
            assert!(tree.kind(replacement.root()).is_some());
            assert_eq!(child.take_delta(&mut store).removed, authored);
            assert!(child.take_delta(&mut store).removed.is_empty());
        }
    }
}
