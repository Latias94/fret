use std::time::Duration;

use fret_base::{BaseRuntime, ControlId, RowKey, TreeRow, TreeView, UiSurfaceRuntime};
use fret_core::{
    ActiveInputDevice, InputEvent, KeyCode, KeyStroke, Modifiers, NavDirection, NodeId, PointerId,
    SeatId, UiAction, UiTree,
    input::{DragKindId, DropZone, PointerButton},
    layout::{LayoutPass, Length, ViewportMetrics},
    paint::PaintCache,
    text::TextLayoutCache,
};
use fret_data::{
    DataStore, UiValue,
    frame::{SurfaceFrame, SurfaceFrameInput},
    parse_blueprint,
    patch::MountedBlueprint,
};
use fret_render::DrawList;

const SCENE: &str = r#"
@fret(1)
action renamed(key: String, label: String)
action moved(sources: List<String>, target: String, zone: String)
component Outline() wraps headless::TreeView {
    event rename(key: String, label: String)
    event drop(sources: List<String>, target: String, zone: String)
    col &outline(key: "outline", row_template: "Row", row_height: 20, row_overscan: 0, selection_mode: "multiple", w: 200px, h: 100vh) {
        scroll_view &viewport(key: "viewport", w: 200px, h: 100vh, axis: .y) {
            host_slot(key: "content", w: .fill, h: .fit) as part content
        }
    }
}
export component Main() {
    Outline {
        on rename(key: row, label: label) => emit renamed(key: row, label: label)
        on drop(sources: rows, target: target, zone: zone) => emit moved(sources: rows, target: target, zone: zone)
    }
}
"#;

const ROW: &str = r#"
@fret(1)
export component Row() {
    state row_key: String = ""
    state label: String = ""
    row(w: 200px, h: 20px) as export part item {
        row(w: 150px, h: 20px) {
            text(label)
            text("", w: 80px, h: 20px) as export part input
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
    outline: NodeId,
    viewport: NodeId,
    height: f32,
}

impl Scene {
    fn new(
        height: f32,
        capacity: usize,
        drag: Option<DragKindId>,
        rows: impl IntoIterator<Item = TreeRow<RowKey>>,
    ) -> Self {
        Self::with_template(ROW, height, Some(capacity), drag, rows)
    }

    fn with_template(
        template: &str,
        height: f32,
        capacity: Option<usize>,
        drag: Option<DragKindId>,
        rows: impl IntoIterator<Item = TreeRow<RowKey>>,
    ) -> Self {
        Self::with_source(SCENE, template, height, capacity, drag, rows)
    }

    fn with_source(
        source: &str,
        template: &str,
        height: f32,
        capacity: Option<usize>,
        drag: Option<DragKindId>,
        rows: impl IntoIterator<Item = TreeRow<RowKey>>,
    ) -> Self {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let mut runtime = BaseRuntime::default();
        let mut source = source.to_owned();
        if let Some(capacity) = capacity {
            source = source.replace(
                "row_height: 20",
                &format!("row_height: 20, row_capacity: {capacity}"),
            );
        }
        if let Some(drag) = drag {
            source = source.replace(
                "row_height: 20",
                &format!("row_height: 20, drag_kind: {}", drag.0),
            );
        }
        source.push_str(template.trim_start().strip_prefix("@fret(1)").unwrap());
        let mount = runtime
            .mount(
                &mut tree,
                &mut store,
                parse_blueprint(&source).unwrap(),
                "Main",
                Default::default(),
            )
            .unwrap();
        let outline = tree.find_by_key(mount.root(), "outline").unwrap();
        let viewport = tree.find_by_key(mount.root(), "viewport").unwrap();
        let id = runtime.control(outline).unwrap();
        let mut scene = Self {
            tree,
            store,
            runtime,
            mount,
            id,
            outline,
            viewport,
            height,
        };
        scene.layout();
        scene
            .runtime
            .set_tree_view_rows_by_key(&mut scene.tree, &mut scene.store, id, rows)
            .unwrap();
        scene.layout();
        scene.refresh();
        scene
    }

    fn layout(&mut self) {
        self.tree
            .layout(LayoutPass::new(ViewportMetrics::new([200.0, self.height])));
    }

    fn refresh(&mut self) {
        self.runtime
            .refresh_tree_view(&mut self.tree, &mut self.store, self.id)
            .unwrap();
    }

    fn frame(&mut self, elapsed: Duration) -> bool {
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
                ViewportMetrics::new([200.0, self.height]),
                1.0,
                elapsed.as_secs_f32(),
            ),
            [&mut self.mount],
        )
        .unwrap()
        .motion_busy
    }

    fn view(&self) -> &TreeView {
        self.runtime.tree_view(self.id).unwrap()
    }

    fn dispatch(&mut self, event: InputEvent) -> bool {
        self.runtime
            .dispatch(
                &mut self.tree,
                &mut self.store,
                self.mount.root(),
                event,
                Default::default(),
            )
            .consumed
    }

    fn key(&mut self, key: KeyCode, shift: bool) {
        assert!(self.dispatch(InputEvent::KeyDown {
            stroke: KeyStroke {
                key,
                modifiers: Modifiers {
                    shift,
                    ..Default::default()
                },
                physical_key: None,
            },
            repeat: false,
        }));
    }

    fn focus(&mut self) {
        assert!(self.tree.set_focus_in(self.mount.root(), self.outline));
    }

    fn center(&self, node: NodeId) -> [f32; 2] {
        let bounds = self.tree.bounds(node).unwrap();
        [bounds.x + 110.0, bounds.y + bounds.height * 0.5]
    }

    fn click(&mut self, node: NodeId) {
        let point = self.center(node);
        self.dispatch(InputEvent::PointerDown {
            id: PointerId::Mouse,
            button: PointerButton::Primary,
            point,
        });
        self.dispatch(InputEvent::PointerUp {
            id: PointerId::Mouse,
            button: PointerButton::Primary,
            point,
        });
    }

    fn selection(&self) -> &[UiValue] {
        self.runtime
            .state(self.id)
            .unwrap()
            .accepted_value()
            .as_list()
            .unwrap()
    }
}

