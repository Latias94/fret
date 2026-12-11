use crate::fixture::find_by_key;

use std::{
    num::NonZeroU32,
    sync::{Arc, Mutex},
    time::Duration,
};

use fret_base::{
    BandInsert, BaseRuntime, CONTROL_TAGS, ControlId, ScrollAnchor, SegmentTree, SizeModel,
    TreeRow, TreeView, TreeViewError, TreeViewSkin, UiSurfaceRuntime, VirtualAxis,
};
use fret_core::{
    ChangeSource, EditMode, EditPhase, FrameDiagnosticRecord, FrameDiagnosticSink, FrameStage,
    InputEvent, KeyCode, KeyStroke, NavDirection, NodeId, NodeKind, NodeStyle, PointerButton,
    PointerId, SeatId, TreeId, UiAction, UiTree,
    behaviors::RowKey,
    input::{CueId, CueSpec, CueTrigger, DragKindId, DropTarget, DropZone, InputResponse},
    layout::{LayoutPass, Length, Position, ViewportMetrics},
    paint::PaintCache,
    semantics::{SemanticActionRequest, SemanticsActions, SemanticsFlags, SemanticsRole},
    text::TextLayoutCache,
};
use fret_data::{
    ActionPermission, BlueprintDraft, DataStore, GpuSurfaceBounds, MountId, SandboxPolicy,
    SurfaceEnvironment, UiValue,
    frame::{SurfaceFrame, SurfaceFrameInput},
    parse_blueprint,
    patch::{EnvironmentScope, MountOptions, MountedBlueprint},
};
use fret_render::DrawList;

const SCENE: &str = r#"
@fret(1)
tokens RowTokens as row_tokens { opacity: Number = 1.0 }
action inscribe(key: String, label: String) = "inscribe"
component Ledger() wraps headless::TreeView {
    event rename(key: String, label: String)
    event drop(sources: List<String>, target: String, zone: String)
    event delete(List<String>)
    event activate(String)
    event expand(key: String, expanded: Bool)
    event select(List<String>)
    tree_view(key: "ledger", row_height: 20, w: 184px, h: 80px) { slot }
}
export component SeedLedger() {
    Ledger &ledger {
        on rename(key: row, label: label) => emit inscribe(key: row, label: label)
        scroll_view &cabinet(key: "cabinet", w: 184px, h: 80px, axis: .y) {
            host_slot &drawers(key: "drawers", w: .fill, h: .fit) as export part content
        }
    }
}
"#;

const ROW_TEMPLATE: &str = r#"
@fret(1)
tokens RowTokens as row_tokens { opacity: Number = 1.0 }
export component HerbariumSlip() {
    state row_key: String = ""
    state label: String = ""
    row &leaf_mat(key: "leaf_mat", w: 184px, h: 20px, opacity: $row_tokens.opacity) as export part item {
        row &hinge(key: "hinge", w: 16px, h: 20px) as export part trigger
        row &paper(key: "paper", w: 140px, h: 20px) {
            text &species(label, key: "species", w: 70px)
            text &inscription("", key: "inscription", w: 70px, h: 20px) as export part input
        }
    }
}
"#;

fn row_template_body() -> &'static str {
    &ROW_TEMPLATE[ROW_TEMPLATE.find("export component").unwrap()..]
}

fn with_drop_action(source: &str) -> String {
    source
        .replace(
            "@fret(1)",
            "@fret(1)\naction move_rows(sources: List<String>, target: String, zone: String)",
        )
        .replace(
            "Ledger &ledger {",
            "Ledger &ledger {\n        on drop(sources: sources, target: target, zone: zone) => emit move_rows(sources: sources, target: target, zone: zone)",
        )
}

fn with_delete_action(source: &str) -> String {
    source
        .replace("@fret(1)", "@fret(1)\naction remove_rows(List<String>)")
        .replace(
            "Ledger &ledger {",
            "Ledger &ledger {\n        on delete(keys) => emit remove_rows(keys)",
        )
}

struct Scene {
    tree: UiTree,
    store: DataStore,
    runtime: BaseRuntime,
    mount: MountedBlueprint,
    source: String,
    id: ControlId,
    root: NodeId,
    viewport: NodeId,
    height: f32,
}

impl Scene {
    fn new() -> Self {
        Self::from_source(SCENE)
    }

    fn from_source(source: &str) -> Self {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        for (name, value) in [
            ("selection", UiValue::List([].into())),
            ("skin", UiValue::from("")),
            ("capacity", UiValue::Null),
            ("overscan", UiValue::Null),
        ] {
            let path = store.path(name);
            if value != UiValue::Null {
                assert!(store.set(path, value));
            }
        }
        let mut runtime = BaseRuntime::default();
        let mount = runtime
            .mount(
                &mut tree,
                &mut store,
                parse_blueprint(source).unwrap(),
                "SeedLedger",
                Default::default(),
            )
            .unwrap();
        let (root, viewport) = scene_nodes(&tree, &store, &mount);
        let id = runtime.control(root).unwrap();
        Self {
            tree,
            store,
            runtime,
            mount,
            source: source.to_owned(),
            id,
            root,
            viewport,
            height: 80.0,
        }
    }

    fn set_rows(&mut self, rows: impl IntoIterator<Item = TreeRow>) {
        self.runtime
            .set_tree_view_rows(&mut self.tree, &mut self.store, self.id, rows)
            .unwrap();
    }

    fn install_skin(&mut self, capacity: usize, drag: Option<DragKindId>) {
        let drag = drag.map_or_else(String::new, |kind| format!(", drag_kind: {}", kind.0));
        let source = self.source.replace(
            "row_height: 20",
            &format!(
                "row_height: 20, row_template: \"HerbariumSlip\", row_capacity: {capacity}, row_overscan: 0{drag}"
            ),
        ) + row_template_body();
        self.reload_source(&source).unwrap();
        self.layout();
        self.refresh();
        self.layout();
    }

    fn reload_source(&mut self, source: &str) -> Result<(), fret_data::BlueprintError> {
        self.runtime.reload(
            &mut self.tree,
            &mut self.store,
            &mut self.mount,
            parse_blueprint(source)?,
        )?;
        (self.root, self.viewport) = scene_nodes(&self.tree, &self.store, &self.mount);
        self.id = self.runtime.control(self.root).unwrap();
        self.source = source.to_owned();
        Ok(())
    }

    fn layout(&mut self) {
        self.tree
            .layout(LayoutPass::new(ViewportMetrics::new([184.0, self.height])));
    }

    fn refresh(&mut self) {
        self.runtime
            .refresh_tree_view(&mut self.tree, &mut self.store, self.id)
            .unwrap();
    }

    fn frame(&mut self) -> bool {
        UiSurfaceRuntime::new(
            SurfaceFrame {
                tree: &mut self.tree,
                store: &mut self.store,
                text: &mut TextLayoutCache::new(),
                paint_cache: &mut PaintCache::default(),
                draw_list: &mut DrawList::default(),
            },
            &mut self.runtime,
        )
        .step(
            SurfaceFrameInput::new(
                self.mount.root(),
                ViewportMetrics::new([184.0, self.height]),
                1.0,
                0.0,
            ),
            [&mut self.mount],
        )
        .unwrap()
        .motion_busy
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
        assert_eq!(
            self.tree.scroll_offset(self.viewport),
            offset,
            "viewport {:?} bounds {:?}, limit {:?}, children {:?}",
            self.viewport,
            self.tree.bounds(self.viewport),
            self.tree.scroll_limit(self.viewport),
            self.tree.children(self.viewport),
        );
        self.refresh();
    }
}

fn scene_nodes(tree: &UiTree, store: &DataStore, mount: &MountedBlueprint) -> (NodeId, NodeId) {
    let node = |key| {
        mount
            .live_nodes()
            .find(|&node| crate::fixture::matches_key(tree, store, mount, node, key))
            .unwrap()
    };
    (node("ledger"), node("cabinet"))
}

fn row_key(index: usize) -> RowKey {
    format!("specimen-{index}").into()
}

#[test]
fn measured_rows_keep_the_reading_anchor_through_prepend_and_resize() {
    let mut scene = Scene::new();
    let rows = || (0..12).map(|index| TreeRow::new(row_key(index), "Specimen"));
    scene.set_rows(rows());
    scene.install_skin(8, None);
    let first = row_key(0);
    let _ = scene.tree.set_scroll_offset(scene.viewport, [0.0, 47.0]);
    scene.refresh();
    scene
        .runtime
        .set_tree_row_height(
            &mut scene.tree,
            &mut scene.store,
            scene.id,
            &first,
            Some(34.0),
        )
        .unwrap();
    assert_eq!(scene.tree.scroll_offset(scene.viewport)[1], 61.0);

    scene.set_rows([TreeRow::new("prepended", "New")].into_iter().chain(rows()));
    scene.layout();
    scene.refresh();
    scene.layout();
    assert_eq!(scene.tree.scroll_offset(scene.viewport)[1], 81.0);
    let key = row_key(2);
    let root = scene.view().row_mount(&key).unwrap().root();
    assert_eq!(scene.tree.local_bounds(root).unwrap().y, 74.0);
}

fn with_viewport_header() -> String {
    SCENE.replace(
        r#"host_slot &drawers(key: "drawers", w: .fill, h: .fit) as export part content"#,
        r#"row(key: "header", h: 20px)
            host_slot &drawers(key: "drawers", w: .fill, h: .fit) as export part content"#,
    )
}

#[test]
fn tree_window_counts_only_the_rows_below_the_viewport_header() {
    let mut scene = Scene::from_source(&with_viewport_header());
    scene.layout();
    scene.set_rows((0..8).map(|index| TreeRow::new(row_key(index), "Specimen")));
    scene.install_skin(3, None);
    assert_eq!(scene.view().mounted_rows().count(), 3);
    assert!(scene.view().row_node(&row_key(0)).is_some());
    assert!(scene.view().row_node(&row_key(2)).is_some());
    assert!(scene.view().row_node(&row_key(3)).is_none());

    let _ = scene.tree.set_scroll_offset(scene.viewport, [0.0, 20.0]);
    assert!(matches!(
        scene
            .runtime
            .refresh_tree_view(&mut scene.tree, &mut scene.store, scene.id),
        Err(TreeViewError::Pool(
            fret_data::VirtualRowPoolError::Capacity(3)
        ))
    ));
}

