//! Drives collisions between retained controls through input, layout, and publication.

use std::time::Duration;

use fret_base::{
    BaseRuntime, CONTROL_TAGS, ControlId, FieldValidationState, Toast, ToastTimer, TreeRow,
    UiSurfaceRuntime, WriteRejection,
};
use fret_core::{
    FrameClockSample, InputEvent, KeyCode, KeyStroke, Modifiers, NodeId, PointerButton, PointerId,
    SeatId, UiAction, UiTree, WakeDemand, WakeReason,
    behaviors::{LayerKind, PlacementSide, PlacementTarget},
    input::PointerPhase,
    layout::Direction,
    paint::PaintCache,
    semantics::SemanticsFlags,
    text::{TextLayoutCache, TextStyle},
};
use fret_data::{
    DataStore, UiValue,
    frame::SurfaceFrame,
    parse_blueprint,
    patch::{MountOptions, MountedBlueprint},
};
use fret_dockspace::{
    DockChromeState, PanePlacement, SolvedSurface, TabLabelMeasurer, TabTextNodes,
    dockspace::{
        Axis, CloseOutcome, CloseScope, DefaultMetrics, DockEffect, DockLayout, DockNode,
        DockPolicy, DockRoot, DockSurface, Dockspace, DropZone, ItemId, LayoutDirection,
        LogicalRect, PhysicalRect, RootId, SurfaceId,
    },
    native::native_pane,
};
use fret_render::UiSurface;
use fret_table::{ColumnDef, DATA_TABLE_TAG, Row, TableRowKey, Tables, WindowRequest};
use fret_test::{Finder, FretTester, assert_retained_topology};

const SIZE: (f32, f32) = (480.0, 320.0);

fn mount(source: &str) -> FretTester {
    let mut ui = FretTester::mount(parse_blueprint(source).unwrap(), "Main", SIZE, CONTROL_TAGS)
        .expect("mount composed controls");
    frame(&mut ui);
    ui
}

fn frame(ui: &mut FretTester) {
    ui.pump(Duration::ZERO).expect("settle composed controls");
}

#[track_caller]
fn node(ui: &FretTester, key: &str) -> NodeId {
    ui.tree
        .find_by_key(ui.root(), key)
        .unwrap_or_else(|| panic!("missing node {key}"))
}

fn control(ui: &FretTester, key: &str) -> ControlId {
    ui.base.control(node(ui, key)).expect("mounted controller")
}

fn center(tree: &UiTree, node: NodeId) -> [f32; 2] {
    let rect = tree.visual_bounds(node).expect("laid out node");
    [rect.x + rect.width / 2.0, rect.y + rect.height / 2.0]
}

fn click(ui: &mut FretTester, key: &str) {
    ui.click(&Finder::Key(key), true)
        .expect("click visible control");
    frame(ui);
}

fn key(ui: &mut FretTester, code: KeyCode, modifiers: Modifiers) {
    let stroke = KeyStroke::logical(code, modifiers);
    ui.dispatch(InputEvent::KeyDown {
        stroke: stroke.clone(),
        repeat: false,
    });
    ui.dispatch(InputEvent::KeyUp { stroke });
    frame(ui);
}

fn press(ui: &mut FretTester, code: KeyCode) {
    key(ui, code, Modifiers::default());
}

#[track_caller]
fn assert_no_captures(tree: &UiTree) {
    assert_eq!(tree.pointer_captures_with_devices().count(), 0);
}

fn action_payloads(ui: &mut FretTester, name: &str) -> Vec<Option<UiValue>> {
    ui.take_output()
        .actions
        .into_iter()
        .filter_map(|action| match action {
            UiAction::Trigger {
                action, payload, ..
            } if ui.store.action_interner().resolve(action) == Some(name) => Some(payload),
            _ => None,
        })
        .collect()
}

const NESTED: &str = r#"@fret(1)

export component Main() {
    scroll_area() {
        scroll_view(w: 480px, h: 320px, axis: .y) as part viewport {
            OUTER(OUTER_PROPS) {
                button(key: "opener", a11y_label: "Edit project", w: 140px, h: 32px) as part trigger
                col(key: "panel", w: 300px, h: 244px, pad: 12px) as part content {
                    button(key: "close", a11y_label: "Close project", w: 112px, h: 28px, autofocus: true) as part close
                    scroll_area() {
                        scroll_view(key: "scroll", w: 256px, h: 188px, axis: .y) as part viewport {
                            col() {
                                frame(h: 130px)
                                PICKER(w: 132px, h: 28px) {
                                    button(key: "picker", a11y_label: "Choose region", w: 132px, h: 28px) as part trigger
                                    col(key: "popup", w: 132px, h: 144px) as part content {
                                        QUERY()
                                        text("Tokyo", key: "tokyo", item_key: "tokyo", h: 28px, hit: .opaque) as part option
                                        text("Seoul", item_key: "seoul", h: 28px, hit: .opaque) as part option
                                        text("Beijing", item_key: "beijing", h: 28px, hit: .opaque) as part option
                                    }
                                }
                                frame(h: 260px)
                            }
                        }
                    }
                }
            }
        }
    }
}
"#;

fn scroll(ui: &mut FretTester, dy: f32) {
    let bounds = ui.tree.visual_bounds(node(ui, "scroll")).unwrap();
    // Keep the wheel over the viewport outside both placements of the popup.
    let point = [
        bounds.x + bounds.width - 12.0,
        bounds.y + bounds.height / 2.0,
    ];
    let response = ui
        .dispatch(PointerPhase::Wheel([0.0, dy], Modifiers::default()).at(PointerId::Mouse, point));
    assert!(
        response.consumed,
        "the inner viewport must handle wheel input"
    );
    frame(ui);
}

fn nested_picker(outer: &str, picker: &str) -> FretTester {
    let source = NESTED
        .replace(
            "OUTER_PROPS",
            if outer == "drawer" {
                "side: .bottom"
            } else {
                ""
            },
        )
        .replace("OUTER", outer)
        .replace("PICKER", picker)
        .replace(
            "QUERY()",
            if picker == "combobox" {
                "text_input(key: \"query\", h: 26px, a11y_label: \"Filter regions\") as part input"
            } else {
                ""
            },
        );
    let mut ui = mount(&source);
    click(&mut ui, "opener");
    assert!(ui.tree.layers().contains(node(&ui, "panel")));
    scroll(&mut ui, 10.0);
    assert_eq!(ui.tree.scroll_offset(node(&ui, "scroll"))[1], 10.0);
    click(&mut ui, "picker");
    assert!(ui.tree.layers().contains(node(&ui, "popup")));
    if picker == "combobox" {
        assert_eq!(ui.tree.focused(), Some(node(&ui, "query")));
    }
    ui
}

