use fret_core::{
    ActionId, ActiveInputDevice, EditMode, EditPhase, InputEvent, InputResponse, NavDirection,
    NodeId, NodeKind, NodeStyle, PathId, SeatId, UiAction, UiTree, UiValue,
    behaviors::{RowKey, SelectionMode},
    input::{
        DragKindId, DropZone, KeyCode, KeyStroke, Modifiers, PointerButton, PointerId,
        PointerPhase, ShortcutPlatform,
    },
    layout::{FlexDirection, LayoutDirection, LayoutPass, Length, RootSizing, ViewportMetrics},
    paint::PaintCache,
    text::TextLayoutCache,
};
use fret_data::{
    DataStore,
    frame::{SurfaceFrame, SurfaceFrameInput},
    parse_blueprint,
    patch::MountOptions,
};
use fret_render::{Color, DrawList};
use fret_widgets::{
    UiSurfaceRuntime, WIDGET_TAGS,
    edit_history::{EditHistory, MergeMode},
    primitives::{
        Primitive, TreeDrop, TreeModel, TreeModelError, TreeRow, TreeView, TreeVirtualOptions,
        Widgets,
    },
};

const HEIGHT: f32 = 20.0;
const RENAME: ActionId = ActionId(81);
const DELETE: ActionId = ActionId(82);
const ACTIVATE: ActionId = ActionId(83);
const REORDER: ActionId = ActionId(84);

struct Ui {
    tree: UiTree,
    widgets: Widgets,
    root: NodeId,
}

impl Ui {
    fn new() -> Self {
        let mut tree = UiTree::new();
        let root = tree.spawn(
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.flex_direction = FlexDirection::Column;
                style.width = Length::Percent(100.0);
                style.height = Length::Percent(100.0);
            }),
        );
        tree.set_shortcut_platform(ShortcutPlatform::Control);
        Self {
            tree,
            widgets: Widgets::default(),
            root,
        }
    }

    fn mount(&mut self, rows: impl IntoIterator<Item = TreeRow>, height: f32) -> NodeId {
        self.mount_with(rows, height, |_| {})
    }

    fn mount_with(
        &mut self,
        rows: impl IntoIterator<Item = TreeRow>,
        height: f32,
        configure: impl FnOnce(&mut TreeView),
    ) -> NodeId {
        let mut config =
            TreeView::virtualized(TreeModel::new(rows).unwrap(), SelectionMode::Multiple)
                .with_drag_kind(DragKindId(41))
                .with_virtual_options(TreeVirtualOptions {
                    row_height: HEIGHT,
                    overscan: 1,
                    ..Default::default()
                });
        config.on_rename = Some(RENAME);
        config.on_delete = Some(DELETE);
        config.on_activate = Some(ACTIVATE);
        config.on_drop = Some(REORDER);
        configure(&mut config);
        self.widgets
            .spawn(
                &mut self.tree,
                Some(self.root),
                Primitive::TreeView(config),
                NodeStyle::default().with(|style| {
                    style.width = Length::Percent(100.0);
                    style.height = Length::Px(height);
                    style.flex_shrink = 0.0;
                }),
            )
            .unwrap()
    }

    fn layout(&mut self) {
        let root = self.root;
        let pass = || {
            LayoutPass::new(ViewportMetrics::new([240.0, 360.0]))
                .for_root(root, RootSizing::Surface)
        };
        self.tree.layout(pass());
        self.widgets.sync_layout(&mut self.tree);
        self.tree.layout(pass());
    }

    fn dispatch(&mut self, event: InputEvent) -> InputResponse {
        self.widgets
            .dispatch(&mut self.tree, self.root, event, Default::default())
    }

    fn key(&mut self, key: KeyCode, modifiers: Modifiers) {
        let response = self.dispatch(InputEvent::KeyDown {
            stroke: KeyStroke::logical(key, modifiers),
            repeat: false,
        });
        assert!(response.consumed);
    }

    fn focus(&mut self, outline: NodeId, key: &str, seat: SeatId) {
        assert!(
            self.widgets
                .focus_tree_row(&mut self.tree, self.root, outline, key, seat)
        );
    }

    fn selected(&self, outline: NodeId) -> Vec<&str> {
        let mut selected: Vec<_> = self
            .widgets
            .tree_selection(outline)
            .unwrap()
            .iter()
            .map(RowKey::as_str)
            .collect();
        selected.sort_unstable();
        selected
    }

    fn point(&self, outline: NodeId, key: &str, fraction: f32) -> [f32; 2] {
        let row = self.widgets.tree_row(outline, key).unwrap();
        let bounds = self.tree.visual_bounds(row).unwrap();
        assert!(
            bounds.width > 0.0 && bounds.height > 0.0,
            "{key} bounds {bounds:?}, viewport {:?}, surface {:?}",
            self.tree.bounds(outline),
            self.tree.bounds(self.root),
        );
        [
            bounds.x + bounds.width * 0.75,
            bounds.y + bounds.height * fraction,
        ]
    }

    fn pointer(&mut self, phase: PointerPhase, point: [f32; 2]) {
        let _ = self.dispatch(phase.at(PointerId::Mouse, point));
    }

    fn drag_to(&mut self, from: [f32; 2], to: [f32; 2]) {
        self.pointer(PointerPhase::Down(PointerButton::Primary), from);
        self.pointer(PointerPhase::Move([to[0] - from[0], to[1] - from[1]]), to);
        assert!(self.tree.drag_session().is_some());
    }

    fn take_drop(&mut self, outline: NodeId) -> TreeDrop {
        self.tree
            .drain_actions()
            .find_map(|action| match action {
                UiAction::Trigger {
                    source,
                    action: REORDER,
                    payload: Some(value),
                    ..
                } if source == outline => TreeDrop::from_value(&value),
                _ => None,
            })
            .expect("model-addressed drop")
    }
}

