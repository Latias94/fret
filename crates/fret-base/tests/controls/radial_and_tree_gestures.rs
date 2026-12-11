use crate::fixture::find_by_key;

use fret_base::{BaseRuntime, ControlId, EditKey, RowKey, TreeRow, WriteOutcome, WriteRejection};
use fret_core::{
    ChangeSource, EditMode, EditPhase, InputEvent, KeyCode, KeyStroke, NavDirection, NodeId,
    PointerId, PseudoState, UiAction, UiTree,
    input::{GestureSpec, InputDeviceId, InputOrigin, PointerButton},
    layout::{LayoutPass, ViewportMetrics},
    semantics::{SemanticsActions, SemanticsFlags, SemanticsRole},
};
use fret_data::{DataStore, UiValue, patch::MountedBlueprint};

const MOUSE: PointerId = PointerId::Mouse;
const PRIMARY: PointerButton = PointerButton::Primary;

const RADIAL: &str = r#"
@fret(1)
extern choice: String?
export component Main() {
    radial_menu(key: "control", w: 200px, h: 200px, deadzone: 20, value <=> choice) {
        row(key: "east", item_key: "east", w: 24px, h: 24px) as export part item
        row(key: "south", item_key: "south", w: 24px, h: 24px, disabled: true) as export part item
        row(key: "west", item_key: "west", w: 24px, h: 24px) as export part item
        row(key: "north", item_key: "north", w: 24px, h: 24px) as export part item
    }
}
"#;

const OUTLINE: &str = r#"
@fret(1)
action toggled(key: KeyType, checked: Bool)
component ToggleTree() wraps headless::TreeView {
    event toggle(key: KeyType, checked: Bool)
    tree_view(key: "control", row_template: "Row", row_height: 24, row_overscan: 0, w: 200px, h: 144px) {
        scroll_view(w: 100%, h: 100%, axis: .y) {
            host_slot(key: "content") as export part content
        }
    }
}
export component Main() {
    ToggleTree {
        on toggle(key: row, checked: checked) => emit toggled(key: row, checked: checked)
    }
}
export component Row() {
    state row_key: String = ""
    state label: String = ""
    row(w: 200px, h: 24px) as export part item {
        row(key: "toggle", w: 28px, h: 24px, checked: (label == "Checked")) as export part toggle
        row(key: "expand", w: 28px, h: 24px) as export part trigger
        row(key: "body", w: 120px, h: 24px)
    }
}
"#;

struct Ui {
    tree: UiTree,
    store: DataStore,
    base: BaseRuntime,
    mount: MountedBlueprint,
}

impl Ui {
    fn mount(source: &str, store: DataStore) -> Self {
        let (base, tree, store, mount) = crate::common::mount(source, "Main", store);
        let mut ui = Self {
            tree,
            store,
            base,
            mount,
        };
        ui.layout();
        ui
    }

    fn radial(settings: &str) -> Self {
        let mut store = DataStore::new();
        let choice = store.path("choice");
        let _ = store.set(choice, UiValue::Null);
        Self::mount(&RADIAL.replace("deadzone: 20", settings), store)
    }

    fn outline(settings: &str, rows: impl IntoIterator<Item = TreeRow<RowKey>>) -> Self {
        let rows: Vec<_> = rows.into_iter().collect();
        let ty = match rows.first().map(|row| &row.key) {
            Some(RowKey::Int(_)) => "Int",
            _ => "String",
        };
        let source = OUTLINE
            .replace("KeyType", ty)
            .replace("row_overscan: 0", settings);
        let mut ui = Self::mount(&source, DataStore::new());
        ui.set_rows(rows);
        ui
    }

    fn set_rows(&mut self, rows: impl IntoIterator<Item = TreeRow<RowKey>>) {
        let control = self.control();
        self.base
            .set_tree_view_rows_by_key(&mut self.tree, &mut self.store, control, rows)
            .unwrap();
        self.layout();
    }

    fn control(&self) -> ControlId {
        self.base.control(self.control_node()).unwrap()
    }