fn escape_picker_then_parent(mut ui: FretTester) {
    let popup = node(&ui, "popup");
    let panel = node(&ui, "panel");
    press(&mut ui, KeyCode::Escape);
    assert!(!ui.tree.layers().contains(popup));
    assert!(ui.tree.layers().contains(panel));
    assert_eq!(ui.tree.focused(), Some(node(&ui, "picker")));
    assert_no_captures(&ui.tree);

    press(&mut ui, KeyCode::Escape);
    assert_eq!(ui.tree.surface_layers(ui.root()).count(), 0);
    assert_eq!(ui.tree.focused(), Some(node(&ui, "opener")));
    assert_no_captures(&ui.tree);
    assert_retained_topology(&ui.tree);
}

#[test]
fn escape_unwinds_select_before_its_scrolled_dialog() {
    escape_picker_then_parent(nested_picker("dialog", "select"));
}

#[test]
fn escape_unwinds_combobox_before_its_scrolled_drawer() {
    escape_picker_then_parent(nested_picker("drawer", "combobox"));
}

fn assert_picker_moves_with_scroll(ui: &mut FretTester) {
    let [trigger, popup, viewport, option] =
        ["picker", "popup", "scroll", "tokyo"].map(|name| node(ui, name));
    let before = ui.tree.layer_placement(popup).unwrap();
    let opening = ui.tree.layer_open_generation(popup).unwrap();
    let trigger_before = ui.tree.visual_bounds(trigger).unwrap();
    let old_point = center(&ui.tree, option);
    assert_eq!(before.target, PlacementTarget::Anchor(trigger));
    assert_eq!(before.side, PlacementSide::Above);
    assert!(before.bounds.y + before.bounds.height <= trigger_before.y);
    assert_eq!(ui.tree.hit_test(ui.root(), old_point), Some(option));

    scroll(ui, 95.0);
    assert_eq!(ui.tree.scroll_offset(viewport)[1], 105.0);
    let trigger_after = ui.tree.visual_bounds(trigger).unwrap();
    let after = ui
        .tree
        .layer_placement(popup)
        .expect("popup remains open while scrolling");
    assert_eq!(ui.tree.layer_open_generation(popup), Some(opening));
    assert_eq!(after.target, PlacementTarget::Anchor(trigger));
    assert_eq!(after.side, PlacementSide::Below);
    assert_eq!(trigger_before.y - trigger_after.y, 95.0);
    assert!(after.bounds.y >= trigger_after.y + trigger_after.height);
    assert_eq!(ui.tree.visual_bounds(popup), Some(after.bounds));
    assert_ne!(ui.tree.hit_test(ui.root(), old_point), Some(option));
    assert_eq!(
        ui.tree.hit_test(ui.root(), center(&ui.tree, option)),
        Some(option)
    );
    assert_no_captures(&ui.tree);
}

#[test]
fn scrolling_a_dialog_repositions_select_before_an_inside_outside_press() {
    let mut ui = nested_picker("dialog", "select");
    assert_picker_moves_with_scroll(&mut ui);
    // This button is outside the popup and would close the Dialog if the press leaked.
    click(&mut ui, "close");
    assert!(!ui.tree.layers().contains(node(&ui, "popup")));
    assert!(ui.tree.layers().contains(node(&ui, "panel")));
    assert_no_captures(&ui.tree);
    click(&mut ui, "close");
    assert!(!ui.tree.layers().contains(node(&ui, "panel")));
    assert_eq!(ui.tree.focused(), Some(node(&ui, "opener")));
}

#[test]
fn scrolling_a_drawer_flips_its_open_combobox() {
    let mut ui = nested_picker("drawer", "combobox");
    assert_picker_moves_with_scroll(&mut ui);
    click(&mut ui, "close");
    assert!(!ui.tree.layers().contains(node(&ui, "popup")));
    assert!(ui.tree.layers().contains(node(&ui, "panel")));
    assert_no_captures(&ui.tree);
}

const ROW_MENU: &str = r#"@fret(1)

action rename() = "row.rename"

export component Main() {
    col(w: 480px, h: 320px, pad: 12px) {
        button(key: "page", a11y_label: "Projects", w: 96px, h: 24px)
        context_menu(key: "menu", w: 216px, h: 40px) {
            COLLECTION
            col &menu_panel(key: "menu-panel", w: 112px, h: 28px) as part content {
                menu_item(key: "rename", w: 112px, h: 28px, hit: .opaque, a11y_label: "Rename") as part entry {
                    on select => emit rename()
                }
            }
        }
    }
}

export component Row() {
    state row_key: String = ""
    state label: String = ""
    frame(w: 216px, h: 20px) as part item {
        text(label, hit: .none)
    }
}
"#;

const TREE: &str = r#"
tree_view(key: "rows", row_template: "Row", row_overscan: 0, row_height: 20, w: 216px, h: 40px) {
    scroll_view(key: "tree-viewport", w: 216px, h: 40px, axis: .y) {
        host_slot(key: "tree-content") as part content
    }
}
"#;

const TABLE: &str = r#"data_table(key: "rows", w: 216px, h: 40px, row_height: 20px)"#;
const ROWS: [&str; 8] = [
    "alpha", "beta", "gamma", "delta", "epsilon", "zeta", "eta", "theta",
];

#[derive(Clone, Copy)]
enum Collection {
    Tree,
    Table,
}