#[test]
fn shift_arrows_extend_and_shrink_from_the_active_anchor() {
    let mut disabled = TreeRow::new_typed("disabled", "Disabled");
    disabled.disabled = true;
    let mut scene = Scene::new(
        100.0,
        5,
        None,
        [
            TreeRow::new_typed("first", "First"),
            TreeRow::new_typed("anchor", "Anchor"),
            disabled,
            TreeRow::new_typed("next", "Next"),
            TreeRow::new_typed("last", "Last"),
        ],
    );
    let first = scene.view().row_node("first").unwrap();
    scene.click(first);
    scene.key(KeyCode::Arrow(NavDirection::Down), false);
    scene.key(KeyCode::Arrow(NavDirection::Down), true);
    assert_eq!(
        scene.selection(),
        [UiValue::from("anchor"), UiValue::from("next")]
    );
    scene.key(KeyCode::Arrow(NavDirection::Down), true);
    assert_eq!(
        scene.selection(),
        [
            UiValue::from("anchor"),
            UiValue::from("next"),
            UiValue::from("last")
        ],
    );
    scene.key(KeyCode::Arrow(NavDirection::Up), true);
    scene.key(KeyCode::Arrow(NavDirection::Up), true);
    assert_eq!(scene.selection(), [UiValue::from("anchor")]);
}

#[test]
fn shift_enter_extends_from_the_anchor_after_shift_end_reveals_an_offscreen_row() {
    let mut scene = Scene::new(
        60.0,
        3,
        None,
        (0..10).map(|index| TreeRow::new_typed(index.to_string(), "Row")),
    );
    scene.focus();
    scene.key(KeyCode::Home, false);
    scene.key(KeyCode::Enter, false);
    assert_eq!(scene.selection(), [UiValue::from("0")]);
    assert!(scene.view().row_node("9").is_none());

    scene.key(KeyCode::End, true);
    scene.key(KeyCode::Enter, true);

    let expected: Vec<_> = (0..10)
        .map(|index| UiValue::from(index.to_string()))
        .collect();
    assert_eq!(scene.selection(), expected);
}