    fn control_node(&self) -> NodeId {
        find_by_key(
            &self.tree,
            &self.store,
            &self.mount,
            self.mount.root(),
            "control",
        )
        .unwrap()
    }

    fn accepted(&self) -> &UiValue {
        self.base.state(self.control()).unwrap().accepted_value()
    }

    fn row_part(&self, key: &RowKey, part: &str) -> NodeId {
        let view = self.base.tree_view(self.control()).unwrap();
        let row = view.row_node_by_key(key).unwrap();
        let (_, mount) = view
            .row_slots()
            .find(|(_, mount)| mount.is_live_node(row))
            .unwrap();
        find_by_key(&self.tree, &self.store, mount, row, part).unwrap()
    }

    fn layout(&mut self) {
        self.tree
            .layout(LayoutPass::new(ViewportMetrics::new([240.0, 240.0])));
        self.base.sync_layout(&mut self.tree);
    }

    fn center(&self, node: NodeId) -> [f32; 2] {
        crate::common::center(&self.tree, node)
    }

    fn dispatch(&mut self, event: InputEvent) {
        self.base.dispatch(
            &mut self.tree,
            &mut self.store,
            self.mount.root(),
            event,
            Default::default(),
        );
    }

    fn dispatch_as_host(&mut self, event: InputEvent) {
        let root = self.mount.root();
        let origin = InputOrigin::Real;
        let before = self
            .base
            .capture_input_with_origin(&self.tree, &event, origin);
        if self
            .base
            .pre_dispatch(
                &mut self.tree,
                &mut self.store,
                root,
                &event,
                Default::default(),
                before,
            )
            .is_some()
        {
            return;
        }
        let mut response = self.base.dispatch_core_input(
            &mut self.tree,
            &self.store,
            root,
            event.clone().with_origin(origin),
            Default::default(),
        );
        self.base.route_host_input(
            &mut self.tree,
            &mut self.store,
            root,
            &event,
            before,
            &mut response,
        );
    }

    fn down(&mut self, point: [f32; 2]) {
        self.dispatch(InputEvent::PointerDown {
            id: MOUSE,
            button: PRIMARY,
            point,
        });
    }

    fn move_to(&mut self, point: [f32; 2]) {
        self.dispatch(InputEvent::PointerMove {
            id: MOUSE,
            point,
            delta: [0.0, 0.0],
        });
    }

    fn up(&mut self, point: [f32; 2]) {
        self.dispatch(InputEvent::PointerUp {
            id: MOUSE,
            button: PRIMARY,
            point,
        });
    }

    fn actions(&mut self) -> Vec<UiAction> {
        self.store
            .publish_frame(&mut self.tree, [])
            .unwrap()
            .into_actions()
            .collect::<Vec<_>>()
    }

    fn assert_radial_commit(&mut self, expected: &str) -> EditKey {
        let path = self.store.path("choice");
        let actions = self.actions();
        assert!(
            matches!(actions.as_slice(), [
            UiAction::SetPath { path: begin_path, tx: begin, phase: EditPhase::Begin, mode: EditMode::Absolute(UiValue::Null), .. },
            UiAction::SetPath { path: commit_path, tx: commit, phase: EditPhase::Commit, mode: EditMode::Absolute(UiValue::Str(value)), source_kind: ChangeSource::Mouse, .. },
        ] if *begin_path == path && *commit_path == path && begin == commit && value.as_ref() == expected),
            "{actions:?}"
        );
        assert_eq!(self.accepted(), &UiValue::Null);
        self.base.state(self.control()).unwrap().edit_key().unwrap()
    }

    fn toggle_intents(&mut self) -> Vec<(RowKey, bool)> {
        self.actions()
            .into_iter()
            .map(|action| {
                let UiAction::Trigger {
                    action: name,
                    payload: Some(UiValue::Object(request)),
                    source_kind: ChangeSource::Mouse,
                    ..
                } = action
                else {
                    panic!("unexpected action: {action:?}");
                };
                assert_eq!(self.store.action_interner().resolve(name), Some("toggled"));
                assert_eq!(request.len(), 2);
                (
                    RowKey::from_value(&request["key"]).unwrap(),
                    request["checked"].as_bool().unwrap(),
                )
            })
            .collect()
    }

