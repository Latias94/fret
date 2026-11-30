use fret_core::{
    ActiveInputDevice, ChangeSource, EditMode, EditPhase, InputEvent, InputResponse, NodeId,
    NodeKind, NodeStyle, PathId, PointerButton, PointerId, PseudoState, UiAction, UiTree,
    input::{KeyCode, KeyStroke, Modifiers},
    layout::Display,
};
use fret_data::{
    DataStore, FieldKind, PathOrigin, UiReflect, UiSchema, UiValue as Value, fret_schema,
};
use fret_render::Rect;
use fret_widgets::{
    BuiltInspector, build_inspector,
    inspector::{InspectorAction, InspectorError},
    primitives::{WidgetKind, Widgets},
};
use std::collections::HashMap;

const LARGE_INT: i64 = (1 << 53) + 1;

struct Object {
    values: HashMap<&'static str, Value>,
    rejected_write: Option<(&'static str, Value)>,
    quantize_gain: bool,
}

impl Object {
    fn new() -> Self {
        let mut color = NodeStyle::default().background;
        (color.r, color.g, color.b, color.a) = (0.25, 0.5, 0.75, 1.0);
        Self {
            values: HashMap::from([
                ("enabled", Value::Bool(false)),
                ("count", Value::I64(LARGE_INT)),
                ("gain", Value::F64(0.5)),
                ("uv", Value::Vec2([1.0, 2.0])),
                ("position", Value::Vec3([3.0, 4.0, 5.0])),
                ("rotation", Value::Vec4([0.0, 0.0, 0.0, 1.0])),
                ("mode", Value::Str("Local".into())),
                ("name", Value::Str("起点".into())),
                ("tint", Value::Color(color)),
                ("serial", Value::I64(42)),
            ]),
            rejected_write: None,
            quantize_gain: false,
        }
    }
}

impl UiReflect for Object {
    fn schema(&self) -> UiSchema {
        fret_schema!("Entity";
            "enabled" => "Enabled", FieldKind::Bool;
            "count" => "Count", FieldKind::Int { min: Some(0), max: None }, category = "Values";
            "uv" => "UV", FieldKind::Vec2 { drag_speed: 0.1 }, category = "Transform";
            "gain" => "Gain", FieldKind::Float { min: Some(0.0), max: Some(1.0), drag_speed: 0.01 }, category = "Values";
            "position" => "Position", FieldKind::Vec3 { drag_speed: 0.1 }, category = "Transform";
            "rotation" => "Rotation", FieldKind::Vec4 { drag_speed: 0.1 }, category = "Transform";
            "mode" => "Mode", FieldKind::Enum(vec!["Local".into(), "World".into()]), category = "Transform";
            "name" => "Name", FieldKind::String;
            "tint" => "Tint", FieldKind::Color, category = "Values";
            "serial" => "Serial", FieldKind::Int { min: None, max: None }, read_only = true;
        )
    }

    fn get_field(&self, path: &str) -> Option<Value> {
        self.values.get(path).cloned()
    }

    fn set_field(&mut self, path: &str, value: Value) -> bool {
        if self
            .rejected_write
            .as_ref()
            .is_some_and(|(name, rejected)| *name == path && rejected == &value)
        {
            return false;
        }
        let Some(current) = self.values.get_mut(path) else {
            return false;
        };
        if std::mem::discriminant(current) != std::mem::discriminant(&value) {
            return false;
        }
        *current = match value {
            Value::F64(value) if path == "gain" && self.quantize_gain => {
                Value::F64(f64::from(value as f32))
            }
            value => value,
        };
        true
    }
}

struct Fixture {
    tree: UiTree,
    store: DataStore,
    widgets: Widgets,
    object: Object,
    inspector: BuiltInspector,
}

impl Fixture {
    fn new() -> Self {
        let (mut tree, mut store, mut widgets) =
            (UiTree::new(), DataStore::new(), Widgets::default());
        let path = store.path("position");
        let _ = store.set(path, Value::Vec3([0.0; 3]));
        let object = Object::new();
        let inspector =
            BuiltInspector::from_reflect(&mut tree, &mut store, &mut widgets, &object).unwrap();
        assert_eq!(store.find_path("position"), Some(path));
        Self {
            tree,
            store,
            widgets,
            object,
            inspector,
        }
    }

