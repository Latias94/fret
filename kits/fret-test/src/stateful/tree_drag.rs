use fret_base::{CONTROL_TAGS, ControlId, TreeRow, TreeView};
use fret_core::{
    InputDeviceId, InputEvent, NodeId, PointerButton, PointerId, SeatId, UiAction,
    input::{DropZone, PointerPhase},
    semantics::SemanticsFlags,
};
use fret_data::{SlotToken, UiValue, parse_blueprint};

use super::{
    FretTester, Observations, node,
    runner::{FrameAudit, STORM_STEP},
};

const SOURCE: &str = r#"@fret(1)

struct MoveRows {
    sources: List<String>
    target: String
    zone: String
}

action move_rows(MoveRows)

action peer_click()

export component Scene() {
    state picked: String? = null
    col() {
        tree_view(
            key: "outline",
            w: 200px,
            h: 80px,
            row_height: 20,
            row_template: "Row",
            row_capacity: 4,
            row_overscan: 0,
            drag_kind: 17,
            value <=> picked,
        ) {
            on drop(sources: sources, target: target, zone: zone) => emit move_rows({ sources: sources, target: target, zone: zone })
            scroll_view(w: 200px, h: 80px, axis: .y) {
                host_slot &content(key: "content") as part content
            }
        }
        button(key: "peer", w: 80px, h: 24px) {
            on click => emit peer_click()
        }
    }
}

export component Row() {
    state row_key: String = ""
    state label: String = ""
    frame() {
        frame(w: 200px, h: 20px, a11y_label: label) as part item
    }
}
"#;

const BUTTON: PointerButton = PointerButton::Primary;
const POINTER: PointerId = PointerId::Mouse;
const DRAG: InputDeviceId = InputDeviceId(41);
const PEER: InputDeviceId = InputDeviceId(42);

struct Scene {
    ui: FretTester,
    id: ControlId,
}

#[derive(Debug, PartialEq, Eq)]
struct RowProjection {
    row: TreeRow,
    token: SlotToken,
    semantic_id: u64,
    flags: SemanticsFlags,
    active: bool,
    editing: bool,
}

impl Scene {
    fn new() -> Self {
        let mut ui = FretTester::mount(
            parse_blueprint(SOURCE).unwrap(),
            "Scene",
            (240.0, 140.0),
            CONTROL_TAGS,
        )
        .unwrap();
        let id = ui.base.control(node(&ui, "outline")).unwrap();
        ui.layout();
        let mut scene = Self { ui, id };
        scene.set_rows(rows());
        scene
    }

    fn view(&self) -> &TreeView {
        self.ui.base.tree_view(self.id).unwrap()
    }

    fn set_rows(&mut self, rows: Vec<TreeRow>) {
        self.ui
            .base
            .set_tree_view_rows(&mut self.ui.tree, &mut self.ui.store, self.id, rows)
            .unwrap();
    }

    fn pointer(&mut self, device: InputDeviceId, event: InputEvent) {
        let root = self.ui.root();
        self.ui.base.dispatch_for_pointer(
            &mut self.ui.tree,
            &mut self.ui.store,
            root,
            event,
            Default::default(),
            (Some(device), None),
        );
    }

    fn point(&self, node: NodeId) -> [f32; 2] {
        let rect = self.ui.tree.visual_bounds(node).unwrap();
        [rect.x + rect.width / 2.0, rect.y + rect.height / 2.0]
    }

    fn assert_drag(&self, source: NodeId, seat: SeatId, target: NodeId) {
        let drag = self.ui.tree.drag_session().expect("live pooled row drag");
        assert_eq!(drag.source(), source);
        assert_eq!(
            (drag.pointer_sequence().device, drag.pointer()),
            (DRAG, POINTER)
        );
        assert_eq!(drag.seat(), seat);
        assert_eq!(drag.payload().text.as_deref(), Some("source"));
        assert_eq!(self.ui.tree.drag_over(), Some((target, DropZone::Inside)));
        assert_eq!(
            self.ui.tree.state_attr(target, "data-drop-zone"),
            Some("inside")
        );
    }