    fn captured_by(&self, node: NodeId) {
        assert_eq!(
            self.tree
                .pointer_capture(MOUSE)
                .map(|capture| capture.target),
            Some(node)
        );
        let gesture = self
            .tree
            .pointer_gesture(self.mount.root(), MOUSE, PRIMARY)
            .unwrap();
        let winner = self
            .tree
            .gesture_arena()
            .winner_registration(gesture)
            .unwrap();
        assert_eq!(winner.owner.node, node);
        assert!(matches!(
            winner.spec,
            GestureSpec::FreeDrag { .. } | GestureSpec::AxisDrag { .. }
        ));
    }
}

fn cancellation_keys() -> [InputEvent; 2] {
    [
        InputEvent::KeyDown {
            stroke: KeyStroke {
                key: KeyCode::Escape,
                modifiers: Default::default(),
                physical_key: None,
            },
            repeat: false,
        },
        InputEvent::PointerCancel { id: MOUSE },
    ]
}

#[test]
fn radial_default_commits_on_release() {
    let mut ui = Ui::radial("deadzone: 20");
    let [x, y] = ui.center(ui.control_node());
    let east = [x + 60.0, y];
    ui.down([x, y]);
    ui.move_to(east);
    assert!(ui.actions().is_empty());
    ui.up(east);
    ui.assert_radial_commit("east");
}

#[test]
fn radial_arrows_step_through_diagonals_and_skip_disabled_sectors() {
    let sectors = ["e", "se", "s", "sw", "w", "nw", "n", "ne"];
    let items = sectors
        .iter()
        .enumerate()
        .map(|(index, key)| {
            let disabled = if index == 2 { "disabled: blocked" } else { "" };
            format!("frame(key: \"{key}\", item_key: \"{key}\", w: 24px, h: 24px, {disabled}) as export part item")
        })
        .collect::<Vec<_>>()
        .join("\n");
    let source = format!(
        r#"@fret(1)
        extern blocked: Bool
        extern choice: String?
        export component Main() {{
            radial_menu(key: "control", value <=> choice, w: 200px, h: 200px) {{
                {items}
            }}
        }}"#
    );
    for blocked in [false, true] {
        let mut store = DataStore::new();
        let blocked_path = store.path("blocked");
        assert!(store.set(blocked_path, blocked.into()));
        let choice = store.path("choice");
        let mut ui = Ui::mount(&source, store);
        let root = ui.mount.root();
        let dial = ui.control_node();
        assert!(ui.tree.set_focus_in(root, dial));
        let active = |ui: &Ui| ui.tree.semantic_node(dial).unwrap().active_descendant;
        let expected = sectors.into_iter().filter(|&key| !blocked || key != "s");
        for (key, direction) in expected.zip(
            [NavDirection::Right, NavDirection::Down]
                .into_iter()
                .cycle(),
        ) {
            ui.dispatch(crate::common::key_down(KeyCode::Arrow(direction)));
            assert_eq!(
                active(&ui),
                find_by_key(&ui.tree, &ui.store, &ui.mount, root, key),
                "sector {key}"
            );
            assert_eq!(ui.tree.focused(), Some(dial));
        }
        for (direction, key) in [
            (NavDirection::Right, "e"),
            (NavDirection::Up, "ne"),
            (NavDirection::Left, "n"),
        ] {
            ui.dispatch(crate::common::key_down(KeyCode::Arrow(direction)));
            assert_eq!(
                active(&ui),
                find_by_key(&ui.tree, &ui.store, &ui.mount, root, key)
            );
        }
        assert!(ui.actions().is_empty());
        ui.dispatch(crate::common::key_down(KeyCode::Escape));
        assert_eq!(active(&ui), None);
        assert!(ui.actions().is_empty());

        ui.dispatch(crate::common::key_down(KeyCode::Arrow(NavDirection::Left)));
        assert_eq!(
            active(&ui),
            find_by_key(&ui.tree, &ui.store, &ui.mount, root, "ne")
        );
        ui.dispatch(crate::common::key_down(KeyCode::Enter));
        assert_eq!(active(&ui), None);
        let actions = ui.actions();
        assert!(
            matches!(actions.as_slice(), [
            UiAction::SetPath { tx: begin, phase: EditPhase::Begin, .. },
            UiAction::SetPath { path, tx, phase: EditPhase::Commit, mode: EditMode::Absolute(UiValue::Str(value)), source_kind: ChangeSource::Keyboard, .. },
        ] if begin == tx && *path == choice && value.as_ref() == "ne"),
            "{actions:?}"
        );
    }
}