fn row(key: &str, parent: Option<&str>, expanded: bool) -> TreeRow {
    TreeRow {
        parent: parent.map(RowKey::new),
        expanded,
        ..TreeRow::new(key, key)
    }
}

fn shift() -> Modifiers {
    Modifiers {
        shift: true,
        ..Default::default()
    }
}

#[test]
fn page_and_typeahead_navigate_by_key_and_select_across_recycled_windows() {
    let mut ui = Ui::new();
    let rows = [
        row("world", None, true),
        row("group", Some("world"), true),
        row("parent", Some("group"), true),
    ]
    .into_iter()
    .chain((0..9997).map(|index| {
        let mut row = row(&format!("part-{index}"), Some("parent"), false);
        if index == 8_000 {
            row.label = "Unique distant item".into();
        }
        row
    }));
    let outline = ui.mount(rows, 5.0 * HEIGHT);
    ui.layout();
    let old_parent = ui.widgets.tree_row(outline, "parent").unwrap();
    let retired = ui.tree.semantics_id(old_parent);
    ui.focus(outline, "world", SeatId::PRIMARY);
    ui.key(KeyCode::Space, Modifiers::default());
    ui.key(KeyCode::PageDown, shift());
    assert_eq!(ui.tree.key(ui.tree.focused().unwrap()), Some("part-2"));
    assert_eq!(ui.widgets.tree_selection(outline).unwrap().len(), 6);
    ui.key(KeyCode::End, shift());
    ui.layout();
    assert_eq!(ui.tree.key(ui.tree.focused().unwrap()), Some("part-9996"));
    assert_eq!(ui.tree.scroll_offset(outline)[1], (10_000.0 - 5.0) * HEIGHT);
    assert_eq!(ui.widgets.tree_selection(outline).unwrap().len(), 10_000);
    assert!(ui.tree.len() <= 3 + 8 * 4);
    assert!(ui.widgets.tree_row(outline, "parent").is_none());
    assert!(ui.tree.node_for_semantics_id(retired).is_none());

    ui.key(KeyCode::Character("u".into()), Modifiers::default());
    assert_eq!(ui.tree.key(ui.tree.focused().unwrap()), Some("part-8000"));
    assert_eq!(ui.selected(outline), ["part-8000"]);
    for key in [KeyCode::Function(2), KeyCode::Delete, KeyCode::Enter] {
        ui.key(key, Modifiers::default());
    }
    let actions: Vec<_> = ui
        .tree
        .drain_actions()
        .filter_map(|action| match action {
            UiAction::Trigger {
                action,
                payload: Some(value),
                ..
            } => Some((action, value)),
            _ => None,
        })
        .collect();
    assert_eq!(
        actions,
        [
            (RENAME, "part-8000".into()),
            (DELETE, UiValue::List(["part-8000".into()].into())),
            (ACTIVATE, "part-8000".into()),
        ]
    );
    ui.key(KeyCode::Home, Modifiers::default());
    assert_eq!(ui.tree.key(ui.tree.focused().unwrap()), Some("world"));
    assert_eq!(ui.tree.scroll_offset(outline)[1], 0.0);
}