impl Collection {
    fn definition(self) -> &'static str {
        match self {
            Self::Tree => TREE,
            Self::Table => TABLE,
        }
    }

    fn source(self) -> String {
        ROW_MENU.replace("COLLECTION", self.definition())
    }

    fn set_rows(self, ui: &mut FretTester, tables: &mut Tables, root: NodeId, names: &[&str]) {
        match self {
            Self::Tree => {
                let id = ui.base.control(root).unwrap();
                ui.base
                    .set_tree_view_rows(
                        &mut ui.tree,
                        &mut ui.store,
                        id,
                        names.iter().map(|&name| TreeRow::new(name, name)),
                    )
                    .unwrap();
            }
            Self::Table => {
                let table = tables.get_mut(root).unwrap();
                table
                    .table
                    .set_rows(names.iter().map(|&name| Row::new(name)).collect())
                    .unwrap();
            }
        }
    }

    fn realize_rows(self, ui: &mut FretTester, tables: &mut Tables, root: NodeId, y: f32) {
        match self {
            Self::Tree => {
                let viewport = node(ui, "tree-viewport");
                if ui.tree.scroll_offset(viewport)[1] != y {
                    assert!(ui.tree.set_scroll_offset(viewport, [0.0, y]));
                }
                assert_eq!(
                    ui.tree.scroll_offset(viewport)[1],
                    y,
                    "requested tree scroll"
                );
                let id = ui.base.control(root).unwrap();
                ui.base
                    .refresh_tree_view(&mut ui.tree, &mut ui.store, id)
                    .unwrap();
            }
            Self::Table => {
                let table = tables.get_mut(root).unwrap();
                let window = table.window_at(
                    &ui.tree,
                    WindowRequest {
                        viewport: [216.0, 40.0],
                        scroll: [0.0, f64::from(y)],
                        ..Default::default()
                    },
                );
                table
                    .reconcile_nodes(&mut ui.tree, &window, |_, _| {})
                    .unwrap();
            }
        }
    }

    fn row(self, ui: &FretTester, tables: &Tables, root: NodeId, name: &str) -> Option<NodeId> {
        match self {
            Self::Tree => ui
                .base
                .tree_view(ui.base.control(root).unwrap())
                .unwrap()
                .row_node(name),
            Self::Table => tables
                .get(root)
                .unwrap()
                .row_node(&TableRowKey::Data(name.into())),
        }
    }
}

#[derive(Clone, Copy)]
enum Mutation {
    Recycle,
    Delete,
    Reload,
}

fn row_menu_retires_on_mutation(collection: Collection, mutation: Mutation) {
    let source = collection.source();
    let mut ui = FretTester::mount_with_options(
        parse_blueprint(&source).unwrap(),
        "Main",
        SIZE,
        &[CONTROL_TAGS, &[DATA_TABLE_TAG]].concat(),
        DataStore::new(),
        MountOptions {
            track_changes: true,
            ..Default::default()
        },
    )
    .unwrap();
    let mut tables = Tables::default();
    let mut sync_tables = |tree: &mut UiTree, store: &DataStore, mount: &_, delta: &_| {
        tables.apply_delta(tree, store, Some(mount), delta, |_, _| {});
    };
    ui.pump_with_mount_deltas(Duration::ZERO, &mut sync_tables)
        .unwrap();
    let rows_root = node(&ui, "rows");
    if let Collection::Table = collection {
        tables
            .get_mut(rows_root)
            .unwrap()
            .table
            .set_columns(vec![ColumnDef::new("name", 96.0)])
            .unwrap();
    }
    collection.set_rows(&mut ui, &mut tables, rows_root, &ROWS);
    collection.realize_rows(&mut ui, &mut tables, rows_root, 0.0);
    frame(&mut ui);

    let row = collection.row(&ui, &tables, rows_root, ROWS[0]).unwrap();
    let old_row = ui.tree.occupant_id(row).unwrap();
    assert!(collection.row(&ui, &tables, rows_root, ROWS[7]).is_none());
    let point = center(&ui.tree, row);
    let [down, up] = [
        PointerPhase::Down(PointerButton::Secondary),
        PointerPhase::Up(PointerButton::Secondary),
    ];
    ui.dispatch(down.at(PointerId::Mouse, point));
    ui.dispatch(up.at(PointerId::Mouse, point));
    frame(&mut ui);
    let panel = node(&ui, "menu-panel");
    let entry = node(&ui, "rename");
    let layer = ui
        .tree
        .surface_layers(ui.root())
        .find(|layer| layer.root == panel)
        .expect("context menu opened from the visible row");
    assert_eq!(layer.anchor, Some(row));
    assert_eq!(ui.tree.focused(), Some(entry));
    assert_no_captures(&ui.tree);

    let entry_point = center(&ui.tree, entry);
    ui.dispatch(PointerPhase::Down(PointerButton::Primary).at(PointerId::Mouse, entry_point));
    assert_eq!(
        ui.tree
            .pointer_capture(PointerId::Mouse)
            .map(|capture| capture.target),
        Some(entry)
    );

    match mutation {
        Mutation::Recycle => {
            collection.realize_rows(&mut ui, &mut tables, rows_root, 80.0);
            assert!(collection.row(&ui, &tables, rows_root, ROWS[0]).is_none());
            assert!(
                [ROWS[4], ROWS[5]]
                    .into_iter()
                    .any(|name| collection.row(&ui, &tables, rows_root, name) == Some(row)),
                "the opening row's node must have been recycled"
            );
            assert_ne!(
                ui.tree.semantic_node(rows_root).unwrap().active_descendant,
                Some(row)
            );
        }
        Mutation::Delete => {
            collection.set_rows(&mut ui, &mut tables, rows_root, &ROWS[1..]);
            collection.realize_rows(&mut ui, &mut tables, rows_root, 0.0);
            assert!(collection.row(&ui, &tables, rows_root, ROWS[0]).is_none());
        }
        Mutation::Reload => {
            let replacement = source.replace(collection.definition(), "ReplacementRows()");
            let definition = collection
                .definition()
                .replace("key: \"rows\"", "key: \"replacement-rows\"");
            let replacement =
                format!("{replacement}\ncomponent ReplacementRows() {{ {definition} }}");
            ui.reload(parse_blueprint(&replacement).unwrap()).unwrap();
            ui.pump_with_mount_deltas(Duration::ZERO, |tree, store, mount, delta| {
                tables.apply_delta(tree, store, Some(mount), delta, |_, _| {});
            })
            .unwrap();
            assert_ne!(node(&ui, "replacement-rows"), rows_root);
            assert_eq!(node(&ui, "menu-panel"), panel);
        }
    }

    assert!(!old_row.is_live_in(&ui.tree));
    assert!(
        !ui.tree.layers().contains(panel),
        "menu kept a retired row as its opener"
    );
    assert_ne!(ui.tree.focused(), Some(entry));
    assert_ne!(
        ui.tree.focused(),
        Some(row),
        "focus followed a recycled node ID"
    );
    assert_no_captures(&ui.tree);
    frame(&mut ui);
    assert_eq!(
        ui.base
            .state(control(&ui, "menu"))
            .unwrap()
            .accepted_value(),
        &UiValue::Bool(false)
    );
    if let (Collection::Tree, Mutation::Recycle) = (collection, mutation) {
        // The surviving logical key is revealed again after the overlay retires.
        let restored = collection.row(&ui, &tables, rows_root, ROWS[0]).unwrap();
        assert_eq!(ui.tree.focused(), Some(rows_root));
        assert_eq!(
            ui.tree.semantic_node(rows_root).unwrap().active_descendant,
            Some(restored)
        );
        assert!(!old_row.is_live_in(&ui.tree));
    }
    ui.dispatch(PointerPhase::Up(PointerButton::Primary).at(PointerId::Mouse, entry_point));
    frame(&mut ui);
    assert!(action_payloads(&mut ui, "row.rename").is_empty());
    click(&mut ui, "page");
    assert_eq!(ui.tree.focused(), Some(node(&ui, "page")));
    assert_no_captures(&ui.tree);
    assert_retained_topology(&ui.tree);
}