#[test]
fn radial_ignores_a_release_and_cancel_from_another_mouse() {
    let mut ui = Ui::radial("deadzone: 20");
    let radial = ui.control_node();
    let center = ui.center(radial);
    let east = [center[0] + 60.0, center[1]];
    let owner = InputDeviceId(1);
    let other = InputDeviceId(2);
    let root = ui.mount.root();
    let dispatch = |ui: &mut Ui, device, event| {
        ui.base.dispatch_for_pointer(
            &mut ui.tree,
            &mut ui.store,
            root,
            event,
            Default::default(),
            (Some(device), None),
        );
    };
    dispatch(
        &mut ui,
        owner,
        InputEvent::PointerDown {
            id: MOUSE,
            button: PRIMARY,
            point: center,
        },
    );
    assert_eq!(
        ui.tree
            .pointer_capture_for_device(owner, MOUSE)
            .unwrap()
            .target,
        radial
    );
    dispatch(
        &mut ui,
        other,
        InputEvent::PointerUp {
            id: MOUSE,
            button: PRIMARY,
            point: east,
        },
    );
    dispatch(&mut ui, other, InputEvent::PointerCancel { id: MOUSE });
    assert!(ui.actions().is_empty());
    assert!(ui.tree.pointer_capture_for_device(owner, MOUSE).is_some());
    dispatch(
        &mut ui,
        owner,
        InputEvent::PointerUp {
            id: MOUSE,
            button: PRIMARY,
            point: east,
        },
    );
    ui.assert_radial_commit("east");
}

#[test]
fn radial_drag_through_checks_radius_and_sector_then_finishes_once() {
    let mut ui = Ui::radial("deadzone: 20, drag_through: true, confirm_radius: 48");
    let root = ui.control_node();
    let [x, y] = ui.center(root);
    let east = find_by_key(&ui.tree, &ui.store, &ui.mount, root, "east").unwrap();

    ui.down([x, y]);
    ui.captured_by(root);
    ui.move_to([x + 18.0, y]);
    assert!(!ui.tree.pseudo_state(east).contains(PseudoState::SELECTED));
    ui.move_to([x + 48.0, y]);
    assert!(ui.tree.pseudo_state(east).contains(PseudoState::SELECTED));
    ui.move_to([x, y + 60.0]);
    assert!(ui.actions().is_empty());
    ui.captured_by(root);

    ui.move_to([x + 60.0, y]);
    let edit = ui.assert_radial_commit("east");
    assert!(ui.tree.pointer_capture(MOUSE).is_none());
    assert_eq!(ui.tree.semantic_node(root).unwrap().active_descendant, None);
    assert!(ui.base.acknowledge_write(
        &mut ui.tree,
        &mut ui.store,
        edit,
        WriteOutcome::Rejected(WriteRejection {
            code: "denied".into(),
            message: "Selection denied".into(),
        }),
    ));
    ui.move_to([x - 60.0, y]);
    ui.up([x - 60.0, y]);
    assert!(ui.actions().is_empty());
}