#[test]
fn a_short_tree_below_a_header_settles_an_unreachable_reading_anchor() {
    let mut scene = Scene::from_source(&with_viewport_header());
    scene.set_rows([TreeRow::new("oak", "Oak")]);
    scene.install_skin(1, None);
    let token = scene.view().slot_token(&"oak".into()).unwrap();
    assert_eq!(scene.tree.scroll_limit(scene.viewport)[1], 0.0);
    scene.set_rows([TreeRow::new("oak", "White oak")]);

    for _ in 0..2 {
        assert!(!scene.frame());
        assert_eq!(
            scene.tree.surface_wake_demand(scene.mount.root(), 0).demand,
            fret_core::WakeDemand::Parked
        );
        assert_eq!(scene.tree.scroll_offset(scene.viewport)[1], 0.0);
        assert!(scene.view().accepts_slot_token(token));
    }
}

#[test]
fn only_branches_expose_expansion_semantics() {
    let mut scene = Scene::new();
    let branch = TreeRow::new("branch", "Branch");
    let mut child = TreeRow::new("child", "Child");
    child.parent = Some(branch.key.clone());
    scene.set_rows([branch, child, TreeRow::new("leaf", "Leaf")]);
    scene.install_skin(4, None);
    let flags = |key| {
        scene
            .tree
            .semantic_node(scene.view().row_node(key).unwrap())
            .unwrap()
            .flags
    };
    assert!(flags("branch").contains(SemanticsFlags::COLLAPSED));
    assert!(!flags("leaf").intersects(SemanticsFlags::EXPANDED | SemanticsFlags::COLLAPSED));
}

#[test]
fn rejected_model_replacement_keeps_the_previous_rows_and_slot_tokens() {
    let mut scene = Scene::new();
    scene.set_rows((0..3).map(|index| TreeRow::new(row_key(index), "Original")));
    scene.install_skin(3, None);
    let token = scene.view().slot_token(&row_key(0)).unwrap();
    let node = scene.view().row_node(&row_key(0)).unwrap();
    let result = scene.runtime.set_tree_view_rows(
        &mut scene.tree,
        &mut scene.store,
        scene.id,
        (10..20).map(|index| TreeRow::new(row_key(index), "Replacement")),
    );
    assert!(matches!(
        result,
        Err(TreeViewError::Pool(
            fret_data::VirtualRowPoolError::Capacity(3)
        ))
    ));
    assert_eq!(
        scene.view().visible_keys().cloned().collect::<Vec<_>>(),
        (0..3).map(row_key).collect::<Vec<_>>()
    );
    assert_eq!(scene.view().row_node(&row_key(0)), Some(node));
    assert!(scene.view().accepts_slot_token(token));
}

#[test]
fn rename_blur_commits_once_without_returning_focus_to_the_tree() {
    let source = SCENE
        .replace("export component SeedLedger() {", "export component SeedLedger() {\n    col {\n        button &other(key: \"other\", value: \"Other\")")
        .trim_end().strip_suffix('}').unwrap().to_owned() + "    }\n}\n";
    let mut scene = Scene::from_source(&source);
    scene.set_rows([TreeRow::new("target", "Original")]);
    scene.install_skin(4, None);
    let other = find_by_key(
        &scene.tree,
        &scene.store,
        &scene.mount,
        scene.mount.root(),
        "other",
    )
    .unwrap();
    assert!(scene.tree.set_focus_in(scene.mount.root(), scene.root));
    assert!(scene.key(KeyCode::Function(2)).consumed);
    scene.dispatch(InputEvent::ImePreedit {
        text: "Changed".into(),
        selection_utf16: None,
    });
    scene.dispatch(InputEvent::TextCommit("New label".into()));
    assert!(scene.tree.set_focus_in(scene.mount.root(), other));
    scene.refresh();
    scene.refresh();
    assert_eq!(scene.tree.focused(), Some(other));
    let actions = scene
        .store
        .publish_frame(&mut scene.tree, [])
        .unwrap()
        .into_actions()
        .collect::<Vec<_>>();
    assert_eq!(
        actions
            .iter()
            .filter(
                |action| matches!(action, UiAction::Trigger { action, payload: Some(value), .. }
        if scene.store.action_interner().resolve(*action) == Some("inscribe")
            && value.as_object().and_then(|value| value["label"].as_str()) == Some("New label"))
            )
            .count(),
        1,
        "{actions:?}"
    );
}

fn bind_selection(scene: &mut Scene, keys: &[&str]) {
    let path = scene.store.path("selection");
    assert!(scene.store.set(
        path,
        UiValue::List(keys.iter().copied().map(UiValue::from).collect())
    ));
    scene
        .runtime
        .flush(&mut scene.tree, &mut scene.store, &mut scene.mount)
        .unwrap();
}

#[test]
fn selected_tree_drag_carries_the_live_model_order_and_rejects_cycles_for_every_source() {
    let source = SCENE
        .replace("@fret(1)", "@fret(1)\nextern selection: List<String>")
        .replace(
            "row_height: 20",
            "row_height: 20, selection_mode: \"multiple\", value <=> selection",
        );
    let source = with_drop_action(&source);
    let mut scene = Scene::from_source(&source);
    let mut branch = TreeRow::new("branch", "Branch");
    branch.expanded = true;
    scene.set_rows([
        branch,
        child("nested", "Nested", "branch"),
        TreeRow::new("peer", "Peer"),
        TreeRow::new("target", "Target"),
        TreeRow::new("offscreen", "Offscreen"),
    ]);
    scene.install_skin(4, Some(DragKindId(7)));
    bind_selection(
        &mut scene,
        &["offscreen", "peer", "stale", "branch", "peer"],
    );
    let point = |key| {
        let rect = scene
            .tree
            .bounds(scene.view().row_node(key).unwrap())
            .unwrap();
        [rect.x + 52.0, rect.y + rect.height / 2.0]
    };
    let selected = point("peer");
    let unselected = point("nested");
    let valid = point("target");
    let id = PointerId::Mouse;
    let button = PointerButton::Primary;
    for (start, expected) in [
        (selected, &["branch", "peer", "offscreen"][..]),
        (unselected, &["nested"][..]),
    ] {
        scene.dispatch(InputEvent::PointerDown {
            id,
            button,
            point: start,
        });
        if start == selected {
            scene.dispatch(InputEvent::PointerMove {
                id,
                point: unselected,
                delta: [0.0, -20.0],
            });
            assert!(scene.tree.drag_session().is_some());
            assert_eq!(
                scene.tree.drag_over(),
                None,
                "a descendant of another selected source"
            );
        }
        scene.dispatch(InputEvent::PointerMove {
            id,
            point: valid,
            delta: [0.0, 40.0],
        });
        let payload = scene.tree.drag_session().unwrap().payload();
        assert_eq!(payload.handles.len(), expected.len());
        assert_eq!(
            payload
                .handles
                .iter()
                .copied()
                .collect::<std::collections::BTreeSet<_>>()
                .len(),
            expected.len()
        );
        assert!(scene.tree.drag_over().is_some());
        scene.dispatch(InputEvent::PointerUp {
            id,
            button,
            point: valid,
        });
        let actions = scene
            .store
            .publish_frame(&mut scene.tree, [])
            .unwrap()
            .into_actions()
            .collect::<Vec<_>>();
        let expected: Vec<_> = expected.iter().copied().map(UiValue::from).collect();
        assert!(actions.iter().any(|action| matches!(action, UiAction::Trigger { action, payload: Some(value), .. }
            if scene.store.action_interner().resolve(*action) == Some("move_rows")
                && value.as_object().is_some_and(|fields| fields["sources"].as_list() == Some(expected.as_slice())))), "{actions:?}");
    }
}

#[test]
fn delete_never_falls_back_from_an_explicit_ineligible_selection() {
    let source = with_delete_action(SCENE)
        .replace("@fret(1)", "@fret(1)\nextern selection: List<String>")
        .replace(
            "row_height: 20",
            "row_height: 20, selection_mode: \"multiple\", value <=> selection",
        );
    let mut scene = Scene::from_source(&source);
    scene.set_rows([
        TreeRow::new("gone", "Gone"),
        TreeRow::new("active", "Active"),
        TreeRow::new("live", "Live"),
    ]);
    scene.install_skin(4, None);
    let active = scene.view().row_node("active").unwrap();
    let rect = scene.tree.bounds(active).unwrap();
    scene.dispatch(InputEvent::PointerDown {
        id: PointerId::Mouse,
        button: PointerButton::Primary,
        point: [rect.x + 52.0, rect.y + 10.0],
    });
    scene.dispatch(InputEvent::PointerCancel {
        id: PointerId::Mouse,
    });
    bind_selection(&mut scene, &["gone", "live"]);
    let mut disabled = TreeRow::new("disabled", "Disabled");
    disabled.disabled = true;
    scene.set_rows([
        TreeRow::new("live", "Live"),
        TreeRow::new("active", "Active"),
        disabled,
    ]);
    for (selected, expected) in [
        (&["gone", "live", "disabled"][..], "live"),
        (&[][..], "active"),
    ] {
        bind_selection(&mut scene, selected);
        assert!(scene.key(KeyCode::Delete).consumed);
        let actions = scene
            .store
            .publish_frame(&mut scene.tree, [])
            .unwrap()
            .into_actions()
            .collect::<Vec<_>>();
        assert!(
            matches!(actions.as_slice(), [UiAction::Trigger { action, payload: Some(value), .. }]
            if scene.store.action_interner().resolve(*action) == Some("remove_rows") && value.as_list() == Some(&[UiValue::from(expected)])),
            "{actions:?}"
        );
    }
    bind_selection(&mut scene, &["gone", "disabled"]);
    scene.key(KeyCode::Delete);
    assert!(
        scene
            .store
            .publish_frame(&mut scene.tree, [])
            .unwrap()
            .actions
            .is_empty()
    );
    scene.set_rows([]);
    scene.key(KeyCode::Delete);
    assert!(
        scene
            .store
            .publish_frame(&mut scene.tree, [])
            .unwrap()
            .actions
            .is_empty()
    );
}