#[test]
fn primary_space_additive_click_range_and_rtl_follow_the_active_seat() {
    let mut ui = Ui::new();
    ui.tree.set_shortcut_platform(ShortcutPlatform::MacOs);
    let outline = ui.mount(
        [
            row("first", None, false),
            row("branch", None, false),
            row("child", Some("branch"), false),
            row("second", None, false),
            row("third", None, false),
            row("last", None, false),
        ],
        120.0,
    );
    ui.layout();
    let branch = ui.widgets.tree_row(outline, "branch").unwrap();
    let fold = ui.widgets.tree_row_parts(branch).unwrap().fold.unwrap();
    let glyph = ui.tree.children(fold)[0];
    assert!(matches!(ui.tree.kind(glyph), Some(NodeKind::Text(text)) if text == "▸"));
    ui.tree
        .node_mut(outline)
        .unwrap()
        .edit_style(|style| style.direction = LayoutDirection::Rtl)
        .unwrap();
    ui.layout();
    assert!(matches!(ui.tree.kind(glyph), Some(NodeKind::Text(text)) if text == "◂"));
    ui.focus(outline, "first", SeatId::PRIMARY);
    ui.key(KeyCode::Space, Modifiers::default());
    ui.focus(outline, "second", SeatId::PRIMARY);
    let primary = ShortcutPlatform::MacOs.primary_modifiers();
    ui.key(KeyCode::Space, primary);
    assert_eq!(ui.selected(outline), ["first", "second"]);
    ui.tree.set_input_modifiers(Modifiers {
        shift: true,
        ..primary
    });
    let point = ui.point(outline, "last", 0.5);
    ui.pointer(PointerPhase::Down(PointerButton::Primary), point);
    ui.pointer(PointerPhase::Up(PointerButton::Primary), point);
    assert_eq!(ui.selected(outline), ["first", "last", "second", "third"]);

    let secondary = SeatId(1);
    ui.focus(outline, "branch", secondary);
    for expected in ["branch", "child"] {
        let result = ui.dispatch(InputEvent::Navigate {
            direction: NavDirection::Left,
            device: ActiveInputDevice::Gamepad,
            seat: secondary,
        });
        assert!(result.consumed);
        assert_eq!(
            ui.widgets
                .tree_active_key(outline, secondary)
                .map(RowKey::as_str),
            Some(expected)
        );
    }
    assert_eq!(
        ui.widgets
            .tree_active_key(outline, SeatId::PRIMARY)
            .map(RowKey::as_str),
        Some("last")
    );
    assert_eq!(ui.selected(outline), ["child"]);
    ui.key(KeyCode::Arrow(NavDirection::Up), shift());
    assert_eq!(ui.selected(outline), ["second", "third"]);
}