#[test]
fn tree_row_context_menu_retires_on_recycle() {
    row_menu_retires_on_mutation(Collection::Tree, Mutation::Recycle);
}

#[test]
fn tree_row_context_menu_retires_on_delete() {
    row_menu_retires_on_mutation(Collection::Tree, Mutation::Delete);
}

#[test]
fn tree_row_context_menu_retires_on_reload() {
    row_menu_retires_on_mutation(Collection::Tree, Mutation::Reload);
}

#[test]
fn table_row_context_menu_retires_on_recycle() {
    row_menu_retires_on_mutation(Collection::Table, Mutation::Recycle);
}

#[test]
fn table_row_context_menu_retires_on_delete() {
    row_menu_retires_on_mutation(Collection::Table, Mutation::Delete);
}

#[test]
fn table_row_context_menu_retires_on_reload() {
    row_menu_retires_on_mutation(Collection::Table, Mutation::Reload);
}

const FEEDBACK: &str = r#"@fret(1)

export component Main() {
    col(w: 480px, h: 320px, gap: 12px, pad: 12px) {
        OVERLAY(key: "overlay", dismiss_on_backdrop: false) {
            button(key: "open", a11y_label: "Review", w: 94px, h: 32px) as part trigger
            col(key: "panel", w: 160px, h: 96px, a11y_label: "Review changes") as part content {
                button(key: "cancel", a11y_label: "Cancel", w: 82px, h: 28px, autofocus: true) as part close
                button(key: "review", a11y_label: "Review", w: 82px, h: 28px)
            }
        }
        toast_viewport(key: "deck", w: 145px, h: 38px, offset_x: 12px, offset_y: 16px, anchor: .bottom_start) {
            frame(key: "toast", w: 145px, h: 38px) as part item {
                button(key: "toast-dismiss", w: 60px, h: 30px, a11y_label: "Dismiss notification") as part dismiss
            }
        }
    }
}
"#;

fn feedback(tag: &str) -> (FretTester, ControlId) {
    let source = if tag == "popover" {
        FEEDBACK.replace(
            "OVERLAY(key: \"overlay\", dismiss_on_backdrop: false)",
            "popover(key: \"overlay\", dismiss_on_backdrop: false, dismiss_on_blur: false)",
        )
    } else {
        FEEDBACK.replace("OVERLAY", tag)
    };
    let mut ui = mount(&source);
    let deck = control(&ui, "deck");
    ui.base
        .push_toast(
            &mut ui.tree,
            deck,
            Toast::new("Saved", Some(Duration::from_secs(1))),
        )
        .unwrap();
    ui.pump(Duration::from_millis(100)).unwrap();
    assert_eq!(
        toast_timer(&ui, deck),
        ToastTimer::Running(Duration::from_millis(900))
    );
    click(&mut ui, "open");
    assert!(ui.tree.layers().contains(node(&ui, "panel")));
    (ui, deck)
}

fn toast_timer(ui: &FretTester, deck: ControlId) -> ToastTimer {
    let mut toasts = ui.base.toast_presentations(deck);
    let toast = toasts.next().expect("one live toast");
    assert!(toasts.next().is_none());
    toast.timer
}

fn assert_wake(ui: &FretTester, demand: WakeDemand) {
    let now = u64::try_from(ui.elapsed().as_nanos()).unwrap();
    assert_eq!(ui.tree.surface_wake_demand(ui.root(), now).demand, demand);
}