#[test]
fn radial_confirm_radius_stays_outside_the_deadzone() {
    for (settings, radius) in [
        ("deadzone: 32, drag_through: true, confirm_radius: 12", 32.0),
        ("deadzone: 20, drag_through: true", 48.0),
    ] {
        let mut ui = Ui::radial(settings);
        let [x, y] = ui.center(ui.control_node());
        ui.down([x, y]);
        ui.move_to([x + radius, y]);
        assert!(ui.actions().is_empty());
        ui.move_to([x + radius + 1.0, y]);
        let edit = ui.assert_radial_commit("east");
        let path = ui.store.path("choice");
        let value = UiValue::from("east");
        assert!(ui.store.set(path, value.clone()));
        let revision = ui.store.revision(path).unwrap();
        assert!(ui.base.acknowledge_write(
            &mut ui.tree,
            &mut ui.store,
            edit,
            WriteOutcome::Accepted {
                canonical: value.clone(),
                revision,
            },
        ));
        assert_eq!(ui.accepted(), &value);
        ui.move_to([x - 60.0, y]);
        ui.up([x - 60.0, y]);
        assert!(ui.actions().is_empty());
    }
}

#[test]
fn radial_escape_and_pointer_cancel_disarm_the_release() {
    for cancel in cancellation_keys() {
        let mut ui = Ui::radial("deadzone: 20, drag_through: true, confirm_radius: 48");
        let root = ui.control_node();
        let [x, y] = ui.center(root);
        ui.down([x, y]);
        ui.move_to([x + 36.0, y]);
        assert!(
            ui.tree
                .semantic_node(root)
                .unwrap()
                .active_descendant
                .is_some()
        );
        ui.dispatch(cancel);
        assert!(ui.tree.pointer_capture(MOUSE).is_none());
        assert_eq!(ui.tree.semantic_node(root).unwrap().active_descendant, None);
        ui.move_to([x + 60.0, y]);
        ui.up([x + 60.0, y]);
        assert!(ui.actions().is_empty());

        ui.down([x, y]);
        ui.up([x + 36.0, y]);
        ui.assert_radial_commit("east");
    }
}

#[test]
fn tree_swipe_applies_the_initial_target_to_each_eligible_sibling_once() {
    for [first, peer, disabled, branch, child] in [
        ["first", "7", "disabled", "branch", "child"].map(RowKey::from),
        [1_i64, 7, 2, 3, 4].map(RowKey::from),
    ] {
        let mut disabled_row = TreeRow::new_typed(disabled.clone(), "Disabled");
        disabled_row.disabled = true;
        let mut branch_row = TreeRow::new_typed(branch.clone(), "Branch");
        branch_row.expanded = true;
        let mut child_row = TreeRow::new_typed(child.clone(), "Child");
        child_row.parent = Some(branch.clone());
        let mut ui = Ui::outline(
            "row_overscan: 0, swipe_toggle: true",
            [
                TreeRow::new_typed(first.clone(), "Checked"),
                disabled_row,
                branch_row,
                child_row,
                TreeRow::new_typed(peer.clone(), "Unchecked"),
            ],
        );
        let start = ui.row_part(&first, "toggle");
        let point = |ui: &Ui, key: &RowKey| ui.center(ui.row_part(key, "toggle"));
        let semantics = ui.tree.semantic_node(start).unwrap();
        assert_eq!(semantics.role, SemanticsRole::CheckBox);
        assert!(semantics.flags.contains(SemanticsFlags::CHECKED));
        assert!(semantics.actions.contains(SemanticsActions::ACTIVATE));
        ui.down(point(&ui, &disabled));
        ui.move_to(point(&ui, &peer));
        ui.up(point(&ui, &peer));
        assert!(ui.actions().is_empty());
        ui.down(ui.center(start));
        ui.captured_by(start);
        assert_eq!(ui.toggle_intents(), [(first.clone(), false)]);
        ui.move_to(point(&ui, &disabled));
        assert!(ui.actions().is_empty());
        ui.move_to(point(&ui, &branch));
        assert_eq!(ui.toggle_intents(), [(branch, false)]);
        ui.move_to(point(&ui, &child));
        assert!(ui.actions().is_empty());
        ui.move_to(ui.center(ui.row_part(&peer, "body")));
        assert_eq!(ui.toggle_intents(), [(peer.clone(), false)]);
        ui.move_to(point(&ui, &first));
        ui.move_to(point(&ui, &peer));
        ui.up(point(&ui, &peer));
        assert!(ui.actions().is_empty());
        assert!(ui.tree.pointer_capture(MOUSE).is_none());
        assert!(ui.tree.pseudo_state(start).contains(PseudoState::CHECKED));
    }
}