    fn assert_retired(&self, mode: u8) {
        assert!(
            self.ui.tree.drag_session().is_none(),
            "stale source retained a transfer in mode {mode}: {:?}",
            self.ui.tree.drag_session()
        );
        assert!(
            self.ui
                .tree
                .pointer_capture_for_device(DRAG, POINTER)
                .is_none()
        );
        assert_eq!(self.ui.tree.drag_over(), None);
        for (_, node) in self.view().mounted_rows() {
            assert_eq!(self.ui.tree.state_attr(node, "data-drop-zone"), None);
            assert!(!self.ui.tree.drag_source_active(node));
        }
    }

    fn projection(&self) -> Vec<RowProjection> {
        let view = self.view();
        let mut rows: Vec<_> = view
            .mounted_rows()
            .map(|(key, node)| {
                let row = view.row(key).unwrap().clone();
                let token = view.slot_token(key).unwrap();
                assert!(token.occupant().is_live_in(&self.ui.tree));
                let field = |field| {
                    self.ui
                        .store
                        .get(view.row_path(key, field).unwrap())
                        .and_then(UiValue::as_str)
                };
                assert_eq!(field("row_key"), Some(key.as_str()));
                assert_eq!(field("label"), Some(row.label.as_str()));
                RowProjection {
                    row,
                    token,
                    semantic_id: self.ui.tree.semantics_id(node),
                    flags: self.ui.tree.semantic_flags(node),
                    active: self.ui.tree.state_attr(node, "data-active") == Some("true"),
                    editing: self.ui.tree.is_text_editing(node),
                }
            })
            .collect();
        rows.sort_unstable_by(|a, b| a.row.key.cmp(&b.row.key));
        rows
    }
}

fn rows() -> Vec<TreeRow> {
    let mut branch = TreeRow::new("branch", "Branch");
    branch.expanded = true;
    let mut source = TreeRow::new("source", "Source");
    source.parent = Some("branch".into());
    let mut hidden = TreeRow::new("hidden", "Hidden child");
    hidden.parent = Some("target".into());
    vec![
        branch,
        source,
        TreeRow::new("target", "Target"),
        hidden,
        TreeRow::new("neighbor", "Neighbor"),
        TreeRow::new("successor", "Successor"),
    ]
}