fn modal_and_toast(tag: &str) {
    let (mut ui, deck) = feedback(tag);
    let [panel, cancel, review, toast_dismiss] =
        ["panel", "cancel", "review", "toast-dismiss"].map(|name| node(&ui, name));
    let root = ui.root();
    assert_eq!(
        ui.tree.surface_layers(root).next().unwrap().kind,
        LayerKind::Modal
    );
    assert_eq!(ui.tree.focused(), Some(cancel));
    assert!(!ui.tree.modal_allows(root, toast_dismiss));
    assert!(!ui.tree.set_focus_in(root, toast_dismiss));
    for expected in [review, cancel, review] {
        press(&mut ui, KeyCode::Tab);
        assert_eq!(ui.tree.focused(), Some(expected));
    }
    key(
        &mut ui,
        KeyCode::Tab,
        Modifiers {
            shift: true,
            ..Default::default()
        },
    );
    assert_eq!(ui.tree.focused(), Some(cancel));

    let dismiss_point = center(&ui.tree, toast_dismiss);
    ui.dispatch(PointerPhase::Move([0.0; 2]).at(PointerId::Mouse, dismiss_point));
    for phase in [
        PointerPhase::Down(PointerButton::Primary),
        PointerPhase::Up(PointerButton::Primary),
    ] {
        ui.dispatch(phase.at(PointerId::Mouse, dismiss_point));
    }
    ui.pump(Duration::from_millis(100)).unwrap();
    assert!(ui.tree.layers().contains(panel));
    assert_eq!(
        toast_timer(&ui, deck),
        ToastTimer::Running(Duration::from_millis(800))
    );
    assert_wake(
        &ui,
        WakeDemand::OneShotDeadline {
            deadline_ns: 1_000_000_000,
        },
    );
    assert_no_captures(&ui.tree);

    // The presentation loses window focus while the modal still owns its focus scope.
    ui.dispatch(InputEvent::WindowFocus(false));
    ui.pump(Duration::from_secs(2)).unwrap();
    assert!(ui.tree.layers().contains(panel));
    assert_eq!(
        toast_timer(&ui, deck),
        ToastTimer::Suspended(Duration::from_millis(800))
    );
    assert_wake(&ui, WakeDemand::Parked);

    ui.dispatch(InputEvent::PointerLeave {
        id: PointerId::Mouse,
    });
    ui.dispatch(InputEvent::WindowFocus(true));
    press(&mut ui, KeyCode::Escape);
    assert!(!ui.tree.layers().contains(panel));
    assert_eq!(ui.tree.focused(), Some(node(&ui, "open")));
    assert!(ui.tree.modal_allows(root, toast_dismiss));
    assert_eq!(
        toast_timer(&ui, deck),
        ToastTimer::Running(Duration::from_millis(800))
    );
    assert_wake(
        &ui,
        WakeDemand::OneShotDeadline {
            deadline_ns: 3_000_000_000,
        },
    );
    ui.pump(Duration::from_millis(799)).unwrap();
    assert_eq!(
        toast_timer(&ui, deck),
        ToastTimer::Running(Duration::from_millis(1))
    );
    ui.pump(Duration::from_millis(1)).unwrap();
    assert_eq!(ui.base.toast_presentations(deck).count(), 0);
    assert_wake(&ui, WakeDemand::Parked);
    assert_no_captures(&ui.tree);
}

#[test]
fn dialog_traps_focus_while_toast_clock_suspends_and_recovers() {
    modal_and_toast("dialog");
}

#[test]
fn sheet_traps_focus_while_toast_clock_suspends_and_recovers() {
    modal_and_toast("sheet");
}

#[test]
fn nonmodal_popover_allows_toast_hover_to_pause_the_countdown() {
    let (mut ui, deck) = feedback("popover");
    let panel = node(&ui, "panel");
    let toast = node(&ui, "toast");
    let point = center(&ui.tree, toast);
    assert_eq!(
        ui.tree.surface_layers(ui.root()).next().unwrap().kind,
        LayerKind::Popover
    );
    assert!(ui.tree.modal_allows(ui.root(), toast));
    assert!(ui.tree.set_focus_in(ui.root(), node(&ui, "toast-dismiss")));
    assert!(ui.tree.set_focus_in(ui.root(), node(&ui, "open")));
    ui.dispatch(PointerPhase::Move([0.0; 2]).at(PointerId::Mouse, point));
    ui.pump(Duration::from_secs(2)).unwrap();
    assert!(ui.tree.layers().contains(panel));
    assert_eq!(
        toast_timer(&ui, deck),
        ToastTimer::Paused(Duration::from_millis(900))
    );
    assert_wake(&ui, WakeDemand::Parked);
    ui.dispatch(InputEvent::PointerLeave {
        id: PointerId::Mouse,
    });
    press(&mut ui, KeyCode::Escape);
    assert!(!ui.tree.layers().contains(panel));
    assert_eq!(
        toast_timer(&ui, deck),
        ToastTimer::Running(Duration::from_millis(900))
    );
    ui.pump(Duration::from_millis(900)).unwrap();
    assert_eq!(ui.base.toast_presentations(deck).count(), 0);
    assert_wake(&ui, WakeDemand::Parked);
    assert_no_captures(&ui.tree);
}

const TABBED_FORM: &str = r#"@fret(1)

action save(title: String, amount: Number) = "project.save"

action other(String) = "other.save"

export component Main() {
    state active: String? = "a"
    state title: String = "Published"
    state budget: Number = 20.0
    state note: String = "Independent"
    tabs(key: "tabs", value <=> active, keep_lifecycle: "keep", indicator_duration: 0, w: 320px) {
        col(w: 100%) {
            row() as part strip {
                frame(key: "a-tab", item_key: "a", a11y_label: "Project", w: 100px, h: 32px, hit: .opaque) as part tab
                frame(key: "b-tab", item_key: "b", a11y_label: "Notes", w: 100px, h: 32px, hit: .opaque) as part tab
            }
            col(key: "a-panel", item_key: "a") as part panel {
                form(key: "a-form") {
                    on submit => emit save(title: title, amount: budget)
                    col() {
                        field(key: "title-field", value <=> title using .enter, required: true) {
                            col() {
                                text_input(key: "title", w: 190px, h: 30px, a11y_label: "Title") as part input
                                text("", key: "title-error", h: 20px, role: .alert) as part error
                            }
                        }
                        field(key: "budget-field") {
                            col() as part input {
                                drag_number(key: "budget", value <=> budget, precision: 2, drag_speed: 1) {
                                    row() {
                                        frame(key: "scrub", w: 44px, h: 28px, hit: .opaque, a11y_label: "Scrub budget") as part handle
                                        text_input(key: "amount", w: 120px, h: 28px, a11y_label: "Budget") as part input
                                    }
                                }
                            }
                        }
                        frame(key: "save", w: 120px, h: 28px, hit: .opaque, a11y_label: "Save project") as part trigger
                    }
                }
            }
            col(key: "b-panel", item_key: "b") as part panel {
                form(key: "b-form") {
                    on submit => emit other(note)
                    col() {
                        field(key: "note-field", value <=> note using .enter, required: true) {
                            text_input(key: "note", w: 190px, h: 30px, a11y_label: "Note") as part input
                        }
                        frame(key: "save-note", w: 120px, h: 28px, hit: .opaque, a11y_label: "Save note") as part trigger
                    }
                }
            }
        }
    }
}
"#;