    fn path(&self, name: &str) -> PathId {
        self.store.find_path(name).unwrap()
    }

    fn editor(&self, name: &str, axis: usize) -> NodeId {
        self.inspector.editor_nodes(self.path(name))[axis]
    }

    fn drain(&mut self) -> Vec<InspectorAction> {
        let mut routed = Vec::new();
        self.inspector.drain_actions(
            &mut self.tree,
            &mut self.store,
            &mut self.widgets,
            &mut self.object,
            &mut InputResponse::default(),
            |action| routed.push(action),
        );
        routed
    }

    fn refresh(&mut self) {
        self.inspector.refresh(
            &mut self.tree,
            &mut self.store,
            &mut self.widgets,
            &self.object,
        );
    }

    #[track_caller]
    fn assert_edits<const N: usize>(
        &mut self,
        source: NodeId,
        path: PathId,
        source_kind: ChangeSource,
        expected: [(EditPhase, Value); N],
    ) -> [Value; N] {
        let actions = self.drain();
        assert_eq!(actions.len(), N, "unexpected routed actions: {actions:?}");
        let mut actions = actions.into_iter();
        expected.map(|(phase, value)| {
            let Some(InspectorAction::Applied { action, before }) = actions.next() else {
                panic!("expected an applied {phase:?} edit");
            };
            assert_eq!(
                action,
                UiAction::SetPath {
                    source,
                    path,
                    mode: EditMode::Absolute(value),
                    phase,
                    source_kind
                }
            );
            before
        })
    }

    #[track_caller]
    fn assert_value(&self, name: &str, expected: &Value) {
        assert_eq!(self.object.get_field(name).as_ref(), Some(expected));
        assert_eq!(self.store.get(self.path(name)), Some(expected));
    }

    fn queue(&mut self, name: &str, axis: usize, phase: EditPhase, value: Value) {
        self.tree.emit_action(UiAction::SetPath {
            source: self.editor(name, axis),
            path: self.path(name),
            mode: EditMode::Absolute(value),
            phase,
            source_kind: ChangeSource::Mouse,
        });
    }

    fn send(&mut self, event: InputEvent) -> InputResponse {
        self.widgets.dispatch(
            &mut self.tree,
            self.inspector.root,
            event,
            Default::default(),
        )
    }

    fn confirm(&mut self, node: NodeId) {
        self.tree.set_focus(Some(node));
        assert!(
            self.send(InputEvent::Confirm {
                seat: fret_core::SeatId::PRIMARY,
                device: ActiveInputDevice::Gamepad,
            })
            .consumed
        );
    }

    fn set_editor_bounds(&mut self, node: NodeId) {
        self.tree
            .node_mut(self.inspector.root)
            .and_then(|mut node| node.set_bounds(Rect::new(0.0, 0.0, 320.0, 240.0)))
            .unwrap();
        self.tree
            .node_mut(node)
            .and_then(|mut node| node.set_bounds(Rect::new(0.0, 0.0, 80.0, 20.0)))
            .unwrap();
    }

    fn open_menu(&mut self, node: NodeId) -> NodeId {
        self.set_editor_bounds(node);
        self.confirm(node);
        let layer = self.widgets.dropdown_layer(node).unwrap();
        assert!(self.tree.layers().contains(layer));
        layer
    }

    fn scrub_position(&mut self) -> (NodeId, PathId, Value, Value) {
        let node = self.editor("position", 1);
        let path = self.path("position");
        let original = Value::Vec3([3.0, 4.0, 5.0]);
        let edited = Value::Vec3([3.0, 9.0, 5.0]);
        self.set_editor_bounds(node);
        let press = self.send(InputEvent::PointerDown {
            id: PointerId::Mouse,
            button: PointerButton::Primary,
            point: [10.0, 10.0],
        });
        assert_eq!(press.target, Some(node));
        let motion = self.send(InputEvent::PointerMove {
            id: PointerId::Mouse,
            delta: [50.0, 0.0],
            point: [60.0, 10.0],
        });
        assert_eq!(motion.pointer_lock, Some(true));
        let baselines = self.assert_edits(
            node,
            path,
            ChangeSource::Mouse,
            [
                (EditPhase::Begin, original.clone()),
                (EditPhase::Live, edited.clone()),
            ],
        );
        assert_eq!(baselines, [original.clone(), original.clone()]);
        self.assert_value("position", &edited);
        (node, path, original, edited)
    }