#[test]
fn viewport_and_offscreen_editor_can_exceed_thirty_two_slots() {
    let mut scene = Scene::with_template(
        ROW,
        640.0,
        None,
        None,
        (0..140).map(|index| TreeRow::new_typed(index.to_string(), "Row")),
    );
    assert_eq!(scene.view().mounted_rows().count(), 32);
    scene.focus();
    scene.key(KeyCode::Function(2), false);
    let editor = scene.tree.focused().unwrap();
    assert_ne!(editor, scene.outline);
    let token = scene.view().slot_token(&"0".into()).unwrap();
    let _ = scene.tree.set_scroll_offset(scene.viewport, [0.0, 800.0]);
    scene.refresh();
    assert_eq!(scene.view().mounted_rows().count(), 33);
    assert!(scene.view().accepts_slot_token(token));
    assert!(scene.view().row_node("71").is_some());
    assert_eq!(scene.tree.focused(), Some(editor));
    scene.height = 800.0;
    scene.layout();
    scene.refresh();
    assert_eq!(scene.view().mounted_rows().count(), 41);
    assert!(scene.view().row_node("79").is_some());
    assert!(scene.view().accepts_slot_token(token));
    scene.key(KeyCode::Escape, false);
    scene.refresh();
    assert_eq!(scene.view().mounted_rows().count(), 40);
    assert!(scene.view().row_node("0").is_none());
    let _ = scene.frame(Duration::ZERO);
    let _ = scene.tree.take_anim_frame_request();
    assert!(!scene.frame(Duration::from_millis(16)));
    assert!(!scene.tree.has_anim_frame_request());
}

#[test]
fn only_a_collapsed_branch_arms_the_drag_hover_clock() {
    let mut expanded = TreeRow::new_typed("expanded", "Expanded");
    expanded.expanded = true;
    let mut expanded_child = TreeRow::new_typed("expanded-child", "Expanded child");
    expanded_child.parent = Some("expanded".into());
    let mut collapsed_child = TreeRow::new_typed("collapsed-child", "Collapsed child");
    collapsed_child.parent = Some("collapsed".into());
    let mut scene = Scene::new(
        180.0,
        9,
        Some(DragKindId(23)),
        [
            TreeRow::new_typed("source", "Source"),
            TreeRow::new_typed("leaf", "Leaf"),
            expanded,
            expanded_child,
            TreeRow::new_typed("collapsed", "Collapsed"),
            collapsed_child,
        ],
    );
    let source = scene.center(scene.view().row_node("source").unwrap());
    scene.dispatch(InputEvent::PointerDown {
        id: PointerId::Mouse,
        button: PointerButton::Primary,
        point: source,
    });
    let hover = |scene: &mut Scene, key| {
        let target = scene.view().row_node(key).unwrap();
        scene.dispatch(InputEvent::PointerMove {
            id: PointerId::Mouse,
            point: scene.center(target),
            delta: [0.0, 20.0],
        });
        assert_eq!(scene.tree.drag_over(), Some((target, DropZone::Inside)));
    };
    for key in ["leaf", "expanded"] {
        hover(&mut scene, key);
        let _ = scene.frame(Duration::from_millis(16));
        let _ = scene.tree.take_anim_frame_request();
        assert!(!scene.frame(Duration::from_millis(16)), "{key}");
        assert!(!scene.tree.has_anim_frame_request(), "{key}");
    }
    hover(&mut scene, "collapsed");
    assert!(scene.frame(Duration::from_millis(16)));
    scene.runtime.advance(
        &mut scene.tree,
        &mut scene.store,
        100,
        Duration::from_millis(500),
    );
    assert!(scene.view().row_node("collapsed-child").is_some());
    let _ = scene.frame(Duration::from_millis(16));
    let _ = scene.tree.take_anim_frame_request();
    assert!(!scene.frame(Duration::from_millis(16)));
    assert!(!scene.tree.has_anim_frame_request());
}