#[test]
fn drag_checks_the_model_waits_for_hover_and_records_one_exact_reparent() {
    let mut ui = Ui::new();
    let outline = ui.mount(
        [
            row("source", None, true),
            row("protected", Some("source"), false),
            row("peers", None, true),
            row("prior", Some("peers"), false),
            row("peer", Some("peers"), false),
            row("next", Some("peers"), false),
            row("folder", None, false),
            row("existing", Some("folder"), false),
            row("other", None, false),
        ]
        .into_iter()
        .chain((0..80).map(|i| row(&format!("extra-{i}"), None, false))),
        180.0,
    );
    ui.layout();
    let original = ui
        .widgets
        .tree_model(outline)
        .unwrap()
        .children(None)
        .unwrap()
        .to_vec();
    ui.focus(outline, "source", SeatId::PRIMARY);
    ui.key(KeyCode::Space, Modifiers::default());
    ui.focus(outline, "peer", SeatId::PRIMARY);
    ui.key(
        KeyCode::Space,
        ShortcutPlatform::Control.primary_modifiers(),
    );
    ui.tree.set_input_modifiers(Modifiers::default());
    let from = ui.point(outline, "source", 0.5);
    let invalid = ui.point(outline, "protected", 0.5);
    ui.drag_to(from, invalid);
    assert!(ui.tree.drag_over().is_none());
    ui.pointer(PointerPhase::Up(PointerButton::Primary), invalid);
    assert!(matches!(
        ui.tree.drain_actions().next(),
        Some(UiAction::DragCancel { .. })
    ));

    let to = ui.point(outline, "folder", 0.5);
    ui.drag_to(from, to);
    assert_eq!(ui.tree.drag_session().unwrap().payload().handles.len(), 2);
    assert_eq!(
        ui.tree.drag_over(),
        ui.widgets
            .tree_row(outline, "folder")
            .map(|row| (row, DropZone::Inside))
    );
    let _ = ui.tree.tick_caret(0.49);
    ui.widgets.sync_layout(&mut ui.tree);
    assert!(
        !ui.widgets
            .tree_model(outline)
            .unwrap()
            .row("folder")
            .unwrap()
            .expanded
    );
    let _ = ui.tree.tick_caret(0.011);
    ui.layout();
    assert!(
        ui.widgets
            .tree_model(outline)
            .unwrap()
            .row("folder")
            .unwrap()
            .expanded
    );
    ui.pointer(PointerPhase::Up(PointerButton::Primary), to);
    let drop = ui.take_drop(outline);
    assert_eq!(drop.sources, [RowKey::new("source"), RowKey::new("peer")]);
    assert_eq!(
        (drop.target.as_str(), drop.zone),
        ("folder", DropZone::Inside)
    );
    let cycle = TreeDrop {
        target: "protected".into(),
        ..drop.clone()
    };
    let mut history = EditHistory::default();
    let receipt = ui
        .widgets
        .edit_tree_model(&mut ui.tree, outline, |model| {
            assert!(!model.can_reparent(&cycle));
            assert_eq!(model.reparent_with_undo(&cycle), Err(TreeModelError::Cycle));
            assert!(model.can_reparent(&drop));
            model.reparent_with_undo(&drop).unwrap()
        })
        .unwrap();
    history.push_entry(
        receipt.into_history_entry("Reparent rows"),
        MergeMode::Disable,
    );
    let folder = |ui: &Ui| {
        ui.widgets
            .tree_model(outline)
            .unwrap()
            .children(Some("folder"))
            .unwrap()
            .to_vec()
    };
    assert_eq!(
        folder(&ui),
        [
            RowKey::new("existing"),
            RowKey::new("source"),
            RowKey::new("peer")
        ]
    );
    assert_eq!(history.undo_len(), 1);
    assert!(history.undo(
        |commands| ui.widgets.edit_tree_model(&mut ui.tree, outline, |model| {
            model.undo_reparent(&commands[0]).is_ok()
        }) == Some(true)
    ));
    let model = ui.widgets.tree_model(outline).unwrap();
    assert_eq!(model.children(None).unwrap(), original);
    assert_eq!(
        model.children(Some("peers")).unwrap(),
        [
            RowKey::new("prior"),
            RowKey::new("peer"),
            RowKey::new("next")
        ]
    );
    assert_eq!(
        model.children(Some("folder")).unwrap(),
        [RowKey::new("existing")]
    );
    assert_eq!(
        model.row("protected").unwrap().parent.as_deref(),
        Some("source")
    );
    assert!(history.redo(
        |commands| ui.widgets.edit_tree_model(&mut ui.tree, outline, |model| {
            model.redo_reparent(&commands[0]).is_ok()
        }) == Some(true)
    ));
    assert_eq!(
        folder(&ui),
        [
            RowKey::new("existing"),
            RowKey::new("source"),
            RowKey::new("peer")
        ]
    );
}

#[test]
fn deep_multi_row_drop_uses_model_preorder_including_hidden_rows() {
    const DEPTH: usize = 2_500;
    let keys: Vec<_> = (0..DEPTH)
        .map(|index| RowKey::new(format!("chain-{index}")))
        .collect();
    let rows = [
        row("destination", None, false),
        row("existing", Some("destination"), false),
    ]
    .into_iter()
    .chain(keys.iter().enumerate().map(|(index, key)| {
        row(
            key,
            index.checked_sub(1).map(|parent| keys[parent].as_str()),
            true,
        )
    }));
    let mut ui = Ui::new();
    let outline = ui.mount(rows, 100.0);
    ui.layout();
    ui.focus(outline, &keys[0], SeatId::PRIMARY);
    ui.key(KeyCode::Space, Modifiers::default());
    ui.key(KeyCode::End, shift());
    assert_eq!(ui.widgets.tree_selection(outline).unwrap().len(), DEPTH);

    assert_eq!(
        ui.widgets.edit_tree_model(&mut ui.tree, outline, |model| {
            model.set_expanded("chain-3", false)
        }),
        Some(true)
    );
    let _ = ui.tree.set_scroll_offset(outline, [0.0, 0.0]);
    ui.layout();
    assert!(ui.widgets.tree_row(outline, &keys[DEPTH - 1]).is_none());
    let from = ui.point(outline, &keys[0], 0.5);
    let to = ui.point(outline, "destination", 0.5);
    ui.drag_to(from, to);
    assert_eq!(
        ui.tree.drag_session().unwrap().payload().handles.len(),
        DEPTH
    );
    ui.pointer(PointerPhase::Up(PointerButton::Primary), to);
    let drop = ui.take_drop(outline);
    assert_eq!(drop.sources, keys);
    assert_eq!(
        (drop.target.as_str(), drop.zone),
        ("destination", DropZone::Inside)
    );
    assert!(ui.tree.len() <= 3 + 7 * 4);

    ui.widgets
        .edit_tree_model(&mut ui.tree, outline, |model| {
            let undo = model.reparent_with_undo(&drop).unwrap();
            assert_eq!(
                model.children(Some("destination")).unwrap(),
                [RowKey::new("existing"), keys[0].clone()]
            );
            assert_eq!(model.row(&keys[1]).unwrap().parent.as_ref(), Some(&keys[0]));
            model.undo_reparent(&undo).unwrap();
            assert_eq!(
                model.children(None).unwrap(),
                [drop.target, keys[0].clone()]
            );
        })
        .unwrap();
}

