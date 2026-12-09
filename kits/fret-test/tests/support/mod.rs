use std::time::Duration;

use fret_core::{
    ChangeSource, CueId, CueTrigger, CursorIcon, EditMode, EditPhase, HapticKind, InputEvent,
    InputResponse, KeyCode, KeyStroke, NodeId, NodeKind, NodeStyle, PathId, PointerButton,
    PointerId, UiAction, UiTree, UiValue,
    input::{CueSpec, PointerCapture},
    layout::Length,
    semantics::{SemanticActionRequest, SemanticsActions, SemanticsNumeric, SemanticsRole},
};
use fret_data::{
    DataStore, ValueKind,
    patch::{CustomPropSpec, CustomTagSpec, MountDelta, MountedBlueprint},
};

pub(super) fn center(tree: &UiTree, node: NodeId) -> [f32; 2] {
    let bounds = tree.visual_bounds(node).unwrap();
    [
        bounds.x + bounds.width / 2.0,
        bounds.y + bounds.height / 2.0,
    ]
}

pub(super) fn key(key: KeyCode) -> InputEvent {
    InputEvent::KeyDown {
        stroke: KeyStroke {
            physical_key: None,
            key,
            modifiers: Default::default(),
        },
        repeat: false,
    }
}

pub(super) fn number_edits(
    actions: &[UiAction],
    field: NodeId,
    path: PathId,
    source: ChangeSource,
) -> Vec<(EditPhase, f64)> {
    actions
        .iter()
        .map(|action| {
            let UiAction::SetPath {
                source: node,
                path: target,
                mode: EditMode::Absolute(UiValue::F64(value)),
                phase,
                source_kind,
                ..
            } = action
            else {
                panic!("expected a numeric edit, got {action:?}");
            };
            assert_eq!((*node, *target, *source_kind), (field, path, source));
            (*phase, *value)
        })
        .collect()
}

// Take over the implicit press only when core routed it to our exact node.
pub(super) fn claim_press(
    tree: &mut UiTree,
    node: NodeId,
    id: PointerId,
    pointer_lock: bool,
) -> Option<PointerCapture> {
    let implicit = PointerCapture {
        id,
        button: PointerButton::Primary,
        target: node,
        pointer_lock: false,
        cancel_on_escape: false,
    };
    if tree.pointer_capture(id) != Some(implicit) {
        return None;
    }
    let capture = PointerCapture {
        pointer_lock,
        cancel_on_escape: true,
        ..implicit
    };
    tree.capture_pointer(capture).then_some(capture)
}

pub(super) enum CapturedInput {
    Move { point: [f32; 2], delta: [f32; 2] },
    Release([f32; 2]),
    Cancel,
    Other,
}

pub(super) fn captured_input(
    tree: &UiTree,
    capture: PointerCapture,
    event: &InputEvent,
    response: &InputResponse,
) -> CapturedInput {
    let held = tree.pointer_capture(capture.id) == Some(capture);
    let routed = response.target == Some(capture.target);
    match *event {
        InputEvent::PointerMove {
            id,
            delta,
            point: [x, y],
        } if id == capture.id && routed && held => CapturedInput::Move {
            point: [x, y],
            delta,
        },
        InputEvent::PointerUp {
            id,
            button,
            point: [x, y],
        } if id == capture.id && button == capture.button && routed && !held => {
            CapturedInput::Release([x, y])
        }
        InputEvent::PointerCancel { id } if id == capture.id => CapturedInput::Cancel,
        InputEvent::WindowFocus(false) => CapturedInput::Cancel,
        // Escape can release captures without returning their targets in the response.
        _ if !held => CapturedInput::Cancel,
        _ => CapturedInput::Other,
    }
}

pub(super) const DRAG_NUMBER_TAG: CustomTagSpec = CustomTagSpec::new(
    "external_drag_number",
    &[CustomPropSpec {
        name: "caption",
        kind: ValueKind::Str,
        required: true,
    }],
);

const MIN: f64 = 0.0;
const MAX: f64 = 100.0;
const STEP: f64 = 0.5;
const DOUBLE_CLICK: Duration = Duration::from_millis(300);
const ACTIONS: SemanticsActions = SemanticsActions::ACTIVATE
    .union(SemanticsActions::INCREMENT)
    .union(SemanticsActions::DECREMENT)
    .union(SemanticsActions::SET_VALUE);

#[derive(Clone, Copy)]
struct Nodes {
    container: NodeId,
    field: NodeId,
}

struct Scrub {
    capture: PointerCapture,
    original: f64,
    press: [f32; 2],
    moved: bool,
}

enum Edit {
    Scrub(Scrub),
    Text,
}

pub(super) struct DragNumber {
    nodes: Option<Nodes>,
    path: PathId,
    value: f64,
    edit: Option<Edit>,
    last_click: Option<(PointerId, [f32; 2], Duration)>,
}

impl DragNumber {
    pub(super) fn new(path: PathId, value: f64) -> Self {
        Self {
            nodes: None,
            path,
            value,
            edit: None,
            last_click: None,
        }
    }

