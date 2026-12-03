use std::time::Duration;

use fret_base::{
    BandInsert, BaseRuntime, ControlId, ScrollAnchor, SegmentTree, SizeModel, TreeRow, TreeView,
    TreeViewError, TreeViewSkin, VirtualAxis,
};
use fret_core::{
    ChangeSource, EditMode, EditPhase, InputEvent, KeyCode, KeyStroke, NavDirection, NodeId,
    PointerButton, PointerId, SeatId, UiAction, UiTree,
    behaviors::RowKey,
    input::{DragKindId, DropZone, InputResponse},
    layout::{LayoutPass, ViewportMetrics},
    semantics::{SemanticActionRequest, SemanticsActions, SemanticsRole},
};
use fret_data::{DataStore, UiValue, parse_blueprint, patch::MountedBlueprint};

const SCENE: &str = r#"
action inscribe
template SeedLedger {
    tree_view id=ledger class=specimen row-height=20 on-rename=inscribe width=184 height=80 {
        scroll_view id=cabinet width=184 height=80 scroll-axis=vertical {
            host_slot id=drawers part=content
        }
    }
}
"#;

const ROW_TEMPLATE: &str = r#"
template HerbariumSlip {
    state row_key ""
    state label ""
    box id=leaf_mat class=slip width=184 height=20 part=item {
        box id=hinge width=16 height=20 part=trigger
        box id=paper width=140 height=20 {
            text id=species text="{label}" width=70
            text_input id=inscription part=input width=70 height=20
        }
    }
}
"#;

struct Scene {
    tree: UiTree,
    store: DataStore,
    runtime: BaseRuntime,
    mount: MountedBlueprint,
    id: ControlId,
    root: NodeId,
    viewport: NodeId,
}

impl Scene {
    fn new() -> Self {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let mut runtime = BaseRuntime::default();
        let mount = runtime
            .mount(
                &mut tree,
                &mut store,
                parse_blueprint(SCENE).unwrap(),
                "SeedLedger",
                Default::default(),
            )
            .unwrap();
        let node = |key| {
            mount
                .live_nodes()
                .find(|&node| tree.key(node) == Some(key))
                .unwrap()
        };
        let root = node("ledger");
        let viewport = node("cabinet");
        let id = runtime.control(root).unwrap();
        Self {
            tree,
            store,
            runtime,
            mount,
            id,
            root,
            viewport,
        }
    }

    fn set_rows(&mut self, rows: impl IntoIterator<Item = TreeRow>) {
        self.runtime
            .set_tree_view_rows(&mut self.tree, &mut self.store, self.id, rows)
            .unwrap();
    }

    fn install_skin(&mut self, capacity: usize, drag: Option<DragKindId>) {
        let module = parse_blueprint(ROW_TEMPLATE).unwrap().compile(&[]).unwrap();
        let mut skin = TreeViewSkin::new(module, "HerbariumSlip", capacity).with_overscan(0);
        if let Some(kind) = drag {
            skin = skin.with_drag_kind(kind);
        }
        self.runtime
            .set_tree_view_skin(&mut self.tree, &mut self.store, &self.mount, self.id, skin)
            .unwrap();
        self.layout();
        self.refresh();
        self.layout();
    }

    fn layout(&mut self) {
        self.tree
            .layout(LayoutPass::new(ViewportMetrics::new([184.0, 80.0])));
    }

    fn refresh(&mut self) {
        self.runtime
            .refresh_tree_view(&mut self.tree, &mut self.store, self.id)
            .unwrap();
    }

    fn view(&self) -> &TreeView {
        self.runtime.tree_view(self.id).unwrap()
    }

    fn dispatch(&mut self, event: InputEvent) -> InputResponse {
        self.runtime.dispatch(
            &mut self.tree,
            &mut self.store,
            self.mount.root(),
            event,
            Default::default(),
        )
    }