#[test]
fn asterisk_opens_5000_branches_with_one_expanded_binding_commit() {
    const BRANCHES: usize = 5_000;
    const EXPAND: ActionId = ActionId(85);
    const EXPANDED: PathId = PathId(86);
    let rows = (0..BRANCHES).flat_map(|index| {
        let branch = format!("branch-{index}");
        [
            row(&branch, None, false),
            row(&format!("child-{index}"), Some(&branch), false),
        ]
    });
    let mut ui = Ui::new();
    let outline = ui.mount_with(rows, 100.0, |config| {
        config.expanded_path = Some(EXPANDED);
        config.on_expand = Some(EXPAND);
    });
    ui.layout();
    ui.focus(outline, "branch-0", SeatId::PRIMARY);
    ui.key(KeyCode::Character("*".into()), shift());

    let model = ui.widgets.tree_model(outline).unwrap();
    assert_eq!(model.visible().len(), BRANCHES * 2);
    for index in 0..BRANCHES {
        let key = &model.visible()[index * 2];
        assert!(model.row(key).unwrap().expanded);
        assert_eq!(
            model.visible_index(&format!("child-{index}")),
            Some(index * 2 + 1)
        );
    }
    assert!(ui.tree.len() <= 3 + 7 * 4);
    let mut binding_commits = 0;
    let mut notifications = 0;
    for action in ui.tree.drain_actions() {
        match action {
            UiAction::SetPath {
                source,
                path: EXPANDED,
                mode: EditMode::Absolute(value),
                phase: EditPhase::Commit,
                ..
            } if source == outline => {
                assert_eq!(value.as_list().unwrap().len(), BRANCHES);
                binding_commits += 1;
            }
            UiAction::Trigger {
                source,
                action: EXPAND,
                payload: Some(value),
                ..
            } if source == outline => {
                let payload = value.as_object().unwrap();
                assert_eq!(payload["expanded"], UiValue::Bool(true));
                assert_eq!(
                    payload["key"],
                    format!("branch-{notifications}").as_str().into()
                );
                notifications += 1;
            }
            unexpected => panic!("unexpected expansion action {unexpected:?}"),
        }
    }
    assert_eq!(binding_commits, 1);
    assert_eq!(notifications, BRANCHES);
    ui.key(KeyCode::Character("*".into()), shift());
    assert!(ui.tree.drain_actions().next().is_none());
}

#[test]
fn leaf_drop_zones_autoscroll_and_other_outlines_do_not_reinterpret_handles() {
    let mut ui = Ui::new();
    let rows = || (0..40).map(|i| row(&format!("row-{i}"), None, false));
    let first = ui.mount(rows(), 140.0);
    let second = ui.mount(rows(), 140.0);
    ui.layout();
    let from = ui.point(first, "row-0", 0.5);
    let foreign = ui.point(second, "row-3", 0.5);
    ui.drag_to(from, foreign);
    assert!(ui.tree.drag_over().is_none());
    ui.pointer(PointerPhase::Up(PointerButton::Primary), foreign);
    assert!(matches!(
        ui.tree.drain_actions().next(),
        Some(UiAction::DragCancel { .. })
    ));

    let before = ui.point(first, "row-3", 0.49);
    ui.drag_to(from, before);
    let target = ui.widgets.tree_row(first, "row-3").unwrap();
    assert_eq!(ui.tree.drag_over(), Some((target, DropZone::Before)));
    let after = ui.point(first, "row-3", 0.51);
    ui.pointer(PointerPhase::Move([0.0, after[1] - before[1]]), after);
    assert_eq!(ui.tree.drag_over(), Some((target, DropZone::After)));
    let edge = ui.point(first, "row-6", 0.93);
    ui.pointer(PointerPhase::Move([0.0, edge[1] - after[1]]), edge);
    let source = ui.widgets.tree_row(first, "row-0").unwrap();
    for _ in 0..8 {
        let _ = ui.tree.tick_caret(1.0 / 60.0);
        ui.layout();
    }
    assert!(ui.tree.scroll_offset(first)[1] > 2.0 * HEIGHT);
    assert_eq!(ui.tree.scroll_offset(second)[1], 0.0);
    assert_eq!(ui.widgets.tree_row(first, "row-0"), Some(source));
    let _ = ui.dispatch(InputEvent::PointerCancel {
        id: PointerId::Mouse,
    });
    assert!(ui.tree.drag_session().is_none());
}