#[test]
fn tree_host_coalesced_swipe_visits_siblings_in_travel_order_after_readback() {
    for [first, middle, branch, last, disabled, child] in [
        ["first", "7", "branch", "last", "disabled", "child"].map(RowKey::from),
        [1_i64, 7, 2, 3, 4, 5].map(RowKey::from),
    ] {
        for upward in [false, true] {
            let mut disabled = TreeRow::new_typed(disabled.clone(), "Disabled");
            disabled.disabled = true;
            let mut branch_row = TreeRow::new_typed(branch.clone(), "Branch");
            branch_row.expanded = true;
            let mut child = TreeRow::new_typed(child.clone(), "Child");
            child.parent = Some(branch.clone());
            let mut rows = [
                TreeRow::new_typed(first.clone(), "Unchecked"),
                TreeRow::new_typed(middle.clone(), "Checked"),
                disabled,
                branch_row,
                child,
                TreeRow::new_typed(last.clone(), "Unchecked"),
            ];
            let mut order = [first.clone(), middle.clone(), branch.clone(), last.clone()];
            if upward {
                order.reverse();
            }
            let mut ui = Ui::outline("row_overscan: 0, swipe_toggle: true", rows.clone());
            let source = ui.row_part(&order[0], "toggle");
            let occupant = ui.tree.occupant_id(source).unwrap();
            let start = ui.center(source);
            let end = ui.center(ui.row_part(&order[3], "toggle"));
            ui.dispatch_as_host(InputEvent::PointerDown {
                id: MOUSE,
                button: PRIMARY,
                point: start,
            });
            ui.captured_by(source);
            assert_eq!(ui.toggle_intents(), [(order[0].clone(), true)]);

            // The host applies the first intent while the same keyed row remains mounted.
            rows.iter_mut()
                .find(|row| row.key == order[0])
                .unwrap()
                .label = "Checked".into();
            ui.set_rows(rows);
            assert!(occupant.is_live_in(&ui.tree));
            assert!(ui.tree.pseudo_state(source).contains(PseudoState::CHECKED));
            ui.captured_by(source);

            // A host may deliver an entire cursor burst as one absolute move.
            let delta = [end[0] - start[0], end[1] - start[1]];
            ui.dispatch_as_host(InputEvent::PointerMove {
                id: MOUSE,
                point: end,
                delta,
            });
            assert_eq!(
                ui.toggle_intents(),
                order[1..]
                    .iter()
                    .cloned()
                    .map(|key| (key, true))
                    .collect::<Vec<_>>()
            );
            ui.dispatch_as_host(InputEvent::PointerMove {
                id: MOUSE,
                point: start,
                delta: delta.map(|axis| -axis),
            });
            ui.dispatch_as_host(InputEvent::PointerUp {
                id: MOUSE,
                button: PRIMARY,
                point: start,
            });
            assert!(ui.actions().is_empty());
            assert!(ui.tree.pointer_capture(MOUSE).is_none());
        }
    }
}

#[test]
fn tree_swipe_skips_horizontal_motion_and_segments_outside_the_rows() {
    let first = RowKey::from("first");
    let middle = RowKey::from("middle");
    let last = RowKey::from("last");
    let mut ui = Ui::outline(
        "row_overscan: 0, swipe_toggle: true",
        [
            TreeRow::new_typed(first.clone(), "First"),
            TreeRow::new_typed(middle.clone(), "Middle"),
            TreeRow::new_typed(last.clone(), "Last"),
        ],
    );
    let start = ui.center(ui.row_part(&first, "toggle"));
    let end = ui.center(ui.row_part(&last, "toggle"));
    ui.down(start);
    assert_eq!(ui.toggle_intents(), [(first, true)]);
    ui.move_to([230.0, start[1]]);
    ui.move_to([230.0, end[1]]);
    ui.move_to(end);
    assert!(ui.actions().is_empty());
    ui.move_to(start);
    assert_eq!(ui.toggle_intents(), [(last, true), (middle, true)]);
    ui.up(start);
    assert!(ui.actions().is_empty());
}