    fn key(&mut self, key: KeyCode) -> InputResponse {
        self.dispatch(InputEvent::KeyDown {
            stroke: KeyStroke {
                key,
                modifiers: Default::default(),
                physical_key: None,
            },
            repeat: false,
        })
    }

    fn scroll_row(&mut self, index: usize) {
        let offset = [0.0, index as f32 * 20.0];
        let _ = self.tree.set_scroll_offset(self.viewport, offset);
        assert_eq!(self.tree.scroll_offset(self.viewport), offset);
        self.refresh();
    }
}

fn row_key(index: usize) -> RowKey {
    format!("specimen-{index}").into()
}

#[test]
fn replacement_skin_scrolls_ten_thousand_rows_with_persistent_slots() {
    const ROWS: usize = 10_000;
    const SLOTS: usize = 4;
    let mut scene = Scene::new();
    scene.set_rows((0..ROWS).map(|index| TreeRow::new(row_key(index), format!("Species {index}"))));
    scene.install_skin(SLOTS, None);
    let baseline = scene.tree.len();
    let retained: Vec<_> = (0..SLOTS)
        .map(|index| {
            let key = row_key(index);
            let view = scene.view();
            let mount = view.row_mount(&key).unwrap();
            (
                mount.root_instance(),
                view.row_node(&key).unwrap(),
                view.row_path(&key, "label").unwrap(),
            )
        })
        .collect();
    let key = row_key(0);
    let token = scene.view().slot_token(&key).unwrap();
    let (_, node, path) = retained[0];
    let request = SemanticActionRequest::new(&scene.tree, node, SemanticsActions::ACTIVATE, None);
    scene.tree.emit_path_edit(
        node,
        path,
        EditMode::Absolute(UiValue::from("stale label")),
        EditPhase::Commit,
        ChangeSource::Keyboard,
    );
    let action = scene.tree.pending_actions().last().unwrap().clone();
    let guarded = scene
        .view()
        .guard_action(&scene.tree, &scene.store, action)
        .unwrap();
    let mut removals = scene.tree.removal_cursor();

    for offset in 1..=ROWS - SLOTS {
        scene.scroll_row(offset);
        let logical_index = offset + SLOTS - 1;
        let key = row_key(logical_index);
        let view = scene.view();
        let (instance, node, path) = retained[logical_index % SLOTS];
        assert_eq!(view.row_mount(&key).unwrap().root_instance(), instance);
        assert_eq!(view.row_node(&key), Some(node));
        assert_eq!(view.row_path(&key, "label"), Some(path));
        assert_eq!(
            scene.store.get(path),
            Some(&UiValue::from(format!("Species {logical_index}")))
        );
        assert_eq!(view.resident_slots(), SLOTS);
        assert_eq!(scene.tree.len(), baseline);
    }
    assert_eq!(scene.tree.drain_removals(&mut removals).unwrap().count(), 0);
    assert!(!scene.view().accepts_slot_token(token));
    assert!(scene.view().validate_action(&scene.tree, guarded).is_none());
    assert!(
        scene
            .runtime
            .dispatch_semantic(
                &mut scene.tree,
                &mut scene.store,
                scene.mount.root(),
                SeatId::PRIMARY,
                request,
            )
            .is_none()
    );
}

#[test]
fn replacement_skin_requires_an_item_even_without_rows() {
    let mut scene = Scene::new();
    let source = ROW_TEMPLATE.replace("part=item", "");
    let module = parse_blueprint(&source).unwrap().compile(&[]).unwrap();
    let skin = TreeViewSkin::new(module, "HerbariumSlip", 4);
    let baseline = scene.tree.len();
    assert!(matches!(
        scene.runtime.set_tree_view_skin(
            &mut scene.tree,
            &mut scene.store,
            &scene.mount,
            scene.id,
            skin
        ),
        Err(TreeViewError::RowPart { name: "item", .. })
    ));
    assert_eq!(scene.tree.len(), baseline);
}