fn type_replacement(ui: &mut FretTester, key: &str, value: &str) {
    let editor = node(ui, key);
    assert!(ui.tree.set_focus_in(ui.root(), editor));
    let end = ui
        .tree
        .text_edit(editor)
        .unwrap()
        .draft()
        .encode_utf16()
        .count();
    assert!(ui.tree.set_text_selection_utf16(editor, [0, end]));
    assert!(ui.dispatch(InputEvent::TextCommit(value.into())).consumed);
    frame(ui);
}

fn set_local(ui: &mut FretTester, name: &str, value: impl Into<UiValue>) {
    let mount = ui.mounted().unwrap();
    let path = mount.local_path(mount.root_instance(), name).unwrap();
    assert!(ui.store.set(path, value.into()));
    frame(ui);
}

#[test]
fn tabbed_forms_isolate_unsubmitted_values_and_validation_through_reload() {
    let mut ui = mount(TABBED_FORM);
    let title = control(&ui, "title-field");
    let budget = control(&ui, "budget");
    type_replacement(&mut ui, "title", "Unsaved project");
    assert_eq!(
        ui.base
            .state(title)
            .unwrap()
            .draft_value()
            .and_then(UiValue::as_str),
        Some("Unsaved project")
    );
    assert_eq!(
        ui.base.state(title).unwrap().accepted_value().as_str(),
        Some("Published")
    );
    press(&mut ui, KeyCode::Enter);
    assert_eq!(
        ui.base.state(title).unwrap().accepted_value().as_str(),
        Some("Unsaved project")
    );
    assert!(action_payloads(&mut ui, "project.save").is_empty());
    let check = ui.base.begin_field_validation(&mut ui.tree, title).unwrap();
    let rejection = WriteRejection {
        code: "duplicate".into(),
        message: "Project already exists".into(),
    };
    assert!(
        ui.base
            .resolve_field_validation(&mut ui.tree, check, Err(rejection.clone()))
    );

    type_replacement(&mut ui, "amount", "1e-");
    press(&mut ui, KeyCode::Enter);
    assert_eq!(ui.base.state(budget).unwrap().draft_text(), Some("1e-"));
    assert!(ui.base.state(budget).unwrap().issue().is_some());
    click(&mut ui, "save");
    assert!(action_payloads(&mut ui, "project.save").is_empty());

    click(&mut ui, "b-tab");
    let panel_a = node(&ui, "a-panel");
    assert!(!ui.tree.is_available(panel_a));
    assert_eq!(ui.tree.focused(), Some(node(&ui, "b-tab")));
    assert_no_captures(&ui.tree);
    assert!(
        !ui.tree
            .semantic_flags(node(&ui, "note"))
            .contains(SemanticsFlags::INVALID)
    );
    click(&mut ui, "save-note");
    assert_eq!(
        action_payloads(&mut ui, "other.save"),
        [Some("Independent".into())]
    );

    let reloaded = TABBED_FORM.replace("w: 320px", "w: 352px");
    ui.reload(parse_blueprint(&reloaded).unwrap()).unwrap();
    frame(&mut ui);
    assert_eq!(node(&ui, "a-panel"), panel_a);
    assert!(!ui.tree.is_available(panel_a));
    click(&mut ui, "a-tab");
    assert!(ui.tree.is_available(panel_a));
    assert_eq!(
        ui.base.state(title).unwrap().accepted_value().as_str(),
        Some("Unsaved project")
    );
    assert_eq!(
        ui.base.field_validation_state(title),
        Some(&FieldValidationState::Invalid(rejection))
    );
    assert_eq!(
        ui.base.state(budget).unwrap().accepted_value(),
        &UiValue::F64(20.0)
    );
    assert!(ui.base.state(budget).unwrap().draft_phase().is_none());
    click(&mut ui, "save");
    assert!(action_payloads(&mut ui, "project.save").is_empty());
    assert_no_captures(&ui.tree);

    type_replacement(&mut ui, "title", "New project");
    press(&mut ui, KeyCode::Enter);
    type_replacement(&mut ui, "amount", "24.5");
    press(&mut ui, KeyCode::Enter);
    click(&mut ui, "save");
    let saved = action_payloads(&mut ui, "project.save");
    let [Some(UiValue::Object(fields))] = saved.as_slice() else {
        panic!("expected one valid form submission, got {saved:?}");
    };
    assert_eq!(
        fields.get("title").and_then(UiValue::as_str),
        Some("New project")
    );
    assert_eq!(fields.get("amount"), Some(&UiValue::F64(24.5)));
    assert_no_captures(&ui.tree);
    assert_retained_topology(&ui.tree);
}

#[test]
fn switching_form_tabs_cancels_an_unconfirmed_text_edit() {
    let mut ui = mount(TABBED_FORM);
    let field = control(&ui, "title-field");
    let editor = node(&ui, "title");
    type_replacement(&mut ui, "title", "Unconfirmed project");
    assert_eq!(
        ui.base
            .state(field)
            .unwrap()
            .draft_value()
            .and_then(UiValue::as_str),
        Some("Unconfirmed project")
    );

    click(&mut ui, "b-tab");
    assert!(!ui.tree.is_available(editor));
    assert!(!ui.tree.is_text_editing(editor));
    assert!(ui.base.state(field).unwrap().draft_phase().is_none());
    click(&mut ui, "save-note");
    assert_eq!(
        action_payloads(&mut ui, "other.save"),
        [Some("Independent".into())]
    );
    assert!(action_payloads(&mut ui, "project.save").is_empty());

    click(&mut ui, "a-tab");
    assert_eq!(node(&ui, "title"), editor);
    assert!(ui.tree.set_focus_in(ui.root(), editor));
    assert_eq!(ui.tree.text_edit(editor).unwrap().draft(), "Published");
    assert_eq!(
        ui.base.state(field).unwrap().accepted_value().as_str(),
        Some("Published")
    );
    assert_no_captures(&ui.tree);
}