    pub(super) fn field(&self) -> NodeId {
        self.nodes.expect("mounted DragNumber").field
    }

    pub(super) fn sync_mount(
        &mut self,
        tree: &mut UiTree,
        store: &DataStore,
        mount: &MountedBlueprint,
        delta: &MountDelta,
    ) {
        if let Some(Nodes { container, field }) = self.nodes {
            let removed = delta.removed.contains(&container)
                || mount.tag(container) != Some(DRAG_NUMBER_TAG.tag);
            if removed || delta.sessions_reset.contains(&container) {
                if tree.kind(field).is_some() {
                    tree.reset_interactive_state(field);
                }
                if let Some(Edit::Scrub(scrub)) = self.edit.take() {
                    self.cancel_scrub(tree, field, scrub);
                }
                self.last_click = None;
                if removed {
                    let _ = tree.remove_subtree(field);
                    self.nodes = None;
                }
            }
        }

        for &container in delta.spawned.iter().chain(&delta.props_changed) {
            if mount.tag(container) != Some(DRAG_NUMBER_TAG.tag) {
                continue;
            }
            assert!(mount.is_host_container(container));
            let nodes = self.nodes.get_or_insert_with(|| {
                let style = NodeStyle::default().with(|style| {
                    style.focus_mode = fret_core::FocusMode::All;
                    style.width = Length::Percent(100.0);
                    style.height = Length::Percent(100.0);
                });
                let field = tree.spawn(NodeKind::Text(self.value.to_string().into()), style);
                tree.append_child(container, field).unwrap();
                tree.set_control_activation(field, true);
                tree.node_mut(field)
                    .and_then(|mut node| node.set_cursor(Some(CursorIcon::Grab)))
                    .unwrap();
                tree.set_cue(
                    field,
                    CueTrigger::Click,
                    Some(CueSpec {
                        cue: CueId("editor/number".into()),
                        haptic: HapticKind::Light,
                        param: None,
                    }),
                );
                Nodes { container, field }
            });
            assert_eq!(nodes.container, container, "one DragNumber in this fixture");
            let field = nodes.field;
            let caption = mount.active_prop(store, container, "caption").unwrap();
            self.publish_semantics(tree, field, caption.as_str());
        }
    }

    pub(super) fn input(
        &mut self,
        tree: &mut UiTree,
        event: &InputEvent,
        response: &mut InputResponse,
        now: Duration,
    ) {
        let Some(Nodes { field, .. }) = self.nodes else {
            return;
        };
        match self.edit.take() {
            Some(Edit::Scrub(scrub)) => self.scrub_input(tree, field, scrub, event, response, now),
            Some(Edit::Text) if tree.is_text_editing(field) => self.edit = Some(Edit::Text),
            Some(Edit::Text) => {
                tree.node_mut(field)
                    .and_then(|mut node| node.set_cursor(Some(CursorIcon::Grab)))
                    .unwrap();
                let enter = matches!(event, InputEvent::KeyDown { stroke, .. } if stroke.key == KeyCode::Enter);
                if enter
                    && response.target == Some(field)
                    && let Some(NodeKind::Text(text)) = tree.kind(field)
                    && let Ok(value) = text.parse::<f64>()
                    && value.is_finite()
                {
                    self.set_value(
                        tree,
                        field,
                        value,
                        EditPhase::Commit,
                        ChangeSource::Keyboard,
                    );
                } else {
                    self.show_value(tree, field);
                }
            }
            None if response.target == Some(field) => match *event {
                InputEvent::PointerDown {
                    id,
                    button: PointerButton::Primary,
                    point: [x, y],
                } => {
                    if let Some(capture) = claim_press(tree, field, id, id == PointerId::Mouse) {
                        self.edit = Some(Edit::Scrub(Scrub {
                            capture,
                            original: self.value,
                            press: [x, y],
                            moved: false,
                        }));
                        response.consumed = true;
                    }
                }
                InputEvent::KeyDown { ref stroke, .. }
                    if stroke.key == KeyCode::Enter && tree.input_activation() == Some(field) =>
                {
                    response.consumed |= self.start_text(tree, field);
                }
                _ => {}
            },
            None => {
                if matches!(
                    event,
                    InputEvent::PointerDown { .. } | InputEvent::WindowFocus(false)
                ) {
                    self.last_click = None;
                }
            }
        }
    }