fn child(key: &str, label: &str, parent: &str) -> TreeRow {
    let mut row = TreeRow::new(key, label);
    row.parent = Some(parent.into());
    row
}

#[test]
fn search_exposes_ancestor_guides_and_sticky_metadata_then_restores_expansion() {
    let mut scene = Scene::new();
    scene.set_rows([
        TreeRow::new("forest", "Forest"),
        child("oak", "Oak", "forest"),
        child("spruce", "👩‍🌾 Spruce", "forest"),
        TreeRow::new("grass", "Grass"),
        TreeRow::new("meadow", "Meadow"),
        TreeRow::new("moss", "Moss"),
        TreeRow::new("path", "Path"),
    ]);
    scene.install_skin(4, None);
    scene
        .runtime
        .set_tree_view_filter(&mut scene.tree, &mut scene.store, scene.id, "spu")
        .unwrap();
    assert_eq!(
        scene
            .view()
            .visible_keys()
            .map(RowKey::as_str)
            .collect::<Vec<_>>(),
        ["forest", "spruce"]
    );
    let info = scene.view().row_info("spruce").unwrap();
    assert_eq!(info.matched.unwrap().grapheme_ranges, [2..4, 5..6]);
    assert_eq!(
        (info.depth, info.position_in_set, info.size_of_set),
        (1, 1, 1)
    );
    let guides = scene.view().indent_guides("spruce").unwrap();
    assert_eq!(guides.spans[0].ancestor.as_str(), "forest");
    assert_eq!(guides.spans[0].span, 0.0..0.5);
    assert!(scene.view().row_info("forest").unwrap().expanded);
    assert!(!scene.view().row_info("forest").unwrap().row.expanded);

    scene
        .runtime
        .set_tree_view_filter(&mut scene.tree, &mut scene.store, scene.id, "")
        .unwrap();
    assert!(scene.view().row_info("spruce").is_none());
    assert!(!scene.view().row_info("forest").unwrap().expanded);
    let branch = scene.view().row_node("forest").unwrap();
    let expand = SemanticActionRequest::new(&scene.tree, branch, SemanticsActions::EXPAND, None);
    assert!(
        scene
            .runtime
            .dispatch_semantic(
                &mut scene.tree,
                &mut scene.store,
                scene.mount.root(),
                SeatId::PRIMARY,
                expand,
            )
            .is_some()
    );
    scene.layout();
    let row = scene.view().row_node("spruce").unwrap();
    let semantics = scene.tree.semantic_node(row).unwrap();
    assert_eq!(semantics.role, SemanticsRole::TreeItem);
    assert_eq!(
        (
            semantics.level,
            semantics.position_in_set,
            semantics.size_of_set
        ),
        (Some(1), Some(2), Some(2))
    );
    scene.scroll_row(1);
    assert_eq!(scene.view().sticky_parent().unwrap().key.as_str(), "forest");
    assert!(scene.view().row_node("forest").is_none());
    assert_eq!(scene.view().resident_slots(), 4);
}