#[test]
fn hiding_a_form_tab_revokes_its_live_scrub_before_pointer_release() {
    let mut ui = mount(TABBED_FORM);
    let handle = node(&ui, "scrub");
    let budget = control(&ui, "budget");
    let point = center(&ui.tree, handle);
    let end = [point[0] + 24.0, point[1]];
    ui.dispatch(PointerPhase::Down(PointerButton::Primary).at(PointerId::Mouse, point));
    ui.dispatch(PointerPhase::Move([24.0, 0.0]).at(PointerId::Mouse, end));
    assert_eq!(
        ui.tree
            .pointer_capture(PointerId::Mouse)
            .map(|capture| capture.target),
        Some(handle)
    );
    assert!(
        ui.base
            .state(budget)
            .unwrap()
            .draft_value()
            .and_then(UiValue::as_f64)
            .is_some_and(|value| value > 20.0)
    );
    assert!(ui.base.state(budget).unwrap().draft_phase().is_some());

    // Publish a host-driven tab switch while the physical button is down.
    set_local(&mut ui, "active", "b");
    assert!(!ui.tree.is_available(handle));
    assert_ne!(ui.tree.focused(), Some(handle));
    assert_no_captures(&ui.tree);
    ui.dispatch(PointerPhase::Up(PointerButton::Primary).at(PointerId::Mouse, end));
    click(&mut ui, "a-tab");
    assert!(ui.tree.is_available(handle));
    assert_eq!(
        ui.base.state(budget).unwrap().accepted_value(),
        &UiValue::F64(20.0)
    );
    assert!(ui.base.state(budget).unwrap().draft_phase().is_none());
    assert!(action_payloads(&mut ui, "project.save").is_empty());
    assert_no_captures(&ui.tree);
}

const DOCK_MAIN: SurfaceId = SurfaceId::new(1);
const PROJECTS: ItemId = ItemId::new(1);
const INSPECTOR: ItemId = ItemId::new(2);
const DOCK_PANES: &str = r#"@fret(1)

action recovered() = "dock.recovered"

export component Projects() {
    col() {
        button(key: "projects", a11y_label: "Projects", w: 112px, h: 32px) {
            on click => emit recovered()
        }
    }
}

export component Inspector() {
    state gain: Number = 20.0
    col(gap: 8px) {
        drag_number(key: "gain", value <=> gain, drag_speed: 1) {
            row() {
                frame(key: "gain-handle", w: 120px, h: 32px, hit: .opaque, a11y_label: "Gain") as part handle
                text_input(key: "gain-editor", w: 100px, h: 24px, a11y_label: "Gain") as part input
            }
        }
        toast_viewport(key: "notice", w: 130px, h: 28px) {
            frame(w: 130px, h: 28px) as part item
        }
    }
}
"#;

#[derive(Default)]
struct DockUi {
    tree: UiTree,
    store: DataStore,
    base: BaseRuntime,
    text: TextLayoutCache,
}

impl DockUi {
    fn mount(&mut self, template: &str) -> MountedBlueprint {
        self.base
            .mount(
                &mut self.tree,
                &mut self.store,
                parse_blueprint(DOCK_PANES).unwrap(),
                template,
                MountOptions::default(),
            )
            .unwrap()
    }

    fn present(&mut self, mount: &mut MountedBlueprint, pane: PanePlacement, epoch: u64) {
        let target = UiSurface::ScreenOverlay {
            width: pane.layout_bounds.width,
            height: pane.layout_bounds.height,
            scale_factor: 1.0,
        };
        let input = pane.frame_input(mount.root(), target, 0.0, epoch);
        UiSurfaceRuntime::new(
            SurfaceFrame {
                tree: &mut self.tree,
                store: &mut self.store,
                text: &mut self.text,
                paint_cache: &mut PaintCache::default(),
                draw_list: &mut Default::default(),
            },
            &mut self.base,
        )
        .with_clock(FrameClockSample {
            frame_epoch: epoch,
            dt_seconds: 0.0,
            monotonic_ns: 0,
        })
        .step(input, [mount])
        .unwrap();
    }

    fn dispatch(&mut self, root: NodeId, event: InputEvent) {
        self.base.dispatch(
            &mut self.tree,
            &mut self.store,
            root,
            event,
            Default::default(),
        );
    }
}

fn solve_dock(dock: &Dockspace, surface: SurfaceId) -> SolvedSurface {
    let mut text = TextLayoutCache::new();
    let mut titles = TabTextNodes::new();
    let style = TextStyle::default();
    let style = style.resolve(Direction::Ltr, None, 13.0);
    let mut labels = TabLabelMeasurer::new(&mut text, &mut titles, style, 1.0);
    DockChromeState::new()
        .solve(
            dock,
            surface,
            LogicalRect::new(0.0, 0.0, 480.0, 320.0).unwrap(),
            LayoutDirection::Ltr,
            &DefaultMetrics,
            &mut labels,
        )
        .unwrap()
}