#[test]
fn viewport_sync_retries_the_same_resize_after_an_offscreen_editor_unpins() {
    let mut scene = Scene::from_source(&SCENE.replace("h: 80px", "h: 100vh"));
    scene.height = 60.0;
    scene.layout();
    scene.set_rows((0..10).map(|index| TreeRow::new(row_key(index), "Specimen")));
    scene.install_skin(4, None);
    assert!(
        scene
            .tree
            .set_focus_for_seat(scene.mount.root(), SeatId::PRIMARY, scene.root)
    );
    assert!(scene.key(KeyCode::Function(2)).consumed);
    scene.scroll_row(4);
    assert!(scene.view().row_node(&row_key(0)).is_some());
    assert!(scene.view().row_node(&row_key(7)).is_none());

    scene.height = 80.0;
    scene.layout();
    let result = scene
        .runtime
        .refresh_tree_view(&mut scene.tree, &mut scene.store, scene.id);
    assert!(
        matches!(
            result,
            Err(TreeViewError::Pool(
                fret_data::patch::VirtualRowPoolError::Capacity(4)
            ))
        ),
        "{result:?}"
    );
    assert!(scene.key(KeyCode::Escape).consumed);
    scene.frame();
    assert!(scene.view().row_node(&row_key(0)).is_none());
    assert!(scene.view().row_node(&row_key(7)).is_some());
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
    let source = SCENE.replace(
        "row_height: 20",
        "row_height: 20, row_template: \"HerbariumSlip\", row_capacity: 4",
    ) + &row_template_body().replace(" as export part item", "");
    let baseline = scene.tree.len();
    let error = scene.reload_source(&source).unwrap_err();
    assert!(error.message.contains("item"), "{error}");
    assert_eq!(scene.tree.len(), baseline);

    let module = parse_blueprint(&ROW_TEMPLATE.replace(" as export part item", ""))
        .unwrap()
        .compile(&[])
        .unwrap();
    assert!(matches!(
        scene.runtime.set_tree_view_skin(
            &mut scene.tree,
            &mut scene.store,
            &scene.mount,
            scene.id,
            TreeViewSkin::new(module, "HerbariumSlip", 4),
        ),
        Err(TreeViewError::RowPart { name: "item", .. })
    ));
    assert_eq!(scene.tree.len(), baseline);
}

#[test]
fn declarative_skin_follows_bound_template_capacity_and_overscan() {
    let source = SCENE.replace("@fret(1)", "@fret(1)\nextern readonly skin: String\nextern readonly capacity: Int?\nextern readonly overscan: Int?").replace(
        "row_height: 20",
        r#"row_height: 20, row_template: skin, row_capacity: capacity, row_overscan: overscan"#,
    ) + row_template_body();
    let mut scene = Scene::from_source(&source);
    scene.layout();
    scene.set_rows((0..30).map(|index| TreeRow::new(row_key(index), "Specimen")));
    let set_prop = |scene: &mut Scene, name: &str, value: UiValue| {
        let path = scene.store.path(name);
        assert!(scene.store.set(path, value));
        scene
            .runtime
            .flush(&mut scene.tree, &mut scene.store, &mut scene.mount)
            .unwrap();
    };
    assert_eq!(scene.view().mounted_rows().count(), 0);

    set_prop(&mut scene, "skin", "HerbariumSlip".into());
    assert_eq!(scene.view().mounted_rows().count(), 6);
    set_prop(&mut scene, "overscan", 99_i64.into());
    assert_eq!(scene.view().mounted_rows().count(), 30);
    set_prop(&mut scene, "capacity", 5_i64.into());
    assert_eq!(scene.view().mounted_rows().count(), 5);
    set_prop(&mut scene, "overscan", (-1_i64).into());
    assert_eq!(scene.view().mounted_rows().count(), 4);

    for template in ["Missing", "", "HerbariumSlip"] {
        let old_row = scene.view().row_node(&row_key(0));
        set_prop(&mut scene, "skin", template.into());
        assert_eq!(scene.view().visible_keys().len(), 30);
        assert_eq!(
            scene.view().mounted_rows().count(),
            if template == "HerbariumSlip" { 4 } else { 0 },
        );
        if let Some(node) = old_row {
            assert!(scene.tree.kind(node).is_none());
            assert!(scene.runtime.part_owner(node).is_none());
        }
    }
}

#[test]
fn declarative_skin_retries_a_rejected_capacity_after_viewport_resize() {
    let source = SCENE.replace("@fret(1)", "@fret(1)\nextern readonly capacity: Int?").replace(
        "row_height: 20",
        r#"row_height: 20, row_template: "HerbariumSlip", row_capacity: capacity, row_overscan: 0"#,
    ).replace("h: 80px, axis: .y", "h: 100vh, axis: .y") + row_template_body();
    let mut scene = Scene::from_source(&source);
    let capacity = scene.store.key::<i64>("capacity");
    assert!(scene.store.set_typed(capacity, 4));
    scene
        .runtime
        .flush(&mut scene.tree, &mut scene.store, &mut scene.mount)
        .unwrap();
    scene.layout();
    let key = row_key(0);
    scene.set_rows((0..8).map(|index| TreeRow::new(row_key(index), "Specimen")));
    let old_node = scene.view().row_node(&key).unwrap();
    let old_token = scene.view().slot_token(&key).unwrap();
    assert_eq!(scene.view().mounted_rows().count(), 4);

    assert!(scene.store.set_typed(capacity, 0));
    scene
        .runtime
        .flush(&mut scene.tree, &mut scene.store, &mut scene.mount)
        .unwrap();
    assert_eq!(scene.view().mounted_rows().count(), 4);
    assert_eq!(scene.view().row_node(&key), Some(old_node));
    assert!(scene.view().accepts_slot_token(old_token));

    let root = scene.mount.root();
    let mut text = TextLayoutCache::new();
    let mut paint_cache = PaintCache::default();
    let mut draw_list = DrawList::default();
    for _ in 0..2 {
        UiSurfaceRuntime::new(
            SurfaceFrame {
                tree: &mut scene.tree,
                store: &mut scene.store,
                text: &mut text,
                paint_cache: &mut paint_cache,
                draw_list: &mut draw_list,
            },
            &mut scene.runtime,
        )
        .step(
            SurfaceFrameInput::new(root, ViewportMetrics::new([184.0, 20.0]), 1.0, 0.0),
            [&mut scene.mount],
        )
        .unwrap();
    }
    assert_eq!(scene.view().mounted_rows().count(), 1);
    assert!(scene.view().row_node(&key).is_some());
    assert!(!scene.view().accepts_slot_token(old_token));
    assert!(scene.tree.kind(old_node).is_none());
}

#[test]
fn a_pending_skin_retries_after_row_model_changes_at_fixed_viewport_size() {
    let source = SCENE
        .replace("@fret(1)", "@fret(1)\nextern readonly skin: String")
        .replace(
            "row_height: 20",
            r#"row_height: 20, row_template: skin, row_capacity: 1, row_overscan: 0"#,
        )
        + row_template_body();
    for change in ["replacement", "expansion", "filter", "height"] {
        let mut scene = Scene::from_source(&source);
        scene.layout();
        let mut oak = TreeRow::new("oak", "Oak");
        oak.expanded = true;
        scene.set_rows(std::iter::once(oak).chain((1..8).map(|index| {
            let mut row = TreeRow::new(row_key(index), "Ash");
            if change == "expansion" {
                row.parent = Some("oak".into());
            }
            row
        })));
        let skin = scene.store.path("skin");
        assert!(scene.store.set(skin, "HerbariumSlip".into()));
        scene
            .runtime
            .flush(&mut scene.tree, &mut scene.store, &mut scene.mount)
            .unwrap();
        assert_eq!(scene.view().resident_slots(), 0, "{change}");
        assert!(!scene.frame());

        match change {
            "replacement" => scene.set_rows([TreeRow::new("oak", "Oak")]),
            "expansion" => assert!(
                scene
                    .runtime
                    .set_tree_row_expanded(
                        &mut scene.tree,
                        &mut scene.store,
                        scene.id,
                        "oak",
                        false
                    )
                    .unwrap()
            ),
            "filter" => scene
                .runtime
                .set_tree_view_filter(&mut scene.tree, &mut scene.store, scene.id, "oak")
                .unwrap(),
            "height" => assert!(
                scene
                    .runtime
                    .set_tree_row_height(
                        &mut scene.tree,
                        &mut scene.store,
                        scene.id,
                        "oak",
                        Some(80.0)
                    )
                    .unwrap()
            ),
            _ => unreachable!(),
        }
        assert!(scene.view().row_node("oak").is_some(), "{change}");
        assert_eq!(scene.view().resident_slots(), 1, "{change}");
    }
}

#[test]
fn the_first_pending_skin_row_and_its_recycled_slot_inherit_the_parent_theme() {
    let source = SCENE
        .replace(
            "@fret(1)",
            "@fret(1)\nextern readonly skin: String\ntheme pooled for RowTokens { opacity = 0.5 }",
        )
        .replace(
            r#"host_slot &drawers(key: "drawers", w: .fill, h: .fit) as export part content"#,
            r#"host_slot &drawers(key: "drawers", w: .fill, h: .fit) as export part content @theme(apply: pooled)"#,
        )
        .replace(
            "row_height: 20",
            r#"row_height: 20, row_template: skin, row_capacity: 1, row_overscan: 0"#,
        )
        + row_template_body();
    let mut scene = Scene::from_source(&source);
    scene.layout();
    scene.set_rows((0..8).map(|index| TreeRow::new(row_key(index), "Specimen")));
    let skin = scene.store.path("skin");
    assert!(scene.store.set(skin, "HerbariumSlip".into()));
    scene
        .runtime
        .flush(&mut scene.tree, &mut scene.store, &mut scene.mount)
        .unwrap();
    assert_eq!(scene.view().resident_slots(), 0);

    scene
        .tree
        .node_mut(scene.viewport)
        .unwrap()
        .edit_style(|style| {
            style.h = Some(fret_core::layout::AxisSizing::Fixed(Length::Px(20.0)));
        })
        .unwrap();
    scene.layout();
    scene.refresh();
    let first = scene.view().row_node(&row_key(0)).unwrap();
    assert_eq!(scene.tree.style(first).unwrap().opacity, 0.5);
    scene.layout();
    scene.scroll_row(1);
    assert_eq!(scene.view().row_node(&row_key(1)), Some(first));
    assert_eq!(scene.tree.style(first).unwrap().opacity, 0.5);
}