    fn scrub_input(
        &mut self,
        tree: &mut UiTree,
        field: NodeId,
        mut scrub: Scrub,
        event: &InputEvent,
        response: &InputResponse,
        now: Duration,
    ) {
        let id = scrub.capture.id;
        let source = id.source();
        match captured_input(tree, scrub.capture, event, response) {
            CapturedInput::Move { point, delta }
                if delta.into_iter().all(f32::is_finite)
                    && (delta != [0.0; 2] || point != scrub.press) =>
            {
                if !scrub.moved {
                    self.emit(tree, field, scrub.original, EditPhase::Begin, source);
                    scrub.moved = true;
                    self.last_click = None;
                }
                let next = (self.value + f64::from(delta[0]) * STEP).clamp(MIN, MAX);
                if next != self.value {
                    self.set_value(tree, field, next, EditPhase::Live, source);
                }
                self.edit = Some(Edit::Scrub(scrub));
            }
            CapturedInput::Release(point) => {
                if scrub.moved {
                    self.emit(tree, field, self.value, EditPhase::Commit, source);
                    let _ = tree.emit_cue(
                        field,
                        CueTrigger::Click,
                        source,
                        tree.seat_for_input(event, fret_core::InputDeviceId::DEFAULT),
                        point,
                    );
                } else if tree
                    .visual_bounds(field)
                    .is_some_and(|rect| rect.contains(point[0], point[1]))
                {
                    self.click(tree, field, id, point, now);
                } else {
                    self.last_click = None;
                }
            }
            CapturedInput::Cancel => self.cancel_scrub(tree, field, scrub),
            _ => self.edit = Some(Edit::Scrub(scrub)),
        }
    }

    fn cancel_scrub(&mut self, tree: &mut UiTree, field: NodeId, scrub: Scrub) {
        self.last_click = None;
        if scrub.moved {
            self.set_value(
                tree,
                field,
                scrub.original,
                EditPhase::Cancel,
                scrub.capture.id.source(),
            );
        }
    }

    fn click(
        &mut self,
        tree: &mut UiTree,
        field: NodeId,
        id: PointerId,
        point: [f32; 2],
        now: Duration,
    ) {
        let double = self.last_click.take().is_some_and(|(prior, [x, y], time)| {
            id == prior
                && now.saturating_sub(time) <= DOUBLE_CLICK
                && (point[0] - x).hypot(point[1] - y) <= 4.0
        });
        if !double || !self.start_text(tree, field) {
            self.last_click = Some((id, point, now));
        }
    }

    fn start_text(&mut self, tree: &mut UiTree, field: NodeId) -> bool {
        if tree.focused() != Some(field) {
            return false;
        }
        tree.set_text_editing(field, true);
        let end = self.value.to_string().len();
        assert!(tree.set_text_selection_utf16(field, [0, end]));
        tree.node_mut(field)
            .and_then(|mut node| node.set_cursor(Some(CursorIcon::Text)))
            .unwrap();
        self.edit = Some(Edit::Text);
        self.last_click = None;
        true
    }

    pub(super) fn semantic_action(
        &mut self,
        tree: &mut UiTree,
        root: NodeId,
        req: SemanticActionRequest,
    ) -> bool {
        use SemanticsActions as A;
        let Some(Nodes { field, .. }) = self.nodes else {
            return false;
        };
        if req.target != field
            || self.edit.is_some()
            || !tree.semantic_action_allowed(root, field, req.action)
        {
            return false;
        }
        let next = match req.action {
            A::ACTIVATE => {
                tree.set_focus(Some(field));
                return self.start_text(tree, field);
            }
            A::INCREMENT => self.value + STEP,
            A::DECREMENT => self.value - STEP,
            A::SET_VALUE => {
                let Some(value) = req.numeric.filter(|value| value.is_finite()) else {
                    return false;
                };
                value
            }
            _ => return false,
        };
        let next = next.clamp(MIN, MAX);
        if next == self.value {
            return false;
        }
        self.set_value(
            tree,
            field,
            next,
            EditPhase::Commit,
            ChangeSource::Programmatic,
        );
        true
    }

    fn set_value(
        &mut self,
        tree: &mut UiTree,
        field: NodeId,
        value: f64,
        phase: EditPhase,
        source: ChangeSource,
    ) {
        self.value = value.clamp(MIN, MAX);
        self.show_value(tree, field);
        self.emit(tree, field, self.value, phase, source);
    }

    fn show_value(&self, tree: &mut UiTree, field: NodeId) {
        if tree.kind(field).is_some() {
            tree.node_mut(field)
                .and_then(|mut node| node.set_text(self.value.to_string()))
                .unwrap();
            self.publish_semantics(tree, field, None);
        }
    }

    fn publish_semantics(&self, tree: &mut UiTree, field: NodeId, caption: Option<&str>) {
        let mut semantics = tree.authored_semantics(field).cloned().unwrap_or_default();
        if let Some(caption) = caption {
            semantics.label = Some(caption.into());
        }
        semantics.role = SemanticsRole::SpinButton;
        semantics.actions = ACTIONS;
        semantics.value = Some(self.value.to_string().into());
        semantics.numeric = Some(SemanticsNumeric {
            value: self.value,
            min: MIN,
            max: MAX,
            step: STEP,
        });
        tree.node_mut(field)
            .and_then(|mut node| node.set_semantics(Some(semantics)))
            .unwrap();
    }

    fn emit(
        &self,
        tree: &mut UiTree,
        field: NodeId,
        value: f64,
        phase: EditPhase,
        source: ChangeSource,
    ) {
        tree.emit_path_edit(
            field,
            self.path,
            EditMode::Absolute(UiValue::F64(value)),
            phase,
            source,
        );
    }
}