#[test]
fn logical_keyboard_navigation_and_ime_rename_keep_the_editors_slot() {
    let mut scene = Scene::new();
    scene.set_rows((0..12).map(|index| {
        let mut row = TreeRow::new(row_key(index), format!("Species {index}"));
        row.disabled = index == 1;
        row
    }));
    scene.install_skin(5, None);
    assert!(
        scene
            .tree
            .set_focus_for_seat(scene.mount.root(), SeatId::PRIMARY, scene.root)
    );
    assert!(scene.key(KeyCode::Arrow(NavDirection::Down)).consumed);
    let target = scene.view().row_node(&row_key(2)).unwrap();
    assert_eq!(
        scene
            .tree
            .semantic_node(scene.root)
            .unwrap()
            .active_descendant,
        Some(target)
    );
    assert!(scene.key(KeyCode::End).consumed);
    let target = scene.view().row_node(&row_key(11)).unwrap();
    assert_eq!(
        scene
            .tree
            .semantic_node(scene.root)
            .unwrap()
            .active_descendant,
        Some(target)
    );
    assert_eq!(scene.tree.focused(), Some(scene.root));
    assert!(scene.key(KeyCode::Enter).consumed);
    assert_eq!(
        scene
            .runtime
            .state(scene.id)
            .unwrap()
            .accepted_value()
            .as_str(),
        Some(row_key(11).as_str())
    );

    assert!(scene.key(KeyCode::Home).consumed);
    let key = row_key(0);
    let token = scene.view().slot_token(&key).unwrap();
    assert!(scene.key(KeyCode::Function(2)).consumed);
    let editor = scene.tree.focused().unwrap();
    assert_ne!(editor, scene.root);
    assert!(scene.tree.is_text_editing(editor));
    assert!(
        scene
            .dispatch(InputEvent::ImePreedit {
                text: "りん".into(),
                selection_utf16: None
            })
            .consumed
    );
    assert!(scene.key(KeyCode::Enter).consumed);
    assert!(scene.tree.marked_range_utf16(editor).is_some());
    assert!(scene.tree.pending_actions().is_empty());

    scene.scroll_row(8);
    assert_eq!(scene.view().slot_token(&key), Some(token));
    assert_eq!(scene.tree.focused(), Some(editor));
    assert_eq!(scene.view().resident_slots(), 5);
    assert!(scene.dispatch(InputEvent::TextCommit("林".into())).consumed);
    assert!(scene.key(KeyCode::Enter).consumed);
    let actions = scene.store.drain_actions(&mut scene.tree);
    let [
        UiAction::Trigger {
            source,
            payload: Some(UiValue::Object(fields)),
            ..
        },
    ] = actions.as_slice()
    else {
        panic!("expected a single rename intent, got {actions:?}");
    };
    assert_eq!(*source, editor);
    assert_eq!(
        fields.get("key").and_then(UiValue::as_str),
        Some(key.as_str())
    );
    assert_eq!(fields.get("label").and_then(UiValue::as_str), Some("林"));
    assert_eq!(scene.tree.focused(), Some(scene.root));
}

#[test]
fn wheel_refreshes_the_virtual_window_while_the_rename_editor_stays_pinned() {
    let mut scene = Scene::new();
    scene.set_rows((0..24).map(|index| TreeRow::new(row_key(index), format!("Species {index}"))));
    scene.install_skin(6, None);
    assert!(scene.tree.set_focus_in(scene.mount.root(), scene.root));
    assert!(scene.key(KeyCode::Home).consumed);
    let key = row_key(0);
    let token = scene.view().slot_token(&key).unwrap();
    let row = scene.view().row_node(&key).unwrap();
    assert!(scene.key(KeyCode::Function(2)).consumed);
    let editor = scene.tree.focused().unwrap();
    assert!(
        scene
            .dispatch(InputEvent::TextCommit("Cedar".into()))
            .consumed
    );

    assert!(scene.view().row_node(&row_key(8)).is_none());
    assert!(
        scene
            .dispatch(InputEvent::Wheel {
                id: PointerId::Mouse,
                point: [30.0, 35.0],
                delta: [0.0, 160.0],
                modifiers: Default::default(),
            })
            .consumed
    );
    assert_eq!(scene.tree.scroll_offset(scene.viewport)[1], 160.0);
    for index in 8..12 {
        assert!(
            scene.view().row_node(&row_key(index)).is_some(),
            "row {index} was not mounted"
        );
    }
    assert_eq!(scene.view().slot_token(&key), Some(token));
    assert_eq!(scene.view().row_node(&key), Some(row));
    assert_eq!(scene.tree.focused(), Some(editor));
    assert_eq!(scene.tree.text_edit(editor).unwrap().draft(), "Cedar");
}