#[test]
fn declarative_skin_prebuilt_and_later_rows_use_the_shared_environment() {
    let source = SCENE.replace(
        "row_height: 20",
        "row_height: 20, row_template: \"HerbariumSlip\"",
    ) + &row_template_body().replace(
        "state label: String = \"\"",
        r#"state label: String = ""
    state initial_width: Number = $view.w / 1px
    out initial_view_width: Number = initial_width"#,
    );
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut runtime = BaseRuntime::default();
    let surface = tree.spawn(NodeKind::Box, NodeStyle::default());
    store.set_surface_environment(
        &tree,
        surface,
        SurfaceEnvironment::new(ViewportMetrics::new([640.0, 480.0]), 1.0, 1.0),
    );
    let mount = runtime
        .mount(
            &mut tree,
            &mut store,
            parse_blueprint(&source).unwrap(),
            "SeedLedger",
            MountOptions {
                environment: EnvironmentScope::Shared(surface),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(tree.parent(mount.root()), None);
    let outline = find_by_key(&tree, &store, &mount, mount.root(), "ledger").unwrap();
    let id = runtime.control(outline).unwrap();
    assert_eq!(runtime.tree_view(id).unwrap().resident_slots(), 1);
    tree.append_child(surface, mount.root()).unwrap();
    runtime
        .set_tree_view_rows(
            &mut tree,
            &mut store,
            id,
            [TreeRow::new("a", "Chicory"), TreeRow::new("b", "Aster")],
        )
        .unwrap();
    for key in ["a".into(), "b".into()] {
        let row = runtime.tree_view(id).unwrap().row_mount(&key).unwrap();
        assert_eq!(row.presenting_surface(), surface);
        assert_eq!(row.output("initial_view_width"), Some(&UiValue::F64(640.0)));
    }
}

#[test]
fn declarative_skin_reloads_with_the_module_and_rejects_a_missing_template() {
    let source = |opacity, content| {
        SCENE
            .replace(
                "@fret(1)",
                &format!("@fret(1)\nskin SlipSkin {{\n    opacity: {opacity}\n}}"),
            )
            .replace(
                "row_height: 20",
                "row_height: 20, row_template: \"HerbariumSlip\"",
            )
            .replace(
                r#"&drawers(key: "drawers", w: .fill, h: .fit) as export part content"#,
                &format!(
                    r#"&{content}(key: "{content}", w: .fill, h: .fit) as export part content"#
                ),
            )
            + &row_template_body().replace("opacity: $row_tokens.opacity", "skin: SlipSkin")
    };
    let mut scene = Scene::from_source(&source(0.5, "drawers"));
    let key = row_key(0);
    let second = row_key(1);
    scene.set_rows([
        TreeRow::new(key.clone(), "Chicory"),
        TreeRow::new(second.clone(), "Nettle"),
    ]);
    let row_style = |scene: &Scene| {
        let node = scene.view().row_node(&key).unwrap();
        scene.tree.style(node).unwrap().opacity
    };
    let reload = |scene: &mut Scene, source: String| {
        scene
            .runtime
            .reload(
                &mut scene.tree,
                &mut scene.store,
                &mut scene.mount,
                parse_blueprint(&source).unwrap(),
            )
            .unwrap();
    };
    assert_eq!(row_style(&scene), 0.5);
    let first = scene.view().slot_token(&key).unwrap();
    let row = scene.view().row_node(&key).unwrap();
    let semantics = scene.tree.semantics_id(row);
    scene.layout();
    assert!(scene.tree.set_focus_in(scene.mount.root(), scene.root));
    assert!(scene.key(KeyCode::Function(2)).consumed);
    let editor = scene.tree.focused().unwrap();
    assert!(
        scene
            .dispatch(InputEvent::TextCommit("Draft".into()))
            .consumed
    );
    reload(&mut scene, source(0.25, "drawers"));
    assert_eq!(row_style(&scene), 0.25);
    assert_eq!(scene.view().slot_token(&key), Some(first));
    assert_eq!(scene.view().row_node(&key), Some(row));
    assert_eq!(scene.tree.semantics_id(row), semantics);
    assert_eq!(scene.tree.focused(), Some(editor));
    assert_eq!(scene.tree.text_edit(editor).unwrap().draft(), "Draft");

    reload(
        &mut scene,
        source(0.25, "drawers").replace("skin: SlipSkin", "opacity: 0.4"),
    );
    assert_eq!(row_style(&scene), 0.4);
    assert_eq!(scene.view().slot_token(&key), Some(first));
    assert_eq!(scene.tree.semantics_id(row), semantics);
    assert_eq!(scene.tree.focused(), Some(editor));
    assert_eq!(scene.tree.text_edit(editor).unwrap().draft(), "Draft");
    let second_root = scene.view().row_mount(&second).unwrap().root();
    let style = scene.tree.style(second_root).unwrap();
    assert_eq!(style.position, Position::Absolute);
    assert_eq!(style.inset.top, Length::Px(20.0));
    assert!(scene.key(KeyCode::Escape).consumed);

    let retained = scene.view().slot_token(&key).unwrap();
    assert!(
        scene
            .reload_source(&source(0.75, "drawers").replace(
                ", row_template: \"HerbariumSlip\"",
                ", row_template: \"Missing\"",
            ))
            .is_err()
    );
    assert_eq!(row_style(&scene), 0.4);
    assert_eq!(scene.view().slot_token(&key), Some(retained));

    let module = parse_blueprint(ROW_TEMPLATE).unwrap().compile(&[]).unwrap();
    scene
        .runtime
        .set_tree_view_skin(
            &mut scene.tree,
            &mut scene.store,
            &scene.mount,
            scene.id,
            TreeViewSkin::new(module, "HerbariumSlip", 8).with_overscan(0),
        )
        .unwrap();
    let explicit = scene.view().slot_token(&key).unwrap();
    reload(
        &mut scene,
        source(0.75, "drawers").replace(
            ", row_template: \"HerbariumSlip\"",
            ", row_template: \"Missing\"",
        ),
    );
    assert_eq!(row_style(&scene), 1.0);
    assert_eq!(scene.view().slot_token(&key), Some(explicit));
    reload(&mut scene, source(0.25, "replacement"));
    assert_eq!(row_style(&scene), 1.0);
    assert!(!scene.view().accepts_slot_token(explicit));
}

#[test]
fn compatible_tree_skin_reload_admits_all_resident_slots_with_the_parent() {
    #[derive(Default)]
    struct Publications(Mutex<Vec<bool>>);

    impl FrameDiagnosticSink for Publications {
        fn on_stage_boundary(
            &self,
            _: TreeId,
            _: u64,
            _: FrameStage,
            records: &[FrameDiagnosticRecord],
        ) {
            self.0
                .lock()
                .unwrap()
                .extend(records.iter().filter_map(|record| match record {
                    FrameDiagnosticRecord::PublicationBatch { committed, .. } => Some(*committed),
                    _ => None,
                }));
        }
    }

    let source = SCENE
        .replace(
            "row_height: 20",
            "row_height: 20, row_template: \"HerbariumSlip\"",
        )
        .replace(
            r#"host_slot &drawers(key: "drawers", w: .fill, h: .fit) as export part content"#,
            r#"row_host &drawers(key: "drawers", w: .fill, h: .fit) as export part content"#,
        )
        + &row_template_body().replace("opacity: $row_tokens.opacity", "opacity: 1.0");
    let candidate = source.replace("opacity: 1.0)", "opacity: 1.0, isolation: .isolate)");
    let namespace = MountId("mod.tree".into());
    let mut policy = SandboxPolicy::for_mount(namespace.clone());
    policy.allow_action(namespace.qualify("inscribe"), ActionPermission::default());
    policy.gpu_surface = Some(GpuSurfaceBounds {
        attachment_extent: [200, 200],
        max_scale: 1.0,
        max_samples_per_pixel: NonZeroU32::MIN,
    });
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut tags = CONTROL_TAGS.to_vec();
    tags.push(fret_data::schema::TagSpec::new("row_host", &[]));
    store
        .set_gpu_device_limits(fret_data::GpuAdmissionLimits {
            max_isolated_layers: 1,
            ..policy.limits.gpu
        })
        .unwrap();
    let mut mount = BlueprintDraft::new(parse_blueprint(&source).unwrap())
        .mount_with_tags(
            &mut tree,
            &mut store,
            "SeedLedger",
            MountOptions {
                namespace: Some(namespace),
                track_changes: true,
                ..Default::default()
            },
            &policy,
            &tags,
        )
        .unwrap();
    let mut runtime = BaseRuntime::default();
    runtime.attach(&mut tree, &mut store, &mount).unwrap();
    let root = find_by_key(&tree, &store, &mount, mount.root(), "ledger").unwrap();
    let id = runtime.control(root).unwrap();
    runtime
        .set_tree_view_rows(
            &mut tree,
            &mut store,
            id,
            [TreeRow::new("oak", "Oak"), TreeRow::new("ash", "Ash")],
        )
        .unwrap();
    tree.layout(LayoutPass::new(ViewportMetrics::new([184.0, 80.0])));
    runtime
        .refresh_tree_view(&mut tree, &mut store, id)
        .unwrap();
    let module = Arc::clone(mount.module());
    let keys = ["oak".into(), "ash".into()];
    let tokens = keys
        .each_ref()
        .map(|key| runtime.tree_view(id).unwrap().slot_token(key).unwrap());
    let publications = Arc::new(Publications::default());
    tree.set_diagnostic_sink(Some(publications.clone()));
    let error = runtime
        .reload(
            &mut tree,
            &mut store,
            &mut mount,
            parse_blueprint(&candidate).unwrap(),
        )
        .unwrap_err();
    assert!(
        error.message.contains("IsolatedLayers demand of 2"),
        "{error}"
    );
    assert!(Arc::ptr_eq(mount.module(), &module));
    let view = runtime.tree_view(id).unwrap();
    assert_eq!(
        keys.each_ref().map(|key| view.slot_token(key)),
        tokens.map(Some)
    );
    for key in &keys {
        let row = view.row_mount(key).unwrap();
        assert!(Arc::ptr_eq(row.module(), &module));
        assert_eq!(row.gpu_admission_budget().isolated_layers, 0);
    }
    tree.flush_diagnostics(1, FrameStage::Publication);
    assert_eq!(*publications.0.lock().unwrap(), [false]);

    store.set_gpu_device_limits(policy.limits.gpu).unwrap();
    runtime
        .reload(
            &mut tree,
            &mut store,
            &mut mount,
            parse_blueprint(&candidate).unwrap(),
        )
        .unwrap();
    let view = runtime.tree_view(id).unwrap();
    for (key, token) in keys.each_ref().into_iter().zip(tokens) {
        assert_eq!(view.slot_token(key), Some(token));
        let row = view.row_mount(key).unwrap();
        assert!(Arc::ptr_eq(row.module(), mount.module()));
        assert_eq!(row.gpu_admission_budget().isolated_layers, 1);
    }
    tree.flush_diagnostics(2, FrameStage::Publication);
    assert_eq!(*publications.0.lock().unwrap(), [false, true]);
}

#[test]
fn tree_gpu_admission_parks_and_recovers_when_another_mount_releases_its_budget() {
    let source = SCENE
        .replace(
            "@fret(1)",
            "@fret(1)\nskin SlipSkin {\n    isolation: .isolate\n}",
        )
        .replace(
            "row_height: 20",
            r#"row_height: 20, row_template: "HerbariumSlip", row_capacity: 2, row_overscan: 0"#,
        )
        .replace("h: 80px", "h: 100vh")
        .replace("host_slot &drawers", "row_host &drawers")
        + &row_template_body().replace("opacity: $row_tokens.opacity", "skin: SlipSkin");
    let policy = |namespace: &str| {
        let namespace = MountId(namespace.into());
        let mut policy = SandboxPolicy::for_mount(namespace.clone());
        policy.allow_action(namespace.qualify("inscribe"), ActionPermission::default());
        policy.gpu_surface = Some(GpuSurfaceBounds {
            attachment_extent: [200, 200],
            max_scale: 1.0,
            max_samples_per_pixel: NonZeroU32::MIN,
        });
        policy
    };
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let tree_policy = policy("mod.tree");
    store
        .set_gpu_device_limits(fret_data::GpuAdmissionLimits {
            max_isolated_layers: 2,
            ..tree_policy.limits.gpu
        })
        .unwrap();
    let mut tags = CONTROL_TAGS.to_vec();
    tags.push(fret_data::schema::TagSpec::new("row_host", &[]));
    let mount = BlueprintDraft::new(parse_blueprint(&source).unwrap())
        .mount_with_tags(
            &mut tree,
            &mut store,
            "SeedLedger",
            MountOptions {
                namespace: Some(MountId("mod.tree".into())),
                track_changes: true,
                ..Default::default()
            },
            &tree_policy,
            &tags,
        )
        .unwrap();
    let mut blocker = BlueprintDraft::new(
        parse_blueprint("@fret(1)\nexport component Blocker() {\n    row(isolation: .isolate)\n}")
            .unwrap(),
    )
    .mount_with_tags(
        &mut tree,
        &mut store,
        "Blocker",
        MountOptions {
            namespace: Some(MountId("mod.blocker".into())),
            ..Default::default()
        },
        &policy("mod.blocker"),
        &[],
    )
    .unwrap();
    let mut runtime = BaseRuntime::default();
    runtime.attach(&mut tree, &mut store, &mount).unwrap();
    let root = find_by_key(&tree, &store, &mount, mount.root(), "ledger").unwrap();
    let viewport = find_by_key(&tree, &store, &mount, root, "cabinet").unwrap();
    let id = runtime.control(root).unwrap();
    let mut scene = Scene {
        tree,
        store,
        runtime,
        mount,
        source,
        id,
        root,
        viewport,
        height: 20.0,
    };
    scene.layout();
    scene.set_rows([TreeRow::new("oak", "Oak"), TreeRow::new("ash", "Ash")]);
    let token = scene.view().slot_token(&"oak".into()).unwrap();
    assert_eq!(scene.view().mounted_rows().count(), 1);

    scene.height = 40.0;
    scene.layout();
    let error = scene
        .runtime
        .refresh_tree_view(&mut scene.tree, &mut scene.store, id)
        .unwrap_err();
    assert!(
        error.to_string().contains("IsolatedLayers demand of 3"),
        "{error}"
    );
    let _ = scene.tree.take_anim_frame_request();
    for _ in 0..2 {
        assert!(!scene.frame());
        assert_eq!(
            scene.tree.surface_wake_demand(scene.mount.root(), 0).demand,
            fret_core::WakeDemand::Parked
        );
        assert!(scene.view().accepts_slot_token(token));
        assert!(scene.view().row_node("ash").is_none());
    }

    blocker.unmount(&mut scene.tree, &mut scene.store);
    assert!(!scene.frame());
    assert!(scene.view().accepts_slot_token(token));
    assert!(scene.view().row_node("ash").is_some());
}

#[test]
fn incompatible_tree_skin_reload_validates_new_slots_before_replacing_the_old_pool() {
    let source = SCENE.replace(
        "row_height: 20",
        "row_height: 20, row_template: \"HerbariumSlip\"",
    ) + row_template_body();
    let mut scene = Scene::from_source(&source);
    let key = row_key(0);
    scene.set_rows([TreeRow::new(key.clone(), "Chicory")]);
    scene.layout();
    let slot = scene.view().slot_token(&key).unwrap();
    let row = scene.view().row_node(&key).unwrap();
    let semantic = scene.tree.semantics_id(row);
    let admitted = Arc::clone(scene.mount.module());
    let reload = |scene: &mut Scene, source: &str| {
        scene.runtime.reload(
            &mut scene.tree,
            &mut scene.store,
            &mut scene.mount,
            parse_blueprint(source).unwrap(),
        )
    };
    let retagged = source.replace("HerbariumSlip", "ReplacementSlip");
    let invalid = retagged.replace("as export part item", "as export part unused");
    let error = reload(&mut scene, &invalid).unwrap_err();
    assert!(error.message.contains("`item`"), "{error}");
    assert!(Arc::ptr_eq(scene.mount.module(), &admitted));
    assert_eq!(scene.view().slot_token(&key), Some(slot));
    assert_eq!(scene.tree.semantics_id(row), semantic);
    assert!(scene.store.publication_stage().is_none());

    reload(&mut scene, &retagged).unwrap();
    assert!(scene.tree.kind(row).is_none());
    assert!(!scene.view().accepts_slot_token(slot));
    assert!(scene.view().row_node(&key).is_some());
    let mounted_row = scene.view().row_mount(&key).unwrap();
    assert!(Arc::ptr_eq(mounted_row.module(), scene.mount.module()));
}

#[test]
fn a_failed_row_skin_admission_rolls_back_the_authored_source_write() {
    let source = SCENE
        .replace(
            "@fret(1)",
            "@fret(1)\nstate skin: String = \"HerbariumSlip\"",
        )
        .replace(
            "export component SeedLedger() {",
            r#"export component SeedLedger() {
    button(key: "replace") { on click => set skin = "BrokenSlip" }
"#,
        )
        .replace("row_height: 20", "row_height: 20, row_template: skin")
        + row_template_body()
        + &row_template_body()
            .replace("HerbariumSlip", "BrokenSlip")
            .replace("as export part item", "as export part other");
    let mut scene = Scene::from_source(&source);
    let key = row_key(0);
    scene.set_rows([TreeRow::new(key.clone(), "Chicory")]);
    let row = scene.view().row_node(&key).unwrap();
    let token = scene.view().slot_token(&key).unwrap();
    let trigger = find_by_key(
        &scene.tree,
        &scene.store,
        &scene.mount,
        scene.mount.root(),
        "replace",
    )
    .unwrap();
    let revision = scene.store.value_revision();
    assert!(
        scene
            .tree
            .trigger(trigger, &fret_core::EventKind::Click, ChangeSource::Mouse)
    );
    let error = UiSurfaceRuntime::new(
        SurfaceFrame {
            tree: &mut scene.tree,
            store: &mut scene.store,
            text: &mut TextLayoutCache::new(),
            paint_cache: &mut PaintCache::default(),
            draw_list: &mut DrawList::default(),
        },
        &mut scene.runtime,
    )
    .publish([&mut scene.mount], |_, _, _, _| {
        panic!("unadmitted mount delta")
    })
    .unwrap_err();
    assert!(error.message.contains("`item`"), "{error}");
    assert_eq!(scene.store.value_revision(), revision);
    assert_eq!(scene.view().row_node(&key), Some(row));
    assert_eq!(scene.view().slot_token(&key), Some(token));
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
    scene.layout();
    scene.refresh();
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
    scene.layout();
    scene.refresh();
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
    assert!(!scene.tree.has_input_output());

    scene.scroll_row(8);
    assert_eq!(scene.view().slot_token(&key), Some(token));
    assert_eq!(scene.tree.focused(), Some(editor));
    assert_eq!(scene.view().resident_slots(), 5);
    assert!(scene.dispatch(InputEvent::TextCommit("林".into())).consumed);
    assert!(scene.key(KeyCode::Enter).consumed);
    let actions = scene
        .store
        .publish_frame(&mut scene.tree, [])
        .unwrap()
        .into_actions()
        .collect::<Vec<_>>();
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
fn offscreen_tree_focus_reveals_the_key_before_projecting_it() {
    let mut scene = Scene::new();
    scene.set_rows((0..16).map(|index| TreeRow::new(row_key(index), format!("Species {index}"))));
    scene.install_skin(5, None);
    let first = scene.view().row_node(&row_key(0)).unwrap();
    let key = row_key(15);
    assert!(scene.view().row_node(&key).is_none());

    assert!(scene.runtime.focus_tree_item(
        &mut scene.tree,
        scene.mount.root(),
        scene.id,
        &key,
        SeatId::PRIMARY,
    ));
    assert_eq!(scene.tree.focused(), Some(scene.root));
    assert!(scene.tree.scroll_offset(scene.viewport)[1] > 0.0);
    assert!(scene.view().row_node(&key).is_none());
    assert_eq!(
        scene
            .tree
            .semantic_node(scene.root)
            .unwrap()
            .active_descendant,
        Some(first)
    );

    scene.refresh();
    scene.layout();
    scene.refresh();
    let row = scene.view().row_node(&key).unwrap();
    assert_eq!(scene.tree.focused(), Some(scene.root));
    assert_eq!(
        scene
            .tree
            .semantic_node(scene.root)
            .unwrap()
            .active_descendant,
        Some(row)
    );
    assert!(scene.key(KeyCode::Function(2)).consumed);
    let editor = scene.tree.focused().unwrap();
    assert_eq!(scene.view().row_key(editor), Some(&key));
    assert!(scene.tree.is_text_editing(editor));
    assert_eq!(
        scene
            .tree
            .semantic_node(scene.root)
            .unwrap()
            .active_descendant,
        Some(row)
    );
}

#[test]
fn a_settled_disabled_row_releases_the_next_seats_reveal() {
    let mut scene = Scene::new();
    scene.set_rows((0..20).map(|index| TreeRow::new(row_key(index), "Specimen")));
    scene.install_skin(5, None);
    let surface = scene.mount.root();
    let first = row_key(8);
    let second = row_key(16);
    let other = SeatId(7);
    assert!(scene.runtime.focus_tree_item(
        &mut scene.tree,
        surface,
        scene.id,
        &first,
        SeatId::PRIMARY,
    ));
    assert!(
        scene
            .runtime
            .focus_tree_item(&mut scene.tree, surface, scene.id, &second, other)
    );
    scene.refresh();
    let row = scene.view().row_node(&first).unwrap();
    scene
        .tree
        .set_pseudo_state(row, fret_core::PseudoState::DISABLED, true);
    scene.layout();
    scene.refresh();
    assert_eq!(scene.view().pending_focus_key(SeatId::PRIMARY), None);
    assert_eq!(scene.view().pending_focus_key(other), Some(&second));
    for _ in 0..2 {
        scene.refresh();
        scene.layout();
    }
    scene.refresh();
    assert!(scene.view().row_node(&second).is_some());
    assert_eq!(scene.view().pending_focus_key(other), None);
    assert_eq!(scene.tree.focused_for_seat(other), Some(scene.root));
}

#[test]
fn successive_tree_reveals_keep_the_original_unselected_range_anchor() {
    let source = SCENE.replace(
        "row_height: 20",
        "row_height: 20, selection_mode: \"multiple\"",
    );
    let mut scene = Scene::from_source(&source);
    scene.set_rows((0..12).map(|index| TreeRow::new(row_key(index), "Specimen")));
    scene.install_skin(4, None);
    let seat = SeatId::PRIMARY;
    assert!(scene.runtime.focus_tree_item(
        &mut scene.tree,
        scene.mount.root(),
        scene.id,
        &row_key(3),
        seat,
    ));
    scene.refresh();
    assert_eq!(scene.view().pending_focus_key(seat), None);

    for index in 4..6 {
        assert!(
            scene
                .dispatch(InputEvent::KeyDown {
                    stroke: KeyStroke::logical(
                        KeyCode::Arrow(NavDirection::Down),
                        fret_core::Modifiers {
                            shift: true,
                            ..Default::default()
                        },
                    ),
                    repeat: false,
                })
                .consumed
        );
        assert_eq!(scene.view().pending_focus_key(seat), Some(&row_key(index)));
        assert_eq!(
            scene
                .runtime
                .state(scene.id)
                .unwrap()
                .accepted_value()
                .as_list(),
            Some([].as_slice()),
        );
    }

    scene.layout();
    scene.refresh();
    assert_eq!(scene.view().pending_focus_key(seat), None);
    assert_eq!(
        scene
            .runtime
            .state(scene.id)
            .unwrap()
            .accepted_value()
            .as_list(),
        Some(
            [row_key(3), row_key(4), row_key(5)]
                .map(|key| UiValue::from(key.as_str()))
                .as_slice()
        ),
    );
}

#[test]
fn reveal_reserves_the_measured_sticky_parent_height() {
    let mut scene = Scene::new();
    let mut parent = TreeRow::new("parent", "Parent");
    parent.expanded = true;
    scene.set_rows(
        std::iter::once(parent)
            .chain((0..12).map(|index| child(row_key(index).as_str(), "Child", "parent"))),
    );
    scene.install_skin(8, None);
    assert!(
        scene
            .runtime
            .set_tree_row_height(
                &mut scene.tree,
                &mut scene.store,
                scene.id,
                "parent",
                Some(35.0),
            )
            .unwrap()
    );
    scene.layout();
    scene.scroll_row(6);
    assert_eq!(scene.view().sticky_parent().unwrap().key.as_str(), "parent");
    assert!(scene.runtime.focus_tree_item(
        &mut scene.tree,
        scene.mount.root(),
        scene.id,
        &row_key(4),
        SeatId::PRIMARY,
    ));
    assert_eq!(scene.tree.scroll_offset(scene.viewport)[1], 80.0);
}

#[test]
fn rename_keeps_its_begin_name_and_rejects_a_changed_model_version() {
    for edited in [false, true] {
        let mut scene = Scene::new();
        let key = "moss".into();
        scene.set_rows([TreeRow::new("moss", "Moss")]);
        scene.install_skin(5, None);
        let token = scene.view().slot_token(&key).unwrap();
        let label = scene.view().row_path(&key, "label").unwrap();
        assert!(scene.tree.set_focus_in(scene.mount.root(), scene.root));
        assert!(scene.key(KeyCode::Function(2)).consumed);
        let editor = scene.tree.focused().unwrap();
        if edited {
            assert!(
                scene
                    .dispatch(InputEvent::TextCommit("My draft".into()))
                    .consumed
            );
        }
        scene.set_rows([TreeRow::new("moss", "Host name")]);
        assert_eq!(scene.view().slot_token(&key), Some(token));
        assert_eq!(
            scene.store.get(label).and_then(UiValue::as_str),
            Some("Host name")
        );
        let mount = scene.view().row_mount(&key).unwrap();
        let species =
            find_by_key(&scene.tree, &scene.store, mount, mount.root(), "species").unwrap();
        assert!(
            matches!(scene.tree.text_content(species), Some(fret_core::text::TextContent::Plain(text)) if text == "Host name")
        );
        assert_eq!(
            scene.tree.text_edit(editor).unwrap().draft(),
            if edited { "My draft" } else { "Moss" }
        );
        if edited {
            scene.set_rows([TreeRow::new("moss", "Moss")]);
        }
        assert!(scene.key(KeyCode::Enter).consumed);
        assert!(
            scene
                .store
                .publish_frame(&mut scene.tree, [])
                .unwrap()
                .actions
                .is_empty()
        );
    }
}

#[test]
fn delete_during_offscreen_reveal_does_not_target_the_old_active_row() {
    let source = with_delete_action(SCENE);
    let mut scene = Scene::from_source(&source);
    scene.set_rows((0..16).map(|index| TreeRow::new(row_key(index), format!("Species {index}"))));
    scene.install_skin(5, None);
    assert!(scene.runtime.focus_tree_item(
        &mut scene.tree,
        scene.mount.root(),
        scene.id,
        &row_key(15),
        SeatId::PRIMARY
    ));
    let _ = scene.key(KeyCode::Delete);
    assert!(
        scene
            .store
            .publish_frame(&mut scene.tree, [])
            .unwrap()
            .actions
            .is_empty()
    );
    scene.refresh();
    scene.layout();
    scene.refresh();
    assert!(scene.key(KeyCode::Delete).consumed);
    assert!(
        matches!(scene.store.publish_frame(&mut scene.tree, []).unwrap().into_actions().collect::<Vec<_>>().as_slice(), [UiAction::Trigger { payload: Some(UiValue::List(keys)), .. }] if keys.as_ref() == [UiValue::from(row_key(15).as_str())])
    );
}

#[test]
fn tabbing_away_and_back_cancels_an_unsettled_tree_reveal() {
    let mut scene = Scene::new();
    scene.set_rows((0..16).map(|index| TreeRow::new(row_key(index), "Specimen")));
    scene.install_skin(5, None);
    let surface = scene.mount.root();
    let outside = scene
        .tree
        .spawn_child(surface, NodeKind::Box, NodeStyle::default())
        .unwrap();
    scene
        .tree
        .set_control_focus_mode(outside, Some(fret_core::FocusMode::All));
    scene.layout();

    let seat = SeatId::PRIMARY;
    let target = row_key(15);
    assert!(
        scene
            .runtime
            .focus_tree_item(&mut scene.tree, surface, scene.id, &target, seat)
    );
    assert_eq!(scene.view().pending_focus_key(seat), Some(&target));
    let _ = scene.key(KeyCode::Tab);
    assert_eq!(scene.tree.focused(), Some(outside));
    let _ = scene.dispatch(InputEvent::KeyDown {
        stroke: KeyStroke {
            key: KeyCode::Tab,
            modifiers: fret_core::input::Modifiers {
                shift: true,
                ..Default::default()
            },
            physical_key: None,
        },
        repeat: false,
    });
    assert_eq!(scene.tree.focused(), Some(scene.root));
    assert!(scene.view().pending_focus_key(seat).is_none());
    scene.scroll_row(12);
    scene.layout();
    scene.refresh();
    let target_node = scene.view().row_node(&target).unwrap();
    assert_ne!(
        scene
            .tree
            .semantic_node(scene.root)
            .unwrap()
            .active_descendant,
        Some(target_node),
    );
}

#[test]
fn blurring_another_surface_does_not_cancel_inline_rename() {
    let mut scene = Scene::new();
    scene.set_rows([TreeRow::new("moss", "Moss")]);
    scene.install_skin(5, None);
    assert!(scene.tree.set_focus_in(scene.mount.root(), scene.root));
    assert!(scene.key(KeyCode::Function(2)).consumed);
    let editor = scene.tree.focused().unwrap();
    let other = scene.tree.spawn(NodeKind::Box, NodeStyle::default());
    let event = InputEvent::WindowFocus(false);
    let snapshot = scene.runtime.capture_input(&scene.tree, &event);
    let mut response = scene
        .tree
        .dispatch(other, event.clone(), Default::default());
    scene.runtime.route_input(
        &mut scene.tree,
        &mut scene.store,
        other,
        &event,
        snapshot,
        &mut response,
    );
    assert_eq!(scene.tree.focused(), Some(editor));
    assert!(scene.tree.is_text_editing(editor));
    assert!(scene.key(KeyCode::Escape).consumed);
}

#[test]
fn modal_close_reveals_the_recycled_opener_key_or_its_nearest_neighbor() {
    use fret_core::behaviors::{Layer, LayerKind};

    for removed in [false, true] {
        let mut scene = Scene::new();
        let rows = || (0..16).map(|index| TreeRow::new(row_key(index), format!("Species {index}")));
        scene.set_rows(rows());
        scene.install_skin(4, None);
        let surface = scene.mount.root();
        let opener = row_key(1);
        let seat = SeatId(2);
        assert!(
            scene
                .runtime
                .focus_tree_item(&mut scene.tree, surface, scene.id, &opener, seat)
        );
        scene.refresh();
        let row = scene.view().row_node(&opener).unwrap();
        let entity = scene.tree.semantics_id(row);
        let modal = scene.tree.spawn(
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.width = Length::Px(48.0);
                style.height = Length::Px(24.0);
                style.focus_mode = fret_core::FocusMode::All;
            }),
        );
        scene
            .tree
            .open_layer(
                surface,
                Layer::new(modal, LayerKind::Modal).with(|layer| {
                    layer.initial_focus = Some(modal);
                }),
            )
            .unwrap();
        assert_eq!(scene.tree.focused_for_seat(seat), Some(modal));
        if removed {
            scene.set_rows(rows().filter(|row| row.key != opener));
        }
        scene.scroll_row(10);
        scene.layout();
        assert!(scene.view().row_node(&opener).is_none());
        assert_ne!(scene.tree.semantics_id(row), entity);
        scene.tree.set_forward_focus(
            scene.root,
            Some(fret_core::behaviors::NavTarget::Node(scene.viewport)),
        );
        scene
            .tree
            .node_mut(scene.viewport)
            .unwrap()
            .edit_style(|style| {
                style.focus_mode = fret_core::FocusMode::All;
            })
            .unwrap();
        assert!(scene.tree.close_layer(modal));
        scene.refresh();
        let expected = if removed { row_key(2) } else { opener };
        assert_eq!(scene.view().pending_focus_key(seat), Some(&expected));
        scene.refresh();
        scene.layout();
        scene.refresh();
        assert_eq!(scene.tree.focused_for_seat(seat), Some(scene.root));
        assert!(scene.view().pending_focus_key(seat).is_none());
        assert!(scene.view().row_node(&expected).is_some());
        assert!(
            scene
                .dispatch(InputEvent::Confirm {
                    device: fret_core::ActiveInputDevice::Gamepad,
                    seat,
                })
                .consumed
        );
        assert_eq!(
            scene
                .runtime
                .state(scene.id)
                .unwrap()
                .accepted_value()
                .as_str(),
            Some(expected.as_str()),
        );
    }
}

#[test]
fn modal_close_restores_two_offscreen_tree_keys_for_different_seats() {
    use fret_core::behaviors::{Layer, LayerKind};

    let mut scene = Scene::new();
    scene.set_rows((0..24).map(|index| TreeRow::new(row_key(index), format!("Species {index}"))));
    scene.install_skin(4, None);
    let surface = scene.mount.root();
    let openers = [(SeatId::PRIMARY, row_key(1)), (SeatId(2), row_key(20))];
    for (seat, key) in &openers {
        assert!(
            scene
                .runtime
                .focus_tree_item(&mut scene.tree, surface, scene.id, key, *seat)
        );
        scene.refresh();
        scene.layout();
        scene.refresh();
        assert!(scene.view().pending_focus_key(*seat).is_none());
    }
    let modal = scene.tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.focus_mode = fret_core::FocusMode::All;
        }),
    );
    scene
        .tree
        .open_layer(
            surface,
            Layer::new(modal, LayerKind::Modal).with(|layer| {
                layer.initial_focus = Some(modal);
            }),
        )
        .unwrap();
    scene.scroll_row(9);
    scene.layout();
    for (seat, key) in &openers {
        assert_eq!(scene.tree.focused_for_seat(*seat), Some(modal));
        assert!(scene.view().row_node(key).is_none());
    }
    assert!(scene.tree.close_layer(modal));
    scene.refresh();
    for (seat, key) in &openers {
        assert_eq!(scene.view().pending_focus_key(*seat), Some(key));
    }
    for _ in 0..4 {
        scene.layout();
        scene.refresh();
    }
    for (seat, key) in openers {
        assert_eq!(scene.tree.focused_for_seat(seat), Some(scene.root));
        assert!(scene.view().pending_focus_key(seat).is_none());
        assert!(
            scene
                .dispatch(InputEvent::Confirm {
                    device: fret_core::ActiveInputDevice::Gamepad,
                    seat
                })
                .consumed
        );
        assert_eq!(
            scene
                .runtime
                .state(scene.id)
                .unwrap()
                .accepted_value()
                .as_str(),
            Some(key.as_str())
        );
    }
}