    fn release_scrub(&mut self) -> InputResponse {
        self.send(InputEvent::PointerUp {
            id: PointerId::Mouse,
            button: PointerButton::Primary,
            point: [60.0, 10.0],
        })
    }

    fn commit(&mut self, name: &str, axis: usize, value: Value, expected: Value) {
        let previous = self.object.get_field(name).unwrap();
        self.queue(name, axis, EditPhase::Commit, value);
        let [before] = self.assert_edits(
            self.editor(name, axis),
            self.path(name),
            ChangeSource::Mouse,
            [(EditPhase::Commit, expected.clone())],
        );
        assert_eq!(before, previous);
        self.assert_value(name, &expected);
    }
}

fn key(key: KeyCode) -> InputEvent {
    InputEvent::KeyDown {
        stroke: KeyStroke {
            physical_key: None,
            key,
            modifiers: Modifiers::default(),
        },
        repeat: false,
    }
}

#[test]
fn builds_typed_editors_and_collapses_categories_in_place() {
    let mut fixture = Fixture::new();
    assert_eq!(fixture.inspector.field_nodes.len(), 10);
    for (path, value) in &fixture.object.values {
        assert_eq!(fixture.store.get(fixture.path(path)), Some(value));
    }
    use WidgetKind::*;
    for (path, count, kind) in [
        ("enabled", 1, Toggle),
        ("count", 1, DragNumber),
        ("gain", 1, DragNumber),
        ("uv", 2, DragNumber),
        ("position", 3, DragNumber),
        ("rotation", 4, DragNumber),
        ("mode", 1, Dropdown),
        ("name", 1, TextInput),
        ("tint", 4, DragNumber),
    ] {
        let editors = fixture.inspector.editor_nodes(fixture.path(path));
        assert_eq!(editors.len(), count);
        assert!(
            editors
                .iter()
                .all(|&node| fixture.widgets.kind(node) == Some(kind))
        );
    }
    let serial = fixture.editor("serial", 0);
    assert_eq!(fixture.widgets.kind(serial), None);
    assert!(matches!(fixture.tree.kind(serial), Some(NodeKind::Text(_))));
    assert!(
        matches!(fixture.tree.kind(fixture.editor("count", 0)), Some(NodeKind::Text(value)) if value == LARGE_INT.to_string().as_str())
    );
    let (header, content) = fixture.inspector.category_nodes("Values").unwrap();
    let names: Vec<_> = fixture
        .tree
        .children(content)
        .iter()
        .map(|&id| fixture.tree.key(id).unwrap())
        .collect();
    assert_eq!(names, ["count", "gain", "tint"]);
    let gain = fixture.editor("gain", 0);
    for display in [Display::None, Display::Flex] {
        assert!(
            fixture
                .tree
                .trigger(header, &fret_core::EventKind::Click, ChangeSource::Mouse)
        );
        assert!(fixture.drain().is_empty());
        assert_eq!(fixture.tree.style(content).unwrap().display, display);
        assert_eq!(fixture.editor("gain", 0), gain);
    }
}

#[test]
fn edits_discrete_values_and_enforces_read_only_and_schema_bounds() {
    let mut fixture = Fixture::new();
    let toggle = fixture.editor("enabled", 0);
    fixture.confirm(toggle);
    let [before] = fixture.assert_edits(
        toggle,
        fixture.path("enabled"),
        ChangeSource::Gamepad,
        [(EditPhase::Commit, Value::Bool(true))],
    );
    assert_eq!(before, Value::Bool(false));
    fixture.assert_value("enabled", &Value::Bool(true));
    fixture.commit(
        "count",
        0,
        Value::I64(LARGE_INT + 2),
        Value::I64(LARGE_INT + 2),
    );
    fixture.commit("count", 0, Value::I64(-1), Value::I64(0));
    fixture.commit("gain", 0, Value::F64(1.25), Value::F64(1.0));
    fixture.commit("uv", 1, Value::F64(8.0), Value::Vec2([1.0, 8.0]));
    fixture.commit(
        "rotation",
        2,
        Value::F64(0.5),
        Value::Vec4([0.0, 0.0, 0.5, 1.0]),
    );
    let mode = fixture.editor("mode", 0);
    let layer = fixture.open_menu(mode);
    fixture.confirm(fixture.tree.children(layer)[1]);
    let world = Value::Str("World".into());
    let [before] = fixture.assert_edits(
        mode,
        fixture.path("mode"),
        ChangeSource::Gamepad,
        [(EditPhase::Commit, world.clone())],
    );
    assert_eq!(before, Value::Str("Local".into()));
    fixture.assert_value("mode", &world);
    let Value::Color(mut color) = fixture.object.get_field("tint").unwrap() else {
        unreachable!()
    };
    color.g = 0.875;
    fixture.commit("tint", 1, Value::F64(0.875), Value::Color(color));
    let swatch = fixture.tree.children(fixture.inspector.field_nodes[8].1)[1];
    assert_eq!(fixture.tree.style(swatch).unwrap().background, color);

    let serial = fixture.editor("serial", 0);
    assert!(matches!(fixture.tree.kind(serial), Some(NodeKind::Text(text)) if text == "42"));
    assert!(!fixture.tree.style(serial).unwrap().focusable);
    fixture.queue("serial", 0, EditPhase::Commit, Value::I64(99));
    fixture.queue("mode", 0, EditPhase::Commit, Value::Str("Invalid".into()));
    fixture.queue("gain", 0, EditPhase::Commit, Value::F64(f64::NAN));
    assert!(fixture.drain().is_empty());
    assert_eq!(fixture.object.get_field("serial"), Some(Value::I64(42)));
}

#[test]
fn aggregates_numeric_phases_on_the_original_path_and_refreshes_after_host_undo() {
    let mut fixture = Fixture::new();
    let (node, path, original, _) = fixture.scrub_position();
    assert_eq!(fixture.send(key(KeyCode::Escape)).pointer_lock, Some(false));
    let [before] = fixture.assert_edits(
        node,
        path,
        ChangeSource::Mouse,
        [(EditPhase::Cancel, original.clone())],
    );
    assert_eq!(before, original);
    fixture.assert_value("position", &original);
    assert!(fixture.release_scrub().consumed);
    assert!(fixture.drain().is_empty());

    let (_, _, _, edited) = fixture.scrub_position();
    assert_eq!(fixture.release_scrub().pointer_lock, Some(false));
    let [before] = fixture.assert_edits(
        node,
        path,
        ChangeSource::Mouse,
        [(EditPhase::Commit, edited.clone())],
    );
    assert_eq!(before, original);
    fixture.assert_value("position", &edited);

    assert!(fixture.object.set_field("position", before));
    fixture.refresh();
    fixture.assert_value("position", &original);
    assert_eq!(fixture.tree.kind(node), Some(&NodeKind::Text("4".into())));
    assert!(fixture.drain().is_empty());
}

#[test]
fn reflected_f32_live_echo_preserves_decimal_drafts_through_blur() {
    let mut fixture = Fixture::new();
    let node = fixture.editor("position", 1);
    let path = fixture.path("position");
    let original = Value::Vec3([3.0, 4.0, 5.0]);
    fixture.confirm(node);

    for (text, rounded) in [("0.1", 0.1), ("0.3", 0.3), ("1.2", 1.2)] {
        let previous = fixture.tree.text_edit(node).unwrap().draft().len();
        assert!(fixture.tree.set_text_selection_utf16(node, [0, previous]));
        assert!(fixture.send(InputEvent::TextCommit(text.into())).consumed);
        let applied = Value::Vec3([3.0, rounded, 5.0]);
        if text == "0.1" {
            assert_eq!(
                fixture.assert_edits(
                    node,
                    path,
                    ChangeSource::Keyboard,
                    [
                        (EditPhase::Begin, original.clone()),
                        (EditPhase::Live, applied.clone()),
                    ],
                ),
                [original.clone(), original.clone()]
            );
        } else {
            assert_eq!(
                fixture.assert_edits(
                    node,
                    path,
                    ChangeSource::Keyboard,
                    [(EditPhase::Live, applied.clone())],
                ),
                std::slice::from_ref(&original)
            );
        }
        fixture.assert_value("position", &applied);
        fixture.refresh();
        assert_eq!(fixture.tree.text_edit(node).unwrap().draft(), text);
        let semantics = fixture.tree.semantic_node(node).unwrap();
        assert_eq!(semantics.numeric.unwrap().value, f64::from(rounded));
        assert!(semantics.description.is_none());
        assert!(
            fixture
                .send(key(KeyCode::Arrow(fret_core::NavDirection::Left)))
                .consumed
        );
        assert!(fixture.drain().is_empty());
    }

    assert!(fixture.send(key(KeyCode::Tab)).consumed);
    assert_ne!(fixture.tree.focused(), Some(node));
    assert_eq!(
        fixture.assert_edits(
            node,
            path,
            ChangeSource::Keyboard,
            [(EditPhase::Commit, Value::Vec3([3.0, 1.2, 5.0]))],
        ),
        [original]
    );
    fixture.assert_value("position", &Value::Vec3([3.0, 1.2, 5.0]));
}

#[test]
fn adjacent_external_inspector_values_conflict_and_survive_escape() {
    let requested = 0.1_f64;
    let rounded = 0.1_f32;
    for (quantize, applied, external) in [
        (false, requested, f64::from_bits(requested.to_bits() + 1)),
        (
            true,
            f64::from(rounded),
            f64::from(f32::from_bits(rounded.to_bits() + 1)),
        ),
    ] {
        let mut fixture = Fixture::new();
        fixture.object.quantize_gain = quantize;
        let node = fixture.editor("gain", 0);
        let path = fixture.path("gain");
        let original = Value::F64(0.5);
        fixture.confirm(node);
        assert!(fixture.send(InputEvent::TextCommit("0.1".into())).consumed);
        fixture.assert_edits(
            node,
            path,
            ChangeSource::Keyboard,
            [
                (EditPhase::Begin, original.clone()),
                (EditPhase::Live, Value::F64(applied)),
            ],
        );
        assert!(
            fixture
                .tree
                .semantic_node(node)
                .unwrap()
                .description
                .is_none()
        );

        assert!(fixture.object.set_field("gain", Value::F64(external)));
        fixture.refresh();
        let semantics = fixture.tree.semantic_node(node).unwrap();
        assert!(
            semantics
                .description
                .unwrap()
                .contains("Value changed externally")
        );
        assert_eq!(semantics.numeric.unwrap().value, external);
        assert_eq!(fixture.tree.text_edit(node).unwrap().draft(), "0.1");
        fixture.assert_value("gain", &Value::F64(external));

        assert!(fixture.send(key(KeyCode::Escape)).consumed);
        assert_eq!(
            fixture.assert_edits(
                node,
                path,
                ChangeSource::Keyboard,
                [(EditPhase::Cancel, Value::F64(external))],
            ),
            [original]
        );
        fixture.assert_value("gain", &Value::F64(external));
        assert!(
            fixture
                .tree
                .semantic_node(node)
                .unwrap()
                .description
                .is_none()
        );
    }
}

#[test]
fn canceling_an_inspector_draft_preserves_external_changes_to_other_axes() {
    let mut fixture = Fixture::new();
    let node = fixture.editor("position", 1);
    let path = fixture.path("position");
    let original = Value::Vec3([3.0, 4.0, 5.0]);
    fixture.confirm(node);
    assert!(fixture.send(InputEvent::TextCommit("0.3".into())).consumed);
    fixture.assert_edits(
        node,
        path,
        ChangeSource::Keyboard,
        [
            (EditPhase::Begin, original.clone()),
            (EditPhase::Live, Value::Vec3([3.0, 0.3, 5.0])),
        ],
    );
    assert!(
        fixture
            .object
            .set_field("position", Value::Vec3([7.0, 0.3, 5.0]))
    );
    fixture.refresh();
    assert!(
        fixture
            .tree
            .semantic_node(node)
            .unwrap()
            .description
            .is_none()
    );

    assert!(fixture.send(key(KeyCode::Escape)).consumed);
    let restored = Value::Vec3([7.0, 4.0, 5.0]);
    assert_eq!(
        fixture.assert_edits(
            node,
            path,
            ChangeSource::Keyboard,
            [(EditPhase::Cancel, restored.clone())],
        ),
        [original]
    );
    fixture.assert_value("position", &restored);
}

#[test]
fn making_an_active_scrub_read_only_releases_capture_and_rolls_back_once() {
    for inherited in [false, true] {
        let mut fixture = Fixture::new();
        let (node, path, original, _) = fixture.scrub_position();
        assert_eq!(
            fixture
                .tree
                .pointer_capture(PointerId::Mouse)
                .unwrap()
                .target,
            node
        );
        let target = if inherited {
            fixture.inspector.root
        } else {
            node
        };
        fixture
            .tree
            .set_pseudo_state(target, PseudoState::READ_ONLY, true);
        assert!(fixture.tree.pointer_capture(PointerId::Mouse).is_none());
        assert_eq!(fixture.tree.take_pointer_lock_request(), Some(false));

        fixture.widgets.prune(&mut fixture.tree);
        assert_eq!(
            fixture.assert_edits(
                node,
                path,
                ChangeSource::Programmatic,
                [(EditPhase::Cancel, original.clone())],
            ),
            std::slice::from_ref(&original)
        );
        fixture.assert_value("position", &original);
        assert_eq!(fixture.tree.kind(node), Some(&NodeKind::Text("4".into())));
        assert!(!fixture.tree.is_text_editing(node));

        fixture
            .tree
            .set_pseudo_state(target, PseudoState::READ_ONLY, false);
        assert!(fixture.release_scrub().consumed);
        assert!(!fixture.tree.is_text_editing(node));
        assert!(fixture.drain().is_empty());
    }
}

#[test]
fn text_input_publishes_one_session_until_enter_blur_or_escape() {
    let blur_field = InputEvent::KeyDown {
        stroke: KeyStroke {
            physical_key: None,
            key: KeyCode::Tab,
            modifiers: Modifiers {
                shift: true,
                ..Default::default()
            },
        },
        repeat: false,
    };
    for (finish, phase) in [
        (key(KeyCode::Enter), EditPhase::Commit),
        (blur_field.clone(), EditPhase::Commit),
        (InputEvent::WindowFocus(false), EditPhase::Commit),
        (key(KeyCode::Escape), EditPhase::Cancel),
    ] {
        let mut fixture = Fixture::new();
        let node = fixture.editor("name", 0);
        let path = fixture.path("name");
        let original = Value::Str("起点".into());
        let first = Value::Str("终点".into());
        let last = Value::Str("终点😀".into());

        fixture.tree.set_focus(Some(node));
        assert!(fixture.tree.set_text_selection_utf16(node, [0, 2]));
        assert!(
            fixture
                .send(InputEvent::ImePreedit {
                    text: "zhong".into(),
                    selection_utf16: None,
                })
                .consumed
        );
        assert!(fixture.drain().is_empty());
        fixture.assert_value("name", &original);

        assert!(fixture.send(InputEvent::TextCommit("终点".into())).consumed);
        let baselines = fixture.assert_edits(
            node,
            path,
            ChangeSource::Keyboard,
            [
                (EditPhase::Begin, original.clone()),
                (EditPhase::Live, first.clone()),
            ],
        );
        assert_eq!(baselines, [original.clone(), original.clone()]);
        fixture.assert_value("name", &first);

        assert!(fixture.send(InputEvent::TextCommit("😀".into())).consumed);
        let [before] = fixture.assert_edits(
            node,
            path,
            ChangeSource::Keyboard,
            [(EditPhase::Live, last.clone())],
        );
        assert_eq!(before, original);
        fixture.assert_value("name", &last);

        let window_blur = matches!(finish, InputEvent::WindowFocus(false));
        assert!(fixture.send(finish).consumed);
        if window_blur {
            assert!(fixture.drain().is_empty());
            assert!(fixture.tree.is_text_editing(node));
            fixture.assert_value("name", &last);
            assert!(fixture.send(InputEvent::WindowFocus(true)).consumed);
            assert!(fixture.send(blur_field.clone()).consumed);
        }
        let retained = if phase == EditPhase::Cancel {
            &original
        } else {
            &last
        };
        let [before] = fixture.assert_edits(
            node,
            path,
            ChangeSource::Keyboard,
            [(phase, retained.clone())],
        );
        assert_eq!(before, original);
        fixture.assert_value("name", retained);
        assert!(!fixture.tree.is_text_editing(node));
        assert_eq!(
            fixture.tree.kind(node),
            Some(&NodeKind::Text(retained.as_str().unwrap().into()))
        );
        fixture.tree.set_focus(None);
        assert!(fixture.drain().is_empty());
    }
}

#[test]
fn shortcut_and_unfocused_escape_preserve_a_retained_numeric_conflict() {
    for active in [true, false] {
        let mut fixture = Fixture::new();
        let node = fixture.editor("gain", 0);
        fixture.confirm(node);
        assert!(fixture.send(InputEvent::TextCommit("1.2".into())).consumed);
        assert!(
            fixture
                .widgets
                .set_value(&mut fixture.tree, node, Value::F64(0.75))
        );
        if !active {
            let _ = fixture.send(InputEvent::WindowFocus(false));
        }
        fixture.tree.set_text_editing(node, false);
        assert_eq!(fixture.tree.focused(), Some(node));
        assert!(!fixture.tree.is_text_editing(node));

        let modifiers = if active {
            Modifiers::PRIMARY
        } else {
            Modifiers::default()
        };
        assert!(
            !fixture
                .send(InputEvent::KeyDown {
                    stroke: KeyStroke::logical(KeyCode::Escape, modifiers),
                    repeat: false,
                })
                .consumed
        );
        assert_eq!(fixture.tree.kind(node), Some(&NodeKind::Text("1.2".into())));
        assert!(
            fixture
                .tree
                .semantic_node(node)
                .unwrap()
                .description
                .unwrap()
                .contains("Value changed externally")
        );
        assert!(fixture.drain().is_empty());

        if !active {
            let _ = fixture.send(InputEvent::WindowFocus(true));
        }
        assert!(fixture.send(key(KeyCode::Escape)).consumed);
        assert_eq!(
            fixture.tree.kind(node),
            Some(&NodeKind::Text("0.75".into()))
        );
        assert!(
            fixture
                .tree
                .semantic_node(node)
                .unwrap()
                .description
                .is_none()
        );
        assert!(fixture.drain().is_empty());
    }
}

#[test]
fn rejected_rollback_commits_the_retained_value_in_the_same_transaction() {
    let mut fixture = Fixture::new();
    let (node, path, original, edited) = fixture.scrub_position();
    fixture.object.rejected_write = Some(("position", original.clone()));

    assert_eq!(fixture.send(key(KeyCode::Escape)).pointer_lock, Some(false));
    let [before] = fixture.assert_edits(
        node,
        path,
        ChangeSource::Mouse,
        [(EditPhase::Commit, edited.clone())],
    );
    assert_eq!(before, original);
    fixture.assert_value("position", &edited);
    assert_eq!(fixture.tree.kind(node), Some(&NodeKind::Text("9".into())));
    assert!(fixture.release_scrub().consumed);
    assert!(fixture.drain().is_empty());
}

#[test]
fn collapsing_a_category_closes_its_dropdown_layer() {
    let mut fixture = Fixture::new();
    let layer = fixture.open_menu(fixture.editor("mode", 0));
    let (header, content) = fixture.inspector.category_nodes("Transform").unwrap();
    assert!(
        fixture
            .tree
            .trigger(header, &fret_core::EventKind::Click, ChangeSource::Mouse)
    );
    assert!(fixture.drain().is_empty());
    assert_eq!(fixture.tree.style(content).unwrap().display, Display::None);
    assert!(!fixture.tree.layers().contains(layer));
}

#[test]
fn collapsing_a_category_cancels_its_number_transaction() {
    let mut fixture = Fixture::new();
    let (node, path, original, _) = fixture.scrub_position();
    let (header, content) = fixture.inspector.category_nodes("Transform").unwrap();
    assert!(
        fixture
            .tree
            .trigger(header, &fret_core::EventKind::Click, ChangeSource::Mouse)
    );
    let mut response = InputResponse::default();
    let mut edits = Vec::new();
    fixture.inspector.drain_actions(
        &mut fixture.tree,
        &mut fixture.store,
        &mut fixture.widgets,
        &mut fixture.object,
        &mut response,
        |action| edits.push(action),
    );
    assert_eq!(
        edits,
        [InspectorAction::Applied {
            action: UiAction::SetPath {
                source: node,
                path,
                mode: EditMode::Absolute(original.clone()),
                phase: EditPhase::Cancel,
                source_kind: ChangeSource::Programmatic,
            },
            before: original.clone(),
        }]
    );
    assert_eq!(response.pointer_lock, Some(false));
    fixture.assert_value("position", &original);
    assert_eq!(fixture.tree.style(content).unwrap().display, Display::None);
    assert!(fixture.tree.pointer_capture(PointerId::Mouse).is_none());
    let release = fixture.release_scrub();
    assert_eq!(release.pointer_lock, None);
    assert!(release.consumed);
    assert!(fixture.drain().is_empty());
}

#[test]
fn externally_replacing_a_number_cancels_its_edit_without_replacing_the_new_kind() {
    let mut fixture = Fixture::new();
    let (node, path, original, _) = fixture.scrub_position();
    fixture
        .tree
        .node_mut(node)
        .and_then(|mut node| node.set_kind(NodeKind::Box))
        .unwrap();
    let response = fixture.send(InputEvent::PointerMove {
        id: PointerId::Mouse,
        delta: [5.0, 0.0],
        point: [65.0, 10.0],
    });
    assert_eq!(response.pointer_lock, Some(false));
    fixture.assert_edits(
        node,
        path,
        ChangeSource::Programmatic,
        [(EditPhase::Cancel, original)],
    );
    assert_eq!(fixture.tree.kind(node), Some(&NodeKind::Box));
}

#[test]
fn forwards_an_edit_from_outside_the_inspector_on_the_same_path() {
    let mut fixture = Fixture::new();
    let source = fixture.tree.spawn(NodeKind::Box, NodeStyle::default());
    let action = UiAction::SetPath {
        source,
        path: fixture.path("position"),
        mode: EditMode::Absolute(Value::Vec3([0.0; 3])),
        phase: EditPhase::Commit,
        source_kind: ChangeSource::Programmatic,
    };
    fixture.tree.emit_action(action.clone());
    assert_eq!(fixture.drain(), [InspectorAction::Forward(action)]);
    fixture.assert_value("position", &Value::Vec3([3.0, 4.0, 5.0]));
}

#[test]
fn rejects_an_editable_local_path_at_mount_without_overwriting_it() {
    let (mut tree, mut store, mut widgets) = (UiTree::new(), DataStore::new(), Widgets::default());
    let object = Object::new();
    let path = store.path_with_origin("position", PathOrigin::Local);
    let local = Value::Vec3([9.0; 3]);
    assert!(store.set(path, local.clone()));
    let host = store.path("enabled");
    assert!(store.set(host, Value::Bool(true)));

    for result in [
        build_inspector(&mut tree, &mut store, &mut widgets, &object.schema()),
        BuiltInspector::from_reflect(&mut tree, &mut store, &mut widgets, &object),
    ] {
        assert!(matches!(result, Err(InspectorError::NonHostPath(name)) if name == "position"));
    }
    assert_eq!(store.find_path("position"), Some(path));
    assert_eq!(store.origin(path), Some(PathOrigin::Local));
    assert_eq!(store.get(path), Some(&local));
    assert_eq!(store.get(host), Some(&Value::Bool(true)));
}