#[test]
fn drop_zones_reject_cycles_and_expand_after_a_caller_clocked_dwell() {
    let mut scene = Scene::new();
    let mut moving = TreeRow::new("moving", "Moving");
    moving.expanded = true;
    scene.set_rows([
        moving,
        child("nested", "Nested", "moving"),
        TreeRow::new("target", "Target"),
        child("hidden", "Hidden", "target"),
    ]);
    scene.install_skin(4, Some(DragKindId(7)));
    let source = scene.view().row_node("moving").unwrap();
    let descendant = scene.view().row_node("nested").unwrap();
    let target = scene.view().row_node("target").unwrap();
    let position = |node, fraction| {
        let bounds = scene.tree.bounds(node).unwrap();
        [bounds.x + 120.0, bounds.y + bounds.height * fraction]
    };
    let start = position(source, 0.5);
    let cycle = position(descendant, 0.5);
    let before = position(target, 0.1);
    let after = position(target, 0.9);
    let inside = position(target, 0.5);
    let event = |point| InputEvent::PointerMove {
        id: PointerId::Mouse,
        point,
        delta: [0.0, 20.0],
    };
    let _ = scene.dispatch(InputEvent::PointerDown {
        id: PointerId::Mouse,
        point: start,
        button: PointerButton::Primary,
    });
    let _ = scene.dispatch(event(cycle));
    assert!(scene.tree.drag_session().is_some());
    assert_eq!(scene.tree.drag_over(), None);
    let _ = scene.dispatch(event(before));
    assert_eq!(scene.tree.drag_over(), Some((target, DropZone::Before)));
    let _ = scene.dispatch(event(after));
    assert_eq!(scene.tree.drag_over(), Some((target, DropZone::After)));
    let _ = scene.dispatch(event(inside));
    assert_eq!(scene.tree.drag_over(), Some((target, DropZone::Inside)));
    scene.runtime.advance(
        &mut scene.tree,
        &mut scene.store,
        1,
        Duration::from_millis(499),
    );
    assert!(scene.view().row_info("hidden").is_none());
    scene.runtime.advance(
        &mut scene.tree,
        &mut scene.store,
        2,
        Duration::from_millis(1),
    );
    assert!(scene.view().row_info("hidden").is_some());
    scene.layout();
    let _ = scene.dispatch(InputEvent::PointerUp {
        id: PointerId::Mouse,
        point: inside,
        button: PointerButton::Primary,
    });
    assert!(scene.store.drain_actions(&mut scene.tree).iter().any(|action| matches!(
        action, UiAction::DragDrop { source: Some(from), target: to, zone: DropZone::Inside, payload, .. }
            if *from == source && *to == target && payload.text.as_deref() == Some("moving")
    )));
}

#[test]
fn segment_sums_recover_small_bands_and_virtual_plans_follow_the_end() {
    let mut tree = SegmentTree::new(vec![1e18, 1.0, 3.0]).unwrap();
    assert!(tree.resize(0, 1.0).is_some());
    assert_eq!(
        (tree.prefix(1), tree.prefix(2), tree.total()),
        (1.0, 2.0, 5.0)
    );
    assert_eq!(tree.lookup(2.0), 2);
    assert_eq!(tree.lookup(5.0), 3);
    assert!(tree.resize(1, f64::INFINITY).is_none());
    assert_eq!(tree.total(), 5.0);

    let mut axis = VirtualAxis::new(6, 2, SizeModel::Variable(tree)).unwrap();
    let frame = axis.begin_frame(3.0, 2.0, ScrollAnchor::End);
    axis.append(BandInsert::Variable(&[5.0])).unwrap();
    let plan = axis.plan(&frame, 1, &[2], &[0]);
    assert_eq!(plan.visible, 6..8);
    assert_eq!(plan.window, 4..8);
    assert_eq!(plan.pinned_indices, [0, 2]);
    assert_eq!((plan.scroll_offset, plan.scroll_delta), (8.0, 5.0));
}