#[test]
fn edge_scroll_retargets_stationary_drag_and_waits_for_the_new_folder() {
    let mut ui = Ui::new();
    let outline = ui.mount(
        (0..16)
            .map(|index| match index {
                4 => row("first-folder", None, false),
                15 => row("last-folder", None, false),
                _ => row(&format!("row-{index}"), None, false),
            })
            .chain([
                row("first-child", Some("first-folder"), false),
                row("last-child", Some("last-folder"), false),
            ]),
        100.0,
    );
    let mut store = DataStore::new();
    let mut text = TextLayoutCache::new();
    let mut paint_cache = PaintCache::new();
    let mut draw = DrawList::new();
    let mut frame = |ui: &mut Ui, elapsed| {
        let _ = ui.tree.tick_caret(elapsed);
        UiSurfaceRuntime {
            frame: SurfaceFrame {
                tree: &mut ui.tree,
                store: &mut store,
                text: &mut text,
                paint_cache: &mut paint_cache,
                draw_list: &mut draw,
            },
            widgets: &mut ui.widgets,
        }
        .step(
            SurfaceFrameInput::new(ui.root, ViewportMetrics::new([240.0, 360.0]), 1.0, elapsed),
            [],
        )
        .unwrap();
    };
    let over_key = |ui: &Ui| {
        ui.tree
            .drag_over()
            .and_then(|(row, zone)| Some((RowKey::new(ui.tree.key(row)?), zone)))
    };
    frame(&mut ui, 0.0);
    let from = ui.point(outline, "row-0", 0.5);
    let point = ui.point(outline, "first-folder", 0.5);
    ui.drag_to(from, point);
    assert_eq!(
        over_key(&ui),
        Some(("first-folder".into(), DropZone::Inside))
    );

    let new_hit = Some(("last-folder".into(), DropZone::Inside));
    for _ in 0..16 {
        frame(&mut ui, 0.05);
        if over_key(&ui) == new_hit {
            break;
        }
    }
    assert_eq!(over_key(&ui), new_hit);
    assert!(ui.tree.scroll_offset(outline)[1] >= 10.0 * HEIGHT);
    let veto = |_: &UiTree, _, _, _: &fret_core::input::DragPayload, _| false;
    let _ = ui.widgets.sync_layout_with_options(
        &mut ui.tree,
        fret_core::DispatchOptions {
            drop_allowed: Some(&veto),
            ..Default::default()
        },
    );
    assert!(over_key(&ui).is_none());
    let accept = |_: &UiTree, _, _, _: &fret_core::input::DragPayload, _| true;
    let _ = ui.widgets.sync_layout_with_options(
        &mut ui.tree,
        fret_core::DispatchOptions {
            drop_allowed: Some(&accept),
            ..Default::default()
        },
    );
    assert_eq!(over_key(&ui), new_hit);
    let expanded = |ui: &Ui, key| {
        ui.widgets
            .tree_model(outline)
            .unwrap()
            .row(key)
            .unwrap()
            .expanded
    };
    frame(&mut ui, 0.49);
    assert!(!expanded(&ui, "first-folder"));
    assert!(!expanded(&ui, "last-folder"));
    frame(&mut ui, 0.011);
    assert!(expanded(&ui, "last-folder"));
    assert!(!expanded(&ui, "first-folder"));
    assert!(ui.tree.len() <= 4 + 8 * 4);
}