fn exercise_floating_pane(redock: bool) {
    let mut dock = Dockspace::from_layout(
        DockLayout::new([DockSurface::new(
            DOCK_MAIN,
            DockRoot::new(
                RootId::new(1),
                DockNode::split(
                    Axis::Horizontal,
                    [
                        (DockNode::pane(PROJECTS), 0.5),
                        (DockNode::pane(INSPECTOR), 0.5),
                    ],
                )
                .unwrap(),
            ),
        )])
        .unwrap(),
        DockPolicy {
            allow_multiview: true,
            ..Default::default()
        },
    )
    .unwrap();
    let mut ui = DockUi::default();
    ui.text.register_font_bytes(ttf_noto_sans::REGULAR);
    let mut projects = ui.mount("Projects");
    let mut inspector = ui.mount("Inspector");
    let (main_root, float_root) = (projects.root(), inspector.root());
    let main = solve_dock(&dock, DOCK_MAIN);
    ui.present(&mut projects, main.placement(PROJECTS).unwrap(), 1);
    ui.present(&mut inspector, main.placement(INSPECTOR).unwrap(), 1);
    let home = ui.tree.find_by_key(main_root, "projects").unwrap();
    let handle = ui.tree.find_by_key(float_root, "gain-handle").unwrap();
    let editor = ui.tree.find_by_key(float_root, "gain-editor").unwrap();
    let gain = ui
        .base
        .control(ui.tree.find_by_key(float_root, "gain").unwrap())
        .unwrap();
    let deck = ui
        .base
        .control(ui.tree.find_by_key(float_root, "notice").unwrap())
        .unwrap();
    assert!(ui.tree.set_focus_in(main_root, home));

    let bounds = PhysicalRect::new(600.0, 200.0, 480.0, 320.0).unwrap();
    let floating = dock
        .pop_out(native_pane(&dock, INSPECTOR).unwrap(), Some(bounds), None)
        .unwrap();
    assert_ne!(floating, DOCK_MAIN);
    assert!(dock.drain_effects().iter().any(
        |effect| matches!(effect, DockEffect::OpenSurface { surface, .. } if *surface == floating)
    ));
    assert!(solve_dock(&dock, DOCK_MAIN).placement(INSPECTOR).is_none());
    let pane = solve_dock(&dock, floating).placement(INSPECTOR).unwrap();
    assert_eq!(pane.surface, floating);
    ui.tree.suspend_input_for_window_transfer(float_root);
    ui.dispatch(main_root, InputEvent::WindowFocus(false));
    ui.dispatch(float_root, InputEvent::WindowFocus(true));
    ui.present(&mut inspector, pane, 2);
    assert!(ui.tree.set_focus_in(float_root, editor));
    assert_eq!(ui.tree.focused(), Some(editor));
    assert_eq!(ui.tree.focus_surface(SeatId::PRIMARY), Some(float_root));
    ui.base
        .push_toast(
            &mut ui.tree,
            deck,
            Toast::new("Floating", Some(Duration::from_secs(2))),
        )
        .unwrap();
    ui.present(&mut inspector, pane, 3);
    let toast_wake = ui
        .tree
        .wake_leases(float_root)
        .find(|entry| entry.lease.reason == WakeReason::Toast)
        .expect("floating toast owns a wake lease");
    assert_eq!(
        toast_wake.lease.demand,
        WakeDemand::OneShotDeadline {
            deadline_ns: 2_000_000_000
        }
    );
    assert_eq!(ui.tree.wake_leases(main_root).count(), 0);

    let handle_center = center(&ui.tree, handle);
    let point = pane
        .hit_point([
            handle_center[0] + pane.layout_bounds.x,
            handle_center[1] + pane.layout_bounds.y,
        ])
        .unwrap();
    ui.dispatch(
        float_root,
        PointerPhase::Down(PointerButton::Primary).at(PointerId::Mouse, point),
    );
    ui.dispatch(
        float_root,
        PointerPhase::Move([24.0, 0.0]).at(PointerId::Mouse, [point[0] + 24.0, point[1]]),
    );
    assert_eq!(
        ui.tree
            .pointer_capture(PointerId::Mouse)
            .map(|capture| capture.target),
        Some(handle)
    );
    assert!(
        ui.base
            .state(gain)
            .unwrap()
            .draft_value()
            .and_then(UiValue::as_f64)
            .is_some_and(|value| value > 20.0)
    );

    if redock {
        let target = dock.item_location(PROJECTS).unwrap().node;
        dock.dock_back(floating, target, DropZone::Right).unwrap();
    } else {
        assert!(matches!(
            dock.request_close(CloseScope::Surface(floating)).unwrap(),
            CloseOutcome::Closed { .. }
        ));
    }
    assert!(
        dock.drain_effects()
            .contains(&DockEffect::CloseSurface { surface: floating })
    );
    assert_eq!(dock.surfaces(), [DOCK_MAIN]);
    // Apply the floating window's CloseSurface effect before admitting another frame.
    ui.tree.suspend_input_for_window_transfer(float_root);
    assert_no_captures(&ui.tree);
    let main = solve_dock(&dock, DOCK_MAIN);
    let draft_on_return = if redock {
        let returned = main.placement(INSPECTOR).unwrap();
        assert_eq!(returned.surface, DOCK_MAIN);
        assert!(!ui.tree.window_has_focus(float_root));
        ui.present(&mut inspector, returned, 4);
        assert_eq!(
            ui.base.state(gain).unwrap().accepted_value(),
            &UiValue::F64(20.0)
        );
        assert_eq!(
            ui.base.toast_presentations(deck).next().unwrap().timer,
            ToastTimer::Suspended(Duration::from_secs(2))
        );
        ui.base.state(gain).unwrap().draft_phase()
    } else {
        ui.base.unmount(&mut ui.tree, &mut ui.store, &mut inspector);
        assert!(ui.tree.kind(float_root).is_none());
        assert!(ui.base.state(gain).is_none());
        assert_ne!(ui.tree.focus_surface(SeatId::PRIMARY), Some(float_root));
        assert!(dock.item_location(INSPECTOR).is_none());
        None
    };
    assert_eq!(ui.tree.wake_leases(float_root).count(), 0);
    ui.present(&mut projects, main.placement(PROJECTS).unwrap(), 4);
    ui.dispatch(main_root, InputEvent::WindowFocus(true));
    let home_point = center(&ui.tree, home);
    ui.dispatch(
        main_root,
        PointerPhase::Up(PointerButton::Primary).at(PointerId::Mouse, home_point),
    );
    assert!(
        !ui.store
            .publish_frame(&mut ui.tree, [])
            .unwrap()
            .into_actions()
            .any(|action| matches!(action, UiAction::Trigger { .. }))
    );
    for phase in [
        PointerPhase::Down(PointerButton::Primary),
        PointerPhase::Up(PointerButton::Primary),
    ] {
        ui.dispatch(main_root, phase.at(PointerId::Mouse, home_point));
    }
    let actions = ui
        .store
        .publish_frame(&mut ui.tree, [])
        .unwrap()
        .into_actions()
        .collect::<Vec<_>>();
    assert!(matches!(actions.as_slice(), [UiAction::Trigger { source, .. }] if *source == home));
    assert_eq!(ui.tree.focus_surface(SeatId::PRIMARY), Some(main_root));
    assert_eq!(ui.tree.focused(), Some(home));
    assert_eq!(ui.tree.wake_leases(main_root).count(), 0);
    assert_no_captures(&ui.tree);
    assert_retained_topology(&ui.tree);
    assert_eq!(
        draft_on_return, None,
        "a window transfer must retire the scrub before the first docked frame"
    );
}

#[test]
fn closing_floating_dock_pane_retires_its_scrub_focus_and_wake() {
    exercise_floating_pane(false);
}

#[test]
fn redocking_floating_pane_retires_window_bound_scrub_and_wake() {
    exercise_floating_pane(true);
}