pub(super) fn replay(mode: u8, frames: &mut FrameAudit<'_>, observed: &mut Observations) {
    frames.at("pooled tree drag fixture");
    let mut scene = Scene::new();
    let seats = [SeatId(2), SeatId::PRIMARY];
    let owner = usize::from((mode / 5) % 2);
    let (drag_seat, peer_seat) = (seats[owner], seats[1 - owner]);
    scene.ui.tree.set_pointer_device_seat(DRAG, drag_seat);
    scene.ui.tree.set_pointer_device_seat(PEER, peer_seat);
    frames.present(&mut scene.ui, STORM_STEP, "pooled tree rows");

    let source_key = "source".into();
    let token = scene.view().slot_token(&source_key).unwrap();
    let source = scene.view().row_node("source").unwrap();
    let target = scene.view().row_node("target").unwrap();
    let peer = node(&scene.ui, "peer");
    let (from, to, peer_point) = (scene.point(source), scene.point(target), scene.point(peer));
    assert_eq!(scene.ui.tree.hit_test(scene.ui.root(), from), Some(source));
    scene.pointer(DRAG, PointerPhase::Down(BUTTON).at(POINTER, from));
    scene.pointer(
        DRAG,
        PointerPhase::Move([to[0] - from[0], to[1] - from[1]]).at(POINTER, to),
    );
    frames.present(&mut scene.ui, STORM_STEP, "pooled tree drag hover");
    scene.assert_drag(source, drag_seat, target);
    scene.pointer(PEER, PointerPhase::Down(BUTTON).at(POINTER, peer_point));
    scene.assert_drag(source, drag_seat, target);

    let valid = mode.is_multiple_of(5);
    if valid {
        scene.pointer(DRAG, PointerPhase::Up(BUTTON).at(POINTER, to));
        frames.present(&mut scene.ui, STORM_STEP, "pooled tree drop");
    } else {
        invalidate(&mut scene, mode % 5, frames);
        match mode % 5 {
            2 => {
                assert!(scene.view().row("source").unwrap().disabled);
                assert_eq!(scene.view().slot_token(&source_key), Some(token));
            }
            _ => {
                assert!(!scene.view().accepts_slot_token(token));
                assert!(!token.occupant().is_live_in(&scene.ui.tree));
            }
        }
        scene.assert_retired(mode);
        let projection = scene.projection();
        if matches!(mode % 5, 1 | 3) {
            assert!(
                projection
                    .iter()
                    .any(|row| row.row.key == "successor" && row.token.slot == token.slot)
            );
            observed.tree_drag_slot_reuses += 1;
        }
        let to = scene.point(scene.view().row_node("target").unwrap());
        let mut stale = [
            PointerPhase::Move([0.0, 4.0]).at(POINTER, to),
            PointerPhase::Up(BUTTON).at(POINTER, to),
            InputEvent::PointerCancel { id: POINTER },
        ];
        stale.rotate_left(usize::from((mode / 5) % 3));
        for event in stale {
            scene.pointer(DRAG, event);
            frames.present(&mut scene.ui, STORM_STEP, "stale tree row pointer");
            scene.assert_retired(mode);
            assert_eq!(
                scene.projection(),
                projection,
                "stale drag mutated a live row"
            );
            observed.tree_drag_stale_samples += 1;
        }
        observed.tree_drag_invalidations += 1;
    }

    scene.pointer(PEER, PointerPhase::Up(BUTTON).at(POINTER, peer_point));
    frames.present(
        &mut scene.ui,
        STORM_STEP,
        "concurrent tree drag seat release",
    );
    scene.assert_retired(mode);
    let mut drops = 0;
    let mut authored_drops = 0;
    let mut peer_clicks = 0;
    for action in scene.ui.take_output().actions {
        match action {
            UiAction::DragDrop {
                source: from,
                target: to,
                zone,
                payload,
                ..
            } => {
                assert!(valid, "stale source committed a core drop");
                assert_eq!((from, to, zone), (Some(source), target, DropZone::Inside));
                assert_eq!(payload.text.as_deref(), Some("source"));
                drops += 1;
            }
            UiAction::DragEnd { .. } => assert!(valid, "stale source finished a drop"),
            UiAction::Trigger {
                action,
                source,
                seat,
                payload,
                ..
            } => match scene.ui.store.action_interner().resolve(action) {
                Some("peer_click") => {
                    assert_eq!((source, seat), (peer, peer_seat));
                    peer_clicks += 1;
                }
                Some("move_rows") => {
                    assert!(valid, "stale source committed an authored drop");
                    assert_eq!(seat, drag_seat);
                    assert_eq!(source, node(&scene.ui, "outline"));
                    let payload = payload.as_ref().and_then(UiValue::as_object).unwrap();
                    assert_eq!(
                        payload["sources"].as_list().unwrap(),
                        [UiValue::from("source")]
                    );
                    assert_eq!(payload["target"].as_str(), Some("target"));
                    assert_eq!(payload["zone"].as_str(), Some("inside"));
                    authored_drops += 1;
                }
                name => panic!("unexpected tree drag action {name:?}"),
            },
            _ => {}
        }
    }
    assert_eq!(
        peer_clicks, 1,
        "stale pointer disturbed the other device's press"
    );
    assert_eq!(
        (drops, authored_drops),
        (usize::from(valid), usize::from(valid))
    );
    observed.tree_drag_concurrent_seats += 1;
    observed.tree_drag_drops += drops;
}

fn invalidate(scene: &mut Scene, mode: u8, frames: &mut FrameAudit<'_>) {
    frames.at("pooled tree source invalidation");
    match mode {
        1 => assert!(
            scene
                .ui
                .base
                .set_tree_row_expanded(
                    &mut scene.ui.tree,
                    &mut scene.ui.store,
                    scene.id,
                    "branch",
                    false,
                )
                .unwrap()
        ),
        2 => {
            let mut disabled = rows();
            disabled
                .iter_mut()
                .find(|row| row.key == "source")
                .unwrap()
                .disabled = true;
            scene.set_rows(disabled);
        }
        3 => scene.set_rows(
            rows()
                .into_iter()
                .filter(|row| row.key != "source")
                .collect(),
        ),
        4 => {
            let source = SOURCE.replace(
                r#"&content(key: "content") as part content"#,
                r#"&replacement(key: "replacement") as part content"#,
            );
            scene.ui.reload(parse_blueprint(&source).unwrap()).unwrap();
            assert_eq!(
                scene.ui.base.control(node(&scene.ui, "outline")),
                Some(scene.id)
            );
        }
        _ => unreachable!("invalid source retirement mode"),
    }
    frames.present(&mut scene.ui, STORM_STEP, "pooled tree source retired");
}