#[test]
fn empty_folders_keep_the_inside_zone_and_true_leaves_keep_half_splits() {
    let mut ui = Ui::new();
    let mut empty = row("explicit-folder", None, false);
    empty.accepts_children = true;
    let outline = ui.mount(
        [
            row("source", None, false),
            row("leaf", None, false),
            row("emptied-folder", None, false),
            row("former-child", Some("emptied-folder"), false),
            empty,
        ],
        120.0,
    );
    assert_eq!(
        ui.widgets.edit_tree_model(&mut ui.tree, outline, |model| {
            model.remove_subtree("former-child")
        }),
        Some(true)
    );
    ui.layout();
    let from = ui.point(outline, "source", 0.5);
    let before = ui.point(outline, "leaf", 0.49);
    ui.drag_to(from, before);
    let mut previous = before;
    for (key, fraction, zone) in [
        ("leaf", 0.49, DropZone::Before),
        ("leaf", 0.51, DropZone::After),
        ("explicit-folder", 0.5, DropZone::Inside),
        ("emptied-folder", 0.24, DropZone::Before),
        ("emptied-folder", 0.76, DropZone::After),
        ("emptied-folder", 0.5, DropZone::Inside),
    ] {
        let point = ui.point(outline, key, fraction);
        ui.pointer(PointerPhase::Move([0.0, point[1] - previous[1]]), point);
        assert_eq!(
            ui.tree.drag_over(),
            ui.widgets.tree_row(outline, key).map(|row| (row, zone))
        );
        previous = point;
    }
    ui.pointer(PointerPhase::Up(PointerButton::Primary), previous);
    let drop = ui.take_drop(outline);
    assert_eq!(
        (drop.target.as_str(), drop.zone),
        ("emptied-folder", DropZone::Inside)
    );
    ui.widgets
        .edit_tree_model(&mut ui.tree, outline, |model| {
            let into_leaf = TreeDrop {
                target: "leaf".into(),
                ..drop.clone()
            };
            assert_eq!(
                model.reparent_with_undo(&into_leaf),
                Err(TreeModelError::NotContainer("leaf".into()))
            );
            model.reparent_with_undo(&drop).unwrap();
            assert_eq!(
                model.row("source").unwrap().parent.as_deref(),
                Some("emptied-folder")
            );
        })
        .unwrap();
}

#[test]
fn model_edits_update_only_the_visible_order_and_reject_invalid_parentage() {
    let mut model = TreeModel::new([
        row("leaf", Some("parent"), false),
        row("parent", Some("root"), true),
        row("root", None, false),
        row("next", None, false),
    ])
    .unwrap();
    assert_eq!(model.visible(), [RowKey::new("root"), RowKey::new("next")]);
    assert_eq!(model.level("leaf"), Some(2));
    assert!(model.set_expanded("root", true));
    model
        .insert(row("earlier", Some("parent"), false), 0)
        .unwrap();
    assert_eq!(model.visible_index("leaf"), Some(3));
    assert_eq!(model.visible_index("next"), Some(4));
    assert!(model.set_label("leaf", "Renamed"));
    assert!(model.remove_subtree("parent"));
    assert!(model.row("leaf").is_none());
    assert_eq!(model.visible_index("next"), Some(1));
    assert!(matches!(
        TreeModel::new([row("a", Some("b"), true), row("b", Some("a"), true)]),
        Err(TreeModelError::Cycle)
    ));
}

#[test]
fn layout_keeps_active_ime_and_one_explicit_rename_row_resident() {
    let mut ui = Ui::new();
    let outline = ui.mount(
        (0..100).map(|i| row(&format!("row-{i}"), None, false)),
        100.0,
    );
    ui.layout();
    let first = ui.widgets.tree_row(outline, "row-0").unwrap();
    let label = ui.widgets.tree_row_parts(first).unwrap().label.unwrap();
    ui.tree
        .node_mut(label)
        .unwrap()
        .edit_style(|style| style.focus_mode = fret_core::FocusMode::All)
        .unwrap();
    ui.tree.set_text_input(label, Some(Default::default()));
    assert!(ui.tree.set_focus_in(ui.root, label));
    assert!(
        ui.dispatch(InputEvent::ImePreedit {
            text: "输入".into(),
            selection_utf16: None
        })
        .consumed
    );
    let entity = ui.tree.semantics_id(label);
    assert!(ui.tree.marked_range_utf16(label).is_some());
    assert!(
        ui.widgets
            .set_tree_rename_row(&mut ui.tree, outline, Some("row-2"))
    );
    let rename = ui.widgets.tree_row(outline, "row-2").unwrap();
    assert!(ui.tree.set_scroll_offset(outline, [0.0, HEIGHT * 80.0]));
    ui.layout();
    assert_eq!(ui.widgets.tree_row(outline, "row-0"), Some(first));
    assert_eq!(ui.widgets.tree_row(outline, "row-2"), Some(rename));
    assert_eq!(ui.tree.node_for_semantics_id(entity), Some(label));
    assert!(ui.tree.marked_range_utf16(label).is_some());
    assert!(ui.tree.len() <= 3 + 9 * 4);

    assert!(ui.widgets.set_tree_rename_row(&mut ui.tree, outline, None));
    assert!(ui.widgets.tree_row(outline, "row-2").is_none());
    ui.focus(outline, "row-80", SeatId::PRIMARY);
    ui.layout();
    assert!(ui.widgets.tree_row(outline, "row-0").is_none());
    assert!(ui.tree.node_for_semantics_id(entity).is_none());
}