#[test]
fn tree_projects_the_navigating_seat_and_discards_retired_cursors() {
    use fret_core::{
        FocusMode, NodeKind, NodeStyle,
        behaviors::{Layer, LayerKind},
    };

    let mut scene = Scene::new(
        80.0,
        4,
        None,
        [
            TreeRow::new_typed("first", "First"),
            TreeRow::new_typed("second", "Second"),
            TreeRow::new_typed("third", "Third"),
        ],
    );
    let second_seat = SeatId(1);
    let surface = scene.mount.root();
    let navigate = |scene: &mut Scene, seat, direction| {
        assert!(scene.dispatch(InputEvent::Navigate {
            direction,
            device: ActiveInputDevice::Gamepad,
            seat,
        }));
        scene.layout();
        scene.refresh();
    };
    let assert_active = |scene: &Scene, expected: &str| {
        let active = scene.view().row_node(expected).unwrap();
        assert_eq!(
            scene
                .tree
                .semantic_node(scene.outline)
                .unwrap()
                .active_descendant,
            Some(active)
        );
        for key in ["first", "second", "third"] {
            let node = scene.view().row_node(key).unwrap();
            assert_eq!(
                scene.tree.state_attr(node, "data-active") == Some("true"),
                key == expected
            );
        }
    };

    scene.focus();
    navigate(&mut scene, SeatId::PRIMARY, NavDirection::Down);
    assert_active(&scene, "second");
    assert!(
        scene
            .tree
            .set_focus_for_seat(surface, second_seat, scene.outline)
    );
    navigate(&mut scene, second_seat, NavDirection::Down);
    navigate(&mut scene, second_seat, NavDirection::Down);
    assert_active(&scene, "third");
    navigate(&mut scene, SeatId::PRIMARY, NavDirection::Up);
    assert_active(&scene, "first");

    scene.tree.retire_input_seat(second_seat);
    scene.tree.set_focus(None);
    assert!(
        scene
            .tree
            .set_focus_for_seat(surface, second_seat, scene.outline)
    );
    scene.runtime.sync_layout(&mut scene.tree);
    assert_active(&scene, "first");

    let modal = scene.tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| style.focus_mode = FocusMode::All),
    );
    scene
        .tree
        .open_layer(
            surface,
            Layer::new(modal, LayerKind::Modal).with(|layer| layer.initial_focus = Some(modal)),
        )
        .unwrap();
    assert_eq!(scene.tree.focused_for_seat(second_seat), Some(modal));
    assert!(scene.tree.close_layer(modal));
    scene.refresh();
    scene.layout();
    scene.refresh();
    assert_eq!(
        scene.tree.focused_for_seat(second_seat),
        Some(scene.outline)
    );
    assert_active(&scene, "first");

    navigate(&mut scene, second_seat, NavDirection::Down);
    assert_active(&scene, "second");
}