#[test]
fn modal_close_prefers_the_deleted_tree_openers_same_parent_sibling() {
    use fret_core::behaviors::{Layer, LayerKind};

    let mut scene = Scene::new();
    let mut parent = TreeRow::new("parent", "Parent");
    parent.expanded = true;
    let mut sibling = TreeRow::new("sibling", "Sibling");
    sibling.parent = Some("parent".into());
    let mut opener = TreeRow::new("opener", "Opener");
    opener.parent = Some("parent".into());
    let other = TreeRow::new("unrelated", "Unrelated root");
    scene.set_rows([parent.clone(), sibling.clone(), opener, other.clone()]);
    scene.install_skin(4, None);
    let surface = scene.mount.root();
    let seat = SeatId::PRIMARY;
    assert!(
        scene
            .runtime
            .focus_tree_item(&mut scene.tree, surface, scene.id, "opener", seat)
    );
    scene.refresh();
    let modal = scene.tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.focus_mode = fret_core::FocusMode::All;
        }),
    );
    scene
        .tree
        .open_layer(
            surface,
            Layer::new(modal, LayerKind::Modal).with(|layer| {
                layer.initial_focus = Some(modal);
            }),
        )
        .unwrap();
    scene.set_rows([parent, sibling, other]);
    assert!(scene.tree.close_layer(modal));
    scene.refresh();
    assert_eq!(
        scene.view().pending_focus_key(seat).map(|key| key.as_str()),
        Some("sibling")
    );
    scene.refresh();
    assert_eq!(
        scene
            .tree
            .semantic_node(scene.root)
            .unwrap()
            .active_descendant,
        scene.view().row_node("sibling")
    );
}

