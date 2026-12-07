use fret_base::{
    BaseRuntime, ControlEvent, ControlId, ControlInput, EditKey, TreeRow, TreeViewSkin,
    WriteOutcome, WriteRejection,
};
use fret_core::{
    ChangeSource, EditMode, EditPhase, InputEvent, KeyCode, KeyStroke, Modifiers, NavDirection,
    NodeId, NodeKind, PointerButton, PointerId, PseudoState, SeatId, UiAction, UiTree,
    input::{
        DragKindId, DragPayload, DropZone, InputDeviceId, PhysicalSequenceId, PointerSequenceKey,
    },
    layout::{LayoutPass, ViewportMetrics},
};
use fret_data::{DataStore, UiValue, parse_blueprint, patch::MountedBlueprint};

struct Scene {
    tree: UiTree,
    store: DataStore,
    runtime: BaseRuntime,
    mount: MountedBlueprint,
    control: ControlId,
}

impl Scene {
    fn new(source: &str) -> Self {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let show_b = store.path("show_b");
        assert!(store.set(show_b, UiValue::Bool(true)));
        let mut runtime = BaseRuntime::default();
        let mount = runtime
            .mount(
                &mut tree,
                &mut store,
                parse_blueprint(source).unwrap(),
                "Main",
                Default::default(),
            )
            .unwrap();
        let node = tree.find_by_key(mount.root(), "control").unwrap();
        let control = runtime.control(node).unwrap();
        Self {
            tree,
            store,
            runtime,
            mount,
            control,
        }
    }

    fn node(&self, key: &str) -> NodeId {
        self.tree.find_by_key(self.mount.root(), key).unwrap()
    }

    fn control_node(&self) -> NodeId {
        self.node("control")
    }

    fn dispatch(&mut self, event: InputEvent) {
        self.runtime.dispatch(
            &mut self.tree,
            &mut self.store,
            self.mount.root(),
            event,
            Default::default(),
        );
    }

    fn activate(&mut self, name: &str, seat: SeatId, shift: bool) -> EditKey {
        let target = self.node(name);
        self.tree.set_input_modifiers(Modifiers {
            shift,
            ..Default::default()
        });
        self.runtime
            .handle(
                &mut self.tree,
                &mut self.store,
                self.mount.root(),
                ControlInput {
                    target,
                    seat,
                    source: ChangeSource::Programmatic,
                    event: ControlEvent::Activate,
                },
            )
            .expect("option activation submits a selection")
    }

    fn key(&mut self, key: KeyCode, shift: bool) {
        self.dispatch(InputEvent::KeyDown {
            stroke: KeyStroke::logical(
                key,
                Modifiers {
                    shift,
                    ..Default::default()
                },
            ),
            repeat: false,
        });
    }

    fn selection(&self, expected: &[&str]) {
        let expected = expected
            .iter()
            .copied()
            .map(UiValue::from)
            .collect::<Vec<_>>();
        assert_eq!(
            self.runtime
                .state(self.control)
                .unwrap()
                .accepted_value()
                .as_list(),
            Some(expected.as_slice())
        );
    }

    fn layout(&mut self) {
        self.tree
            .layout(LayoutPass::new(ViewportMetrics::new([200.0, 100.0])));
    }

    fn row_center(&self, key: &str) -> [f32; 2] {
        let row = self.tree_row(key);
        let rect = self.tree.bounds(row).unwrap();
        [rect.x + rect.width / 2.0, rect.y + rect.height / 2.0]
    }

    fn tree_row(&self, key: &str) -> NodeId {
        self.runtime
            .tree_view(self.control)
            .unwrap()
            .row_node(key)
            .unwrap()
    }
}

const LISTBOX: &str = r#"
@fret(1)
template Main {
    listbox {
        key: "control"
        multiple: true
        text @part(option) { key: "a"; item-key: "a"; value: "A" }
        text @part(option) { key: "b"; item-key: "b"; value: "B" }
        text @part(option) { key: "c"; item-key: "c"; value: "C" }
    }
}
"#;

#[test]
fn listbox_shift_range_skips_a_live_disabled_row() {
    let mut scene = Scene::new(LISTBOX);
    let root = scene.control_node();
    assert!(scene.tree.set_focus_in(scene.mount.root(), root));
    scene.key(KeyCode::Home, false);
    scene.key(KeyCode::Space, false);
    scene.selection(&["a"]);
    let b = scene.node("b");
    scene.tree.set_pseudo_state(b, PseudoState::DISABLED, true);

    scene.key(KeyCode::End, true);

    scene.selection(&["a", "c"]);
}

#[test]
fn listbox_reanchors_a_live_disabled_anchor_in_presentation_order() {
    let source = LISTBOX.replace("\"a\"", "\"z\"").replace("\"c\"", "\"a\"");
    let mut scene = Scene::new(&source);
    scene.activate("z", SeatId::PRIMARY, false);
    let z = scene.node("z");
    scene.tree.set_pseudo_state(z, PseudoState::DISABLED, true);

    scene.activate("a", SeatId::PRIMARY, true);

    scene.selection(&["b", "a"]);
}