#[test]
fn authored_model_mounts_styled_rows_in_the_runtime_and_emits_a_keyed_drop() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let rows = store.path("rows");
    let selection = store.path("selected");
    let items = (0..40).map(|index| {
        let key = format!("row-{index}");
        UiValue::Object(std::sync::Arc::new(
            [
                ("id".into(), key.as_str().into()),
                ("label".into(), key.as_str().into()),
            ]
            .into(),
        ))
    });
    assert!(store.set(rows, UiValue::List(items.collect())));
    let source = r##"
        action "outline.reorder"
        template Main {
            scroll_view id=viewport width="100%" height="100%" focusable=#false {
                tree_view id=outline width="100%" model="{rows}" row-height=20 overscan=0 \
                    selection-mode=multiple bind:selection="{selected}" drag-kind=41 on-drop="outline.reorder" {
                    box display=none {
                        box part=row bg="#123456" {
                            box part=fold width=17
                            text "Label" part=label
                        }
                    }
                }
            }
        }
    "##;
    let mut mount = parse_blueprint(source)
        .unwrap()
        .compile(WIDGET_TAGS)
        .unwrap()
        .mount(
            &mut tree,
            &mut store,
            "Main",
            MountOptions {
                track_changes: true,
                ..Default::default()
            },
        )
        .unwrap();
    let root = mount.root();
    tree.node_mut(root)
        .unwrap()
        .edit_style(|style| {
            style.width = Length::Percent(100.0);
            style.height = Length::Percent(100.0);
        })
        .unwrap();
    let mut ui = Ui {
        tree,
        widgets: Widgets::default(),
        root,
    };
    let mut text = TextLayoutCache::new();
    let mut paint_cache = PaintCache::new();
    let mut draw = DrawList::new();
    let mut frame = |ui: &mut Ui, store: &mut DataStore| {
        UiSurfaceRuntime {
            frame: SurfaceFrame {
                tree: &mut ui.tree,
                store,
                text: &mut text,
                paint_cache: &mut paint_cache,
                draw_list: &mut draw,
            },
            widgets: &mut ui.widgets,
        }
        .step(
            SurfaceFrameInput::new(root, ViewportMetrics::new([240.0, 100.0]), 1.0, 0.0),
            [&mut mount],
        )
        .unwrap();
    };
    frame(&mut ui, &mut store);
    let outline = ui.tree.find_by_key(root, "outline").unwrap();
    let target = ui.widgets.tree_row(outline, "row-4").unwrap();
    let viewport = ui.tree.find_by_key(root, "viewport").unwrap();
    assert!(
        ui.widgets.tree_row(outline, "row-5").is_none(),
        "viewport {:?}, outline {:?}",
        ui.tree.bounds(viewport),
        ui.tree.bounds(outline),
    );
    assert_eq!(
        ui.tree.style(target).unwrap().background,
        Color::from_srgb8(0x12, 0x34, 0x56, 0xff)
    );
    let fold = ui.widgets.tree_row_parts(target).unwrap().fold.unwrap();
    assert_eq!(ui.tree.style(fold).unwrap().width, Length::Px(17.0));
    assert_eq!(ui.tree.visual_bounds(target).unwrap().height, HEIGHT);

    let _ = ui.widgets.edit_tree_model(&mut ui.tree, outline, |model| {
        model.set_label("row-4", "Local label")
    });
    assert!(store.set(selection, UiValue::List(["row-4".into()].into())));
    frame(&mut ui, &mut store);
    assert_eq!(
        ui.widgets
            .tree_model(outline)
            .unwrap()
            .row("row-4")
            .unwrap()
            .label,
        "Local label"
    );
    assert_eq!(ui.selected(outline), ["row-4"]);
    let from = ui.point(outline, "row-4", 0.5);
    let to = ui.point(outline, "row-1", 0.25);
    ui.drag_to(from, to);
    ui.pointer(PointerPhase::Up(PointerButton::Primary), to);
    let authored = ui
        .tree
        .drain_actions()
        .find_map(|action| match action {
            UiAction::Trigger {
                source,
                action,
                payload: Some(value),
                ..
            } if source == outline
                && store.action_interner().resolve(action) == Some("outline.reorder") =>
            {
                TreeDrop::from_value(&value)
            }
            _ => None,
        })
        .unwrap();
    assert_eq!(
        authored,
        TreeDrop {
            sources: vec!["row-4".into()],
            target: "row-1".into(),
            zone: DropZone::Before
        }
    );
}