#[test]
fn ineligible_offscreen_tree_requests_do_not_activate_a_later_binding() {
    for change in ["delete", "filter", "disable", "surface"] {
        let mut scene = Scene::new();
        let key = row_key(15);
        let rows = || {
            (0..16).map(|index| {
                TreeRow::new(
                    row_key(index),
                    if index == 15 { "Requested" } else { "Moss" },
                )
            })
        };
        scene.set_rows(rows());
        scene.install_skin(4, None);
        let surface = scene.mount.root();
        assert!(scene.runtime.focus_tree_item(
            &mut scene.tree,
            surface,
            scene.id,
            &key,
            SeatId::PRIMARY,
        ));
        match change {
            "delete" => scene.set_rows(rows().take(15)),
            "filter" => scene
                .runtime
                .set_tree_view_filter(&mut scene.tree, &mut scene.store, scene.id, "moss")
                .unwrap(),
            "disable" => scene.set_rows(rows().map(|mut row| {
                row.disabled = row.key == key;
                row
            })),
            "surface" => {
                let next = scene.tree.spawn(NodeKind::Box, NodeStyle::default());
                scene.tree.append_child(next, surface).unwrap();
                assert!(scene.tree.set_focus_in(next, scene.root));
                scene.refresh();
            }
            _ => unreachable!(),
        }
        if change == "filter" {
            scene
                .runtime
                .set_tree_view_filter(&mut scene.tree, &mut scene.store, scene.id, "")
                .unwrap();
        }
        scene.set_rows(rows());
        scene.layout();
        scene.scroll_row(12);
        let row = scene.view().row_node(&key).unwrap();
        assert_eq!(scene.tree.focused(), Some(scene.root), "{change}");
        assert_ne!(
            scene
                .tree
                .semantic_node(scene.root)
                .unwrap()
                .active_descendant,
            Some(row),
            "{change}"
        );
    }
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

    assert!(
        scene
            .dispatch(InputEvent::ImePreedit {
                text: "林".into(),
                selection_utf16: None,
            })
            .consumed
    );
    scene.set_rows((0..24).map(|index| {
        let mut row = TreeRow::new(row_key(index), format!("Species {index}"));
        row.disabled = index == 0;
        row
    }));
    assert!(!scene.view().accepts_slot_token(token));
    assert_eq!(scene.tree.focused(), Some(scene.root));
    assert!(scene.tree.marked_range_utf16(editor).is_none());
    assert!(!scene.tree.is_text_editing(editor));
    assert!(!scene.tree.has_input_output());
}