#[test]
fn tree_drop_locks_apply_to_hover_and_stationary_release() {
    let mut parent = TreeRow::new_typed("parent", "Parent");
    parent.expanded = true;
    let mut child = TreeRow::new_typed("child", "Child");
    child.parent = Some("parent".into());
    let mut scene = Scene::new(
        80.0,
        4,
        Some(DragKindId(23)),
        [TreeRow::new_typed("source", "Source"), parent, child],
    );
    let source = scene.view().row_node("source").unwrap();
    let target = scene.view().row_node("child").unwrap();
    let start = scene.center(source);
    let inside = scene.center(target);
    let bounds = scene.tree.bounds(target).unwrap();
    let before = [inside[0], bounds.y + bounds.height * 0.125];
    let after = [inside[0], bounds.y + bounds.height * 0.875];
    let set_locks = |scene: &mut Scene, keys: &[&str]| {
        scene
            .runtime
            .set_tree_view_locked_rows(
                &mut scene.tree,
                scene.id,
                keys.iter().copied().map(RowKey::from),
            )
            .unwrap();
    };
    let hover = |scene: &mut Scene, point| {
        scene.dispatch(InputEvent::PointerDown {
            id: PointerId::Mouse,
            button: PointerButton::Primary,
            point: start,
        });
        scene.dispatch(InputEvent::PointerMove {
            id: PointerId::Mouse,
            point,
            delta: [0.0, 40.0],
        });
        assert!(scene.tree.drag_session().is_some());
    };
    let release = |scene: &mut Scene, point, expected: Option<DropZone>| {
        scene.dispatch(InputEvent::PointerUp {
            id: PointerId::Mouse,
            button: PointerButton::Primary,
            point,
        });
        let actions: Vec<_> = scene
            .store
            .publish_frame(&mut scene.tree, [])
            .unwrap()
            .into_actions()
            .collect();
        assert_eq!(
            actions
                .iter()
                .filter_map(|action| match action {
                    UiAction::DragDrop {
                        target: node, zone, ..
                    } if *node == target => Some(*zone),
                    _ => None,
                })
                .collect::<Vec<_>>(),
            expected.into_iter().collect::<Vec<_>>()
        );
        assert_eq!(
            actions
                .iter()
                .filter(|action| matches!(action,
                    UiAction::Trigger { action, .. }
                        if scene.store.action_interner().resolve(*action) == Some("moved")
                ))
                .count(),
            usize::from(expected.is_some())
        );
    };

    hover(&mut scene, before);
    assert_eq!(scene.tree.drag_over(), Some((target, DropZone::Before)));
    assert_eq!(
        scene.tree.state_attr(target, "data-drop-zone"),
        Some("before")
    );
    set_locks(&mut scene, &["parent"]);
    assert_eq!(scene.tree.drag_over(), None);
    assert_eq!(scene.tree.state_attr(target, "data-drop-zone"), None);
    release(&mut scene, before, None);

    hover(&mut scene, after);
    assert_eq!(scene.tree.drag_over(), None);
    release(&mut scene, after, None);

    hover(&mut scene, inside);
    assert_eq!(scene.tree.drag_over(), Some((target, DropZone::Inside)));
    release(&mut scene, inside, Some(DropZone::Inside));

    for key in ["child", "source"] {
        set_locks(&mut scene, &[key]);
        hover(&mut scene, inside);
        assert_eq!(scene.tree.drag_over(), None);
        release(&mut scene, inside, None);
    }
    scene.click(source);
    assert_eq!(scene.selection(), &[UiValue::from("source")]);
    set_locks(&mut scene, &[]);
    hover(&mut scene, after);
    assert_eq!(scene.tree.drag_over(), Some((target, DropZone::After)));
    release(&mut scene, after, Some(DropZone::After));
}

#[test]
fn rejected_resize_keeps_resident_rows_and_goes_idle_until_viewport_changes() {
    let mut scene = Scene::new(
        160.0,
        8,
        None,
        (0..16).map(|i| TreeRow::new_typed(i.to_string(), "Row")),
    );
    let token = scene.view().slot_token(&"0".into()).unwrap();
    let node = scene.view().row_node("0").unwrap();
    assert_eq!(scene.view().mounted_rows().count(), 8);

    let resize = |scene: &mut Scene, height| {
        scene.height = height;
        scene.layout();
    };
    resize(&mut scene, 180.0);
    let _ = scene.tree.take_anim_frame_request();
    for _ in 0..2 {
        assert!(!scene.frame(Duration::from_millis(16)));
        let root = scene.mount.root();
        let wake = scene.tree.surface_wake_demand(root, 0);
        assert_eq!(wake.demand, fret_core::WakeDemand::Parked);
        assert!(!scene.tree.take_anim_frame_request());
        assert_eq!(scene.view().mounted_rows().count(), 8);
        assert_eq!(scene.view().row_node("0"), Some(node));
        assert!(scene.view().accepts_slot_token(token));
        assert!(scene.view().row_node("8").is_none());
    }
    assert!(matches!(
        scene
            .runtime
            .refresh_tree_view(&mut scene.tree, &mut scene.store, scene.id),
        Err(fret_base::TreeViewError::Pool(
            fret_data::VirtualRowPoolError::Capacity(8)
        ))
    ));

    resize(&mut scene, 140.0);
    assert!(!scene.frame(Duration::from_millis(16)));
    assert!(!scene.tree.take_anim_frame_request());
    assert_eq!(scene.view().mounted_rows().count(), 7);
    assert!(scene.view().row_node("7").is_none());
    assert!(scene.view().accepts_slot_token(token));
}