#[test]
fn tree_toggle_click_and_normal_row_controls_work_without_swiping() {
    let branch = RowKey::from("branch");
    let peer = RowKey::from("peer");
    let mut child = TreeRow::new_typed("child", "Child");
    child.parent = Some(branch.clone());
    let mut ui = Ui::outline(
        "row_overscan: 0",
        [
            TreeRow::new_typed(branch.clone(), "Branch"),
            child,
            TreeRow::new_typed(peer.clone(), "Checked"),
        ],
    );
    let start = ui.center(ui.row_part(&branch, "toggle"));
    let end = ui.center(ui.row_part(&peer, "toggle"));
    ui.down(start);
    ui.move_to(end);
    ui.up(end);
    assert!(ui.actions().is_empty());
    ui.down(end);
    assert!(ui.actions().is_empty());
    ui.up(end);
    assert_eq!(ui.toggle_intents(), [(peer.clone(), false)]);

    let body = ui.center(ui.row_part(&peer, "body"));
    ui.down(body);
    ui.up(body);
    assert_eq!(ui.accepted(), &peer.to_value());
    let expand = ui.center(ui.row_part(&branch, "expand"));
    ui.down(expand);
    ui.up(expand);
    assert!(
        ui.base
            .tree_view(ui.control())
            .unwrap()
            .row_info("branch")
            .unwrap()
            .expanded
    );
    assert!(ui.actions().is_empty());
}

#[test]
fn tree_swipe_cancellation_never_activates_the_terminal_row() {
    let first = RowKey::from("first");
    let second = RowKey::from("second");
    for cancel in cancellation_keys() {
        let mut ui = Ui::outline(
            "row_overscan: 0, swipe_toggle: true",
            [
                TreeRow::new_typed(first.clone(), "First"),
                TreeRow::new_typed(second.clone(), "Second"),
            ],
        );
        let start = ui.center(ui.row_part(&first, "toggle"));
        let end = ui.center(ui.row_part(&second, "toggle"));
        ui.down(start);
        assert_eq!(ui.toggle_intents(), [(first.clone(), true)]);
        ui.dispatch(cancel);
        assert!(ui.tree.pointer_capture(MOUSE).is_none());
        ui.move_to(end);
        ui.up(end);
        assert!(ui.actions().is_empty());

        ui.down(end);
        ui.up(end);
        assert_eq!(ui.toggle_intents(), [(second.clone(), true)]);
    }
}

#[test]
fn tree_swipe_cannot_survive_a_recycled_source_occupant() {
    let first = RowKey::from("first");
    let second = RowKey::from("second");
    let rows = || {
        [
            TreeRow::new_typed(first.clone(), "First"),
            TreeRow::new_typed(second.clone(), "Second"),
        ]
    };
    let mut ui = Ui::outline(
        "row_overscan: 0, row_capacity: 2, swipe_toggle: true",
        rows(),
    );
    let start = ui.row_part(&first, "toggle");
    let occupant = ui.tree.occupant_id(start).unwrap();
    ui.down(ui.center(start));
    assert_eq!(ui.toggle_intents(), [(first.clone(), true)]);
    let crossed = ui.row_part(&second, "toggle");
    ui.move_to(ui.center(crossed));
    assert!(matches!(ui.tree.queued_authored_input().0, [(_, event)] if event.origin == crossed));
    ui.set_rows([
        TreeRow::new_typed("incoming", "Incoming"),
        TreeRow::new_typed("next", "Next"),
    ]);
    assert!(!occupant.is_live_in(&ui.tree));
    assert!(ui.tree.pointer_capture(MOUSE).is_none());
    assert!(ui.actions().is_empty());
    ui.set_rows(rows());
    let end = ui.center(ui.row_part(&second, "toggle"));
    ui.move_to(end);
    ui.up(end);
    assert!(ui.actions().is_empty());

    ui.down(end);
    ui.up(end);
    assert_eq!(ui.toggle_intents(), [(second, true)]);
}