#[test]
fn drop_zones_reject_cycles_and_expand_after_a_caller_clocked_dwell() {
    let source = with_drop_action(SCENE);
    let mut scene = Scene::from_source(&source);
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
    let actions = scene
        .store
        .publish_frame(&mut scene.tree, [])
        .unwrap()
        .into_actions()
        .collect::<Vec<_>>();
    assert!(actions.iter().any(|action| matches!(
        action, UiAction::DragDrop { source: Some(from), target: to, zone: DropZone::Inside, payload, .. }
            if *from == source && *to == target && payload.text.as_deref() == Some("moving")
    )));
    assert!(actions.iter().any(|action| matches!(
        action, UiAction::Trigger { action, payload: Some(value), .. }
            if scene.store.action_interner().resolve(*action) == Some("move_rows")
                && value.as_object().is_some_and(|fields| fields["target"].as_str() == Some("target")
                    && fields["sources"].as_list().is_some_and(|keys| keys == [UiValue::from("moving")])
                    && fields["zone"].as_str() == Some("inside"))
    )));

    assert!(
        scene
            .runtime
            .set_tree_row_expanded(&mut scene.tree, &mut scene.store, scene.id, "target", false,)
            .unwrap()
    );
    scene.layout();
    let token = scene.view().slot_token(&"target".into()).unwrap();
    let _ = scene.dispatch(InputEvent::PointerDown {
        id: PointerId::Mouse,
        point: start,
        button: PointerButton::Primary,
    });
    let _ = scene.dispatch(event(inside));
    assert_eq!(scene.tree.drag_over(), Some((target, DropZone::Inside)));
    scene.runtime.advance(
        &mut scene.tree,
        &mut scene.store,
        3,
        Duration::from_millis(499),
    );
    let moving = scene.view().row("moving").unwrap().clone();
    scene.set_rows([
        moving,
        child("nested", "Nested", "moving"),
        TreeRow::new("replacement", "Replacement"),
        child("replacement-child", "Hidden", "replacement"),
    ]);
    assert_eq!(scene.view().row_node("replacement"), Some(target));
    assert!(!scene.view().accepts_slot_token(token));
    scene.runtime.advance(
        &mut scene.tree,
        &mut scene.store,
        4,
        Duration::from_millis(1),
    );
    assert!(scene.view().row_info("replacement-child").is_none());
    let _ = scene.dispatch(InputEvent::PointerUp {
        id: PointerId::Mouse,
        point: inside,
        button: PointerButton::Primary,
    });
    let actions = scene
        .store
        .publish_frame(&mut scene.tree, [])
        .unwrap()
        .into_actions()
        .collect::<Vec<_>>();
    assert!(
        matches!(actions.as_slice(), [UiAction::DragCancel { source: node, .. }] if *node == source)
    );
}