#[test]
fn signed_unsigned_and_string_rows_select_and_rename_without_aliasing() {
    let keys = [
        RowKey::Int(1),
        RowKey::Uint(1),
        RowKey::from("1"),
        RowKey::from("\0i1"),
        RowKey::from("\0u1"),
    ];
    for (key_type, cases) in [
        ("Int", &[(0, false), (0, true)][..]),
        ("u64", &[(1, false)][..]),
        (
            "String",
            &[(2, false), (3, false), (4, false), (3, true)][..],
        ),
    ] {
        let source = SCENE.replace(
            "key: String, label: String",
            &format!("key: {key_type}, label: String"),
        );
        let mut scene = Scene::with_source(
            &source,
            ROW,
            100.0,
            Some(5),
            None,
            keys.iter()
                .cloned()
                .map(|key| TreeRow::new_typed(key, "Old name")),
        );
        for &(index, by_key) in cases {
            let key = keys[index].clone();
            let node = scene.view().row_node_by_key(&key).unwrap();
            assert_eq!(scene.view().row_typed_key(node), Some(&key));
            let address = scene.view().row_key(node).unwrap().clone();
            assert_eq!(scene.view().row_node(&address), Some(node));
            let path = scene.view().row_path_by_key(&key, "row_key").unwrap();
            assert_eq!(scene.store.get(path), Some(&UiValue::from(key.focus_key())));
            let surface = scene.mount.root();
            assert!(if by_key {
                scene.runtime.focus_tree_item_by_key(
                    &mut scene.tree,
                    surface,
                    scene.id,
                    &key,
                    SeatId::PRIMARY,
                )
            } else {
                scene.runtime.focus_tree_item(
                    &mut scene.tree,
                    surface,
                    scene.id,
                    &address,
                    SeatId::PRIMARY,
                )
            });
            scene.layout();
            scene.refresh();
            scene.key(KeyCode::Enter, false);
            assert_eq!(scene.selection(), [key.to_value()]);
            assert!(if by_key {
                scene.runtime.rename_tree_row_by_key(
                    &mut scene.tree,
                    &mut scene.store,
                    surface,
                    scene.id,
                    &key,
                    SeatId::PRIMARY,
                )
            } else {
                scene.runtime.rename_tree_row(
                    &mut scene.tree,
                    &mut scene.store,
                    surface,
                    scene.id,
                    &address,
                    SeatId::PRIMARY,
                )
            });
            scene.dispatch(InputEvent::TextCommit("New name".into()));
            scene.key(KeyCode::Enter, false);
            let actions = scene
                .store
                .publish_frame(&mut scene.tree, [])
                .unwrap()
                .into_actions()
                .collect::<Vec<_>>();
            assert!(actions.iter().any(|action| {
            matches!(action, UiAction::Trigger { payload: Some(value), .. }
                if value.as_object().is_some_and(|fields|
                    fields["key"] == key.to_value() && fields["label"].as_str() == Some("New name")))
        }));
        }
    }
}

#[test]
fn revealing_an_unrealized_tree_row_preserves_a_horizontal_scrollbar_lease() {
    use fret_core::layout::Overflow;

    let template = ROW.replace("w: 200px", "w: 400px");
    let mut scene = Scene::with_template(
        &template,
        80.0,
        Some(6),
        None,
        (0..50).map(|index| TreeRow::new_typed(RowKey::Int(index), "Row")),
    );
    let content = scene
        .tree
        .find_by_key(scene.mount.root(), "content")
        .unwrap();
    let _ = scene
        .tree
        .node_mut(scene.viewport)
        .unwrap()
        .edit_style(|style| style.overflow_x = Overflow::Scroll);
    let _ = scene.tree.node_mut(content).unwrap().edit_style(|style| {
        style.w = Some(fret_core::layout::AxisSizing::Fixed(Length::Px(400.0)));
    });
    scene.layout();
    assert!(scene.tree.scroll_limit(scene.viewport)[0] > 0.0);
    let surface = scene.mount.root();
    let row = RowKey::Int(40);
    assert!(scene.view().row_node_by_key(&row).is_none());
    let horizontal = scene
        .tree
        .acquire_scroll_write_lease(surface, scene.viewport, 0)
        .unwrap();
    assert!(scene.tree.write_leased_scroll(horizontal, 20.0));
    assert!(scene.runtime.focus_tree_item_by_key(
        &mut scene.tree,
        surface,
        scene.id,
        &row,
        SeatId::PRIMARY
    ));
    scene.refresh();
    scene.layout();
    scene.refresh();
    let [x, y] = scene.tree.scroll_offset(scene.viewport);
    assert_eq!(x, 20.0);
    assert!(y > 0.0);
    assert!(scene.view().row_node_by_key(&row).is_some());
    assert_eq!(
        scene.tree.scroll_write_lease(scene.viewport, 0),
        Some(horizontal)
    );
    assert!(scene.tree.write_leased_scroll(horizontal, 40.0));
    assert_eq!(scene.tree.scroll_offset(scene.viewport), [40.0, y]);
}