#[test]
fn listbox_reanchors_a_removed_anchor_in_presentation_order() {
    let source = LISTBOX.replace(
        "text @part(option) { key: \"b\"; item-key: \"b\"; value: \"B\" }",
        "if (show_b) { text @part(option) { key: \"b\"; item-key: \"b\"; value: \"B\" } }",
    );
    let mut scene = Scene::new(&source);
    let show_b = scene.store.path("show_b");
    scene.activate("b", SeatId::PRIMARY, false);
    scene.selection(&["b"]);
    assert!(scene.store.set(show_b, UiValue::Bool(false)));
    scene
        .runtime
        .flush(&mut scene.tree, &mut scene.store, &mut scene.mount)
        .unwrap();

    scene.activate("a", SeatId::PRIMARY, true);

    scene.selection(&["a", "c"]);
}

#[test]
fn listbox_shift_anchors_are_independent_for_two_seats() {
    let mut scene = Scene::new(LISTBOX);
    let second = SeatId(7);
    scene.activate("a", SeatId::PRIMARY, false);
    scene.activate("c", second, false);

    scene.activate("b", SeatId::PRIMARY, true);
    scene.selection(&["a", "b"]);
    scene.activate("b", second, true);
    scene.selection(&["b", "c"]);
}

#[test]
fn listbox_shift_range_keeps_its_anchor_when_a_new_selection_is_rejected() {
    let source = LISTBOX.replace("multiple: true", "multiple: true\nvalue <=> selection");
    let mut scene = Scene::new(&source);
    let path = scene.store.path("selection");
    let accepted = UiValue::List([UiValue::from("a")].into());
    let first = scene.activate("a", SeatId::PRIMARY, false);
    drop(scene.store.publish_frame(&mut scene.tree, []).unwrap());
    assert!(scene.store.set(path, accepted.clone()));
    let revision = scene.store.revision(path).unwrap();
    assert!(scene.runtime.acknowledge_write(
        &mut scene.tree,
        &mut scene.store,
        first,
        WriteOutcome::Accepted {
            canonical: accepted,
            revision,
        },
    ));

    let rejected = scene.activate("c", SeatId::PRIMARY, false);
    drop(scene.store.publish_frame(&mut scene.tree, []).unwrap());
    assert!(scene.runtime.acknowledge_write(
        &mut scene.tree,
        &mut scene.store,
        rejected,
        WriteOutcome::Rejected(WriteRejection {
            code: "locked".into(),
            message: "Selection is locked".into(),
        }),
    ));
    scene.selection(&["a"]);

    let range = scene.activate("b", SeatId::PRIMARY, true);
    let actions = scene
        .store
        .publish_frame(&mut scene.tree, [])
        .unwrap()
        .into_actions()
        .collect::<Vec<_>>();
    assert!(actions.iter().any(|action| matches!(action,
        UiAction::SetPath { phase: EditPhase::Commit, mode: EditMode::Absolute(UiValue::List(values)), .. }
            if scene.runtime.edit_key_for_action(action) == Some(range)
                && values.as_ref() == [UiValue::from("a"), UiValue::from("b")]
    )));
}

fn tree_scene(rows: impl IntoIterator<Item = TreeRow>) -> Scene {
    let mut scene = Scene::new(
        r#"
        @fret(1)
        template Main {
            tree_view {
                key: "control"
                selection-mode: "multiple"
                row-height: 20
                width: 180px
                height: 100px
                scroll_view {
                    scroll-axis: "vertical"
                    width: 180px
                    height: 100px
                    host_slot @part(content) { key: "content" }
                }
            }
        }
        template Row {
            state row_key: RowKey = ""
            state label: String = ""
            box @part(item) {
                width: 180px
                height: 20px
                box { width: 180px; height: 20px }
            }
        }
    "#,
    );
    let row_template = scene.mount.module().clone();
    scene
        .runtime
        .set_tree_view_rows(&mut scene.tree, &mut scene.store, scene.control, rows)
        .unwrap();
    scene.layout();
    scene
        .runtime
        .set_tree_view_skin(
            &mut scene.tree,
            &mut scene.store,
            &scene.mount,
            scene.control,
            TreeViewSkin::new(row_template, "Row", 4).with_drag_kind(DragKindId(7)),
        )
        .unwrap();
    scene.layout();
    scene
}

#[test]
fn tree_selection_follows_preorder_when_model_rows_arrive_out_of_order() {
    let mut branch = TreeRow::new("branch", "Branch");
    branch.expanded = true;
    let mut child = TreeRow::new("child", "Child");
    child.parent = Some(branch.key.clone());
    let mut scene = tree_scene([child, branch, TreeRow::new("peer", "Peer")]);
    let root = scene.control_node();
    assert!(scene.tree.set_focus_in(scene.mount.root(), root));
    scene.key(KeyCode::Home, false);
    scene.key(KeyCode::Space, false);
    scene.key(KeyCode::Arrow(NavDirection::Down), true);
    scene.selection(&["branch", "child"]);
}