#[test]
fn tree_drop_veto_precedes_core_authored_events_and_cues() {
    for disabled_member in [false, true] {
        let kind = DragKindId(7);
        let source = SCENE
            .replace("@fret(1)", "@fret(1)\nextern selection: List<String>\naction row_dropped()")
            .replace(
                "row_height: 20",
                "row_height: 20, row_template: \"HerbariumSlip\", row_capacity: 5, row_overscan: 0, drag_kind: 7, selection_mode: \"multiple\", value <=> selection",
            )
            + &row_template_body().replace(
                "as export part item {",
                "as export part item {\n        on drop => emit row_dropped()",
            );
        let mut scene = Scene::from_source(&source);
        let mut branch = TreeRow::new("branch", "Branch");
        branch.expanded = true;
        scene.set_rows([
            branch,
            child("nested", "Nested", "branch"),
            TreeRow::new("peer", "Peer"),
            TreeRow::new("target", "Target"),
        ]);
        scene.layout();
        scene.refresh();
        bind_selection(&mut scene, &["branch", "peer"]);
        let branch = scene.view().row_node("branch").unwrap();
        let peer = scene.view().row_node("peer").unwrap();
        let target = scene.view().row_node("target").unwrap();
        let destination = if disabled_member {
            target
        } else {
            scene.view().row_node("nested").unwrap()
        };
        let center = |node| {
            let rect = scene.tree.bounds(node).unwrap();
            [rect.x + 110.0, rect.y + rect.height / 2.0]
        };
        let (start, hover, release) = (center(peer), center(target), center(destination));
        let id = PointerId::Mouse;
        let button = PointerButton::Primary;
        scene.dispatch(InputEvent::PointerDown {
            id,
            button,
            point: start,
        });
        scene.dispatch(InputEvent::PointerMove {
            id,
            point: hover,
            delta: [0.0, 20.0],
        });
        assert_eq!(scene.tree.drag_over(), Some((target, DropZone::Inside)));
        assert_eq!(
            scene.tree.drag_session().unwrap().payload().handles.len(),
            2
        );
        if disabled_member {
            scene
                .tree
                .set_pseudo_state(branch, fret_core::PseudoState::DISABLED, true);
        } else {
            // Another transfer or the host can also register this physical target.
            scene
                .tree
                .set_drop_target(destination, Some(DropTarget::new(kind)));
        }
        scene.tree.set_cue_capacity(4);
        scene.tree.set_cue(
            destination,
            CueTrigger::Drop,
            Some(CueSpec {
                cue: CueId("drop".into()),
                haptic: Default::default(),
                param: None,
            }),
        );
        let _ = scene.tree.dispatch(
            scene.mount.root(),
            InputEvent::PointerUp {
                id,
                button,
                point: release,
            },
            Default::default(),
        );
        assert!(scene.tree.drain_cues().next().is_none());
        let actions = scene
            .store
            .publish_frame(&mut scene.tree, [])
            .unwrap()
            .into_actions()
            .collect::<Vec<_>>();
        assert!(
            matches!(actions.as_slice(), [UiAction::DragCancel { source, .. }] if *source == peer),
            "{actions:?}"
        );
    }
}

#[test]
fn authored_tree_actions_report_activation_expansion_and_delete() {
    let source = with_delete_action(SCENE)
        .replace("row_height: 20", "row_height: 20, activate_on_click: true")
        .replace("@fret(1)", "@fret(1)\naction choose(String)\naction expand_branch(key: String, expanded: Bool)")
        .replace("Ledger &ledger {", "Ledger &ledger {\n        on activate(key) => emit choose(key)\n        on expand(key: row, expanded: expanded) => emit expand_branch(key: row, expanded: expanded)");
    let mut scene = Scene::from_source(&source);
    scene.set_rows([
        TreeRow::new("forest", "Forest"),
        child("oak", "Oak", "forest"),
    ]);
    scene.install_skin(4, None);
    let row = scene.view().row_node("forest").unwrap();
    let bounds = scene.tree.bounds(row).unwrap();
    let point = [bounds.x + 65.0, bounds.y + bounds.height * 0.5];
    let _ = scene.dispatch(InputEvent::PointerDown {
        id: PointerId::Mouse,
        point,
        button: PointerButton::Primary,
    });
    let _ = scene.dispatch(InputEvent::PointerUp {
        id: PointerId::Mouse,
        point,
        button: PointerButton::Primary,
    });
    let expand = SemanticActionRequest::new(&scene.tree, row, SemanticsActions::EXPAND, None);
    assert!(
        scene
            .runtime
            .dispatch_semantic(
                &mut scene.tree,
                &mut scene.store,
                scene.mount.root(),
                SeatId::PRIMARY,
                expand
            )
            .is_some()
    );
    assert!(scene.key(KeyCode::Delete).consumed);
    let actions = scene
        .store
        .publish_frame(&mut scene.tree, [])
        .unwrap()
        .into_actions()
        .collect::<Vec<_>>();
    let payload = |name| {
        actions
            .iter()
            .find_map(|action| match action {
                UiAction::Trigger {
                    action, payload, ..
                } if scene.store.action_interner().resolve(*action) == Some(name) => {
                    payload.as_ref()
                }
                _ => None,
            })
            .unwrap()
    };
    assert_eq!(payload("choose").as_str(), Some("forest"));
    let fields = payload("expand_branch").as_object().unwrap();
    assert_eq!(fields["key"].as_str(), Some("forest"));
    assert_eq!(fields["expanded"], UiValue::Bool(true));
    assert_eq!(
        payload("remove_rows").as_list().unwrap(),
        [UiValue::from("forest")]
    );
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

#[test]
fn authored_outliner_indents_pooled_rows_and_reports_multiple_selection() {
    let source = SCENE
        .replace("@fret(1)", "@fret(1)\naction choose_rows(List<String>)")
        .replace(
            "row_height: 20",
            "row_height: 20, indentation: 12, drag_kind: 17, selection_mode: \"multiple\"",
        )
        .replace(
            "Ledger &ledger {",
            "Ledger &ledger {\n        on select(selection) => emit choose_rows(selection)",
        );
    let mut scene = Scene::from_source(&source);
    let mut parent = TreeRow::new("forest", "Forest");
    parent.expanded = true;
    let mut child = TreeRow::new("spruce", "Spruce");
    child.parent = Some("forest".into());
    scene.set_rows([parent, child]);
    scene.install_skin(4, None);
    let forest = scene.view().row_node("forest").unwrap();
    let spruce = scene.view().row_node("spruce").unwrap();
    let first = scene.tree.bounds(forest).unwrap();
    let second = scene.tree.bounds(spruce).unwrap();
    assert_eq!(second.x - first.x, 12.0);
    assert!(
        scene
            .tree
            .semantic_node(scene.root)
            .unwrap()
            .multiselectable
    );

    let click = |scene: &mut Scene, rect: fret_render::Rect| {
        let id = PointerId::Mouse;
        let button = PointerButton::Primary;
        let point = [rect.x + 50.0, rect.y + 10.0];
        scene.dispatch(InputEvent::PointerDown { id, button, point });
        scene.dispatch(InputEvent::PointerUp { id, button, point });
    };
    click(&mut scene, first);
    scene.tree.set_input_modifiers(fret_core::Modifiers {
        shift: true,
        ..Default::default()
    });
    click(&mut scene, second);
    let expected = UiValue::List([UiValue::from("forest"), UiValue::from("spruce")].into());
    assert_eq!(
        scene.runtime.state(scene.id).unwrap().accepted_value(),
        &expected
    );
    let actions = scene
        .store
        .publish_frame(&mut scene.tree, [])
        .unwrap()
        .into_actions()
        .collect::<Vec<_>>();
    assert!(
        matches!(actions.last(), Some(UiAction::Trigger { action, payload: Some(selection), .. })
        if scene.store.action_interner().resolve(*action) == Some("choose_rows") && selection == &expected)
    );
    let id = PointerId::Mouse;
    scene.dispatch(InputEvent::PointerDown {
        id,
        button: PointerButton::Primary,
        point: [second.x + 50.0, second.y + 10.0],
    });
    scene.dispatch(InputEvent::PointerMove {
        id,
        point: [first.x + 50.0, first.y + 10.0],
        delta: [0.0, -20.0],
    });
    assert_eq!(
        scene.tree.drag_session().unwrap().payload().kind,
        DragKindId(17)
    );
}