#[test]
fn tree_row_pool_preserves_subpixel_wheel_motion_past_thirty_two_million_pixels() {
    use fret_core::input::PointerPhase;

    let mut scene = Scene::new(
        80.0,
        6,
        None,
        (0..10).map(|index| TreeRow::new_typed(format!("row{index}"), "Row")),
    );
    // One tall band gives the same distant scene as a million ordinary rows.
    let start = 32_125_000.0;
    assert!(
        scene
            .runtime
            .set_tree_row_height(
                &mut scene.tree,
                &mut scene.store,
                scene.id,
                "row0",
                Some(start),
            )
            .unwrap()
    );
    scene.layout();
    assert!(scene.tree.set_scroll_offset(scene.viewport, [0.0, start]));
    scene.refresh();
    scene.layout();
    let row = scene.view().row_node("row1").unwrap();
    let before = scene.tree.visual_bounds(row).unwrap();
    assert_eq!(before.y, 0.0);
    assert!(scene.dispatch(
        PointerPhase::Wheel([0.0, 0.0625], Modifiers::default()).at(PointerId::Mouse, [20.0, 8.0])
    ));
    scene.refresh();
    scene.layout();
    assert_eq!(scene.view().row_node("row1"), Some(row));
    assert_eq!(
        scene.tree.scroll_offset_f64(scene.viewport)[1],
        f64::from(start) + 0.0625
    );
    assert_eq!(scene.tree.visual_bounds(row).unwrap().y, before.y - 0.0625);
}

#[test]
fn string_row_key_projection_keeps_typed_item_identity() {
    let numeric = RowKey::Int(1);
    let text = RowKey::from("1");
    let mut scene = Scene::with_template(
        ROW,
        100.0,
        Some(5),
        None,
        [
            TreeRow::new_typed(numeric.clone(), "Number"),
            TreeRow::new_typed(text.clone(), "Text"),
        ],
    );
    let numeric_node = scene.view().row_node_by_key(&numeric).unwrap();
    let text_node = scene.view().row_node_by_key(&text).unwrap();
    assert_ne!(numeric_node, text_node);
    assert_eq!(scene.view().row_node("1"), Some(text_node));
    let path = scene.view().row_path_by_key(&numeric, "row_key").unwrap();
    assert_eq!(
        scene.store.get(path),
        Some(&UiValue::from(numeric.focus_key()))
    );
    scene.click(numeric_node);
    assert_eq!(scene.selection(), [numeric.to_value()]);
}

#[test]
fn immediate_f2_keeps_the_pending_shift_end_range_and_renames_the_revealed_row() {
    let mut scene = Scene::new(
        60.0,
        3,
        None,
        (0..10).map(|index| TreeRow::new_typed(index.to_string(), format!("Row {index}"))),
    );
    scene.focus();
    scene.key(KeyCode::Home, false);
    scene.key(KeyCode::Enter, false);
    assert_eq!(scene.selection(), [UiValue::from("0")]);
    assert!(scene.view().row_node("9").is_none());
    scene.key(KeyCode::End, true);
    scene.key(KeyCode::Function(2), false);
    scene.layout();
    scene.refresh();
    let expected: Vec<_> = (0..10)
        .map(|index| UiValue::from(index.to_string()))
        .collect();
    assert_eq!(scene.selection(), expected);
    let editor = scene.tree.focused().unwrap();
    assert_eq!(scene.tree.text_edit(editor).unwrap().draft(), "Row 9");
}