#[test]
fn tree_drag_arms_and_hovers_while_an_unrelated_transfer_is_active() {
    let mut scene = tree_scene([
        TreeRow::new("source", "Source"),
        TreeRow::new("target", "Target"),
    ]);
    let root = scene.mount.root();
    let source = scene.tree_row("source");
    let target = scene.tree_row("target");

    let unrelated = scene.tree.spawn(NodeKind::Box, Default::default());
    scene.tree.append_child(root, unrelated).unwrap();
    scene
        .tree
        .set_drag_source(unrelated, Some(DragPayload::new(DragKindId(99), 1)));
    let key = PointerSequenceKey {
        device: InputDeviceId(99),
        pointer: PointerId::Mouse,
        button: PointerButton::Primary,
        sequence: PhysicalSequenceId(1),
    };
    let gesture = scene
        .tree
        .begin_pointer_sequence(root, SeatId::PRIMARY, key, [0.0; 2], 0)
        .unwrap();
    scene
        .tree
        .register_transfer_drag_candidate(gesture, unrelated, 1, 5.0, true)
        .unwrap();
    let _ = scene.tree.seal_pointer_sequence(gesture);
    assert!(scene.tree.transfer_drag(key).is_some());

    let start = scene.row_center("source");
    let end = scene.row_center("target");
    scene.dispatch(InputEvent::PointerDown {
        id: PointerId::Mouse,
        button: PointerButton::Primary,
        point: start,
    });
    scene.dispatch(InputEvent::PointerMove {
        id: PointerId::Mouse,
        point: end,
        delta: [end[0] - start[0], end[1] - start[1]],
    });

    assert!(scene.tree.drag_source_active(source));
    assert_eq!(
        scene.tree.state_attr(target, "data-drop-zone"),
        Some("inside")
    );
    scene.dispatch(InputEvent::PointerUp {
        id: PointerId::Mouse,
        button: PointerButton::Primary,
        point: end,
    });
    assert!(!scene.tree.drag_source_active(source));
    assert!(scene.tree.transfer_drag(key).is_some());
}

#[test]
fn concurrent_tree_drags_keep_their_own_targets_and_cycle_policy() {
    let mut branch = TreeRow::new("branch", "Branch");
    branch.expanded = true;
    let mut child = TreeRow::new("child", "Child");
    child.parent = Some(branch.key.clone());
    let mut scene = tree_scene([branch, child, TreeRow::new("peer", "Peer")]);
    let target = scene.tree_row("child");
    let branch = scene.tree_row("branch");
    let peer = scene.tree_row("peer");
    let first = PointerId::Mouse;
    let second = PointerId::Pen(7);
    let button = PointerButton::Primary;
    let point = scene.row_center("child");
    for (id, key) in [(first, "branch"), (second, "peer")] {
        scene.dispatch(InputEvent::PointerDown {
            id,
            button,
            point: scene.row_center(key),
        });
    }
    scene.dispatch(InputEvent::PointerMove {
        id: first,
        point,
        delta: [0.0, 20.0],
    });
    assert!(scene.tree.drag_source_active(branch));
    assert_eq!(scene.tree.state_attr(target, "data-drop-zone"), None);
    scene.dispatch(InputEvent::PointerMove {
        id: second,
        point,
        delta: [0.0, -20.0],
    });
    assert!(scene.tree.drag_source_active(peer));
    assert_eq!(
        scene.tree.state_attr(target, "data-drop-zone"),
        Some("inside")
    );

    scene.dispatch(InputEvent::PointerUp {
        id: first,
        button,
        point,
    });
    assert!(!scene.tree.drag_source_active(branch));
    assert!(scene.tree.drag_source_active(peer));
    assert_eq!(
        scene.tree.state_attr(target, "data-drop-zone"),
        Some("inside")
    );
    let actions = scene
        .store
        .publish_frame(&mut scene.tree, [])
        .unwrap()
        .into_actions()
        .collect::<Vec<_>>();
    assert!(
        matches!(actions.as_slice(), [UiAction::DragCancel { source, .. }] if *source == branch)
    );

    scene.dispatch(InputEvent::PointerUp {
        id: second,
        button,
        point,
    });
    assert!(!scene.tree.drag_source_active(peer));
    assert_eq!(scene.tree.state_attr(target, "data-drop-zone"), None);
    let actions = scene
        .store
        .publish_frame(&mut scene.tree, [])
        .unwrap()
        .into_actions()
        .collect::<Vec<_>>();
    assert!(actions.iter().any(|action| matches!(action,
        UiAction::DragDrop { source: Some(source), target: node, zone: DropZone::Inside, .. }
            if *source == peer && *node == target
    )));
}
