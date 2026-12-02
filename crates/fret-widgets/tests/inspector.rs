use fret_core::{
    ActiveInputDevice, ChangeSource, EditMode, EditPhase, InputEvent, InputResponse, NodeId,
    NodeKind, NodeStyle, PathId, PointerButton, PointerId, PseudoState, UiAction, UiTree,
    input::{KeyCode, KeyStroke, Modifiers},
    layout::{AvailableSpace, Display, LayoutPass, Length, Overflow, ViewportMetrics},
    text::TextLayoutCache,
    value::VectorChannel,
};
use fret_data::{
    DataStore, FieldKind, PathOrigin, UiBlueprint, UiReflect, UiSchema, UiValue as Value,
    asset::{AssetBytes, AssetUri, LoadOutcome, MemoryAssetProvider, PackageRoots, load_blueprint},
    fret_schema, parse_blueprint,
    reflect::{ReflectedWrite, map_entry_path},
};
use fret_render::{Color, Rect};
use fret_widgets::{
    BuiltInspector, EditHistory, InspectTarget, InspectorEdit, TargetId, build_inspector,
    primitives::{WidgetKind, Widgets},
    property_inspector::{
        CollectionEdit, Consensus, InspectorAction, InspectorError, InspectorReplayError,
    },
};
use std::{borrow::Cow, collections::HashMap, sync::OnceLock};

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
    fn schema(&self) -> Cow<'static, UiSchema> {
        static SCHEMA: OnceLock<UiSchema> = OnceLock::new();
        Cow::Borrowed(SCHEMA.get_or_init(|| fret_schema!("Entity";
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
        )))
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

impl InspectTarget for Object {
    fn resolve(&self, id: TargetId) -> Option<&dyn UiReflect> {
        (id == A).then_some(self)
    }

    fn resolve_mut(&mut self, id: TargetId) -> Option<&mut dyn UiReflect> {
        (id == A).then_some(self)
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
            assert!(matches!(action, UiAction::SetPath { source: actual, path: target,
                mode: EditMode::Absolute(result), phase: actual_phase, source_kind: kind, channel: None, .. }
                if actual == source && target == path && result == value && actual_phase == phase && kind == source_kind));
            before
        })
    }

    #[track_caller]
    fn assert_value(&self, name: &str, expected: &Value) {
        assert_eq!(self.object.get_field(name).as_ref(), Some(expected));
        assert_eq!(self.store.get(self.path(name)), Some(expected));
    }

    fn queue(&mut self, name: &str, axis: usize, phase: EditPhase, value: Value) {
        let source = self.editor(name, axis);
        let path = self.path(name);
        self.tree.emit_path_edit(
            source,
            path,
            EditMode::Absolute(value),
            phase,
            ChangeSource::Mouse,
        );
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
        let slop = self.tree.gesture_slop(PointerId::Mouse);
        let motion = self.send(InputEvent::PointerMove {
            id: PointerId::Mouse,
            delta: [slop, 0.0],
            point: [10.0 + slop, 10.0],
        });
        assert_eq!(motion.pointer_lock, Some(true));
        self.assert_edits(
            node,
            path,
            ChangeSource::Mouse,
            [(EditPhase::Begin, original.clone())],
        );
        self.assert_value("position", &original);
        self.send(InputEvent::PointerMove {
            id: PointerId::Mouse,
            delta: [50.0, 0.0],
            point: [60.0 + slop, 10.0],
        });
        let baselines = self.assert_edits(
            node,
            path,
            ChangeSource::Mouse,
            [(EditPhase::Live, edited.clone())],
        );
        assert_eq!(baselines, std::slice::from_ref(&original));
        self.assert_value("position", &edited);
        (node, path, original, edited)
    }

    fn release_scrub(&mut self) -> InputResponse {
        self.send(InputEvent::PointerUp {
            id: PointerId::Mouse,
            button: PointerButton::Primary,
            point: [60.0 + self.tree.gesture_slop(PointerId::Mouse), 10.0],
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
    assert_eq!(
        fixture.tree.style(serial).unwrap().focus_mode,
        fret_core::FocusMode::All
    );
    assert!(fixture.tree.is_text_selectable(serial));
    assert!(
        fixture
            .tree
            .pseudo_state(serial)
            .contains(PseudoState::READ_ONLY)
    );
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
    assert!(matches!(edits.as_slice(), [InspectorAction::Applied {
        action: UiAction::SetPath { source, path: target, mode: EditMode::Absolute(value), phase: EditPhase::Cancel,
            source_kind: ChangeSource::Programmatic, channel: None, .. }, before,
    }] if *source == node && *target == path && *value == original && *before == original));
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
        point: [75.0, 10.0],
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
        surface: fixture.tree.surface_origin(source),
        seat: fret_core::SeatId::PRIMARY,
        tx: fret_core::TransactionId(1),
        channel: None,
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

#[derive(Clone)]
struct SelectionObject {
    position: [f32; 3],
    bias: Option<f64>,
    weights: Vec<i64>,
    tint: Color,
    strength: Option<Value>,
    strength_keyframe: Option<Value>,
    writes: usize,
    reject_preflight: Option<Value>,
    reject_write: Option<Value>,
    reject_after_write: Option<Value>,
    position_read_only: bool,
    position_kind: Option<FieldKind>,
    strength_kind: Option<FieldKind>,
}

const WEIGHT_KEY: &str = "key\"with.dot";

fn map_path() -> smol_str::SmolStr {
    map_entry_path("overrides", WEIGHT_KEY)
}

fn weight_index(path: &str) -> Option<usize> {
    path.strip_prefix("weights[")?
        .strip_suffix(']')?
        .parse()
        .ok()
}

impl UiReflect for SelectionObject {
    fn schema(&self) -> Cow<'static, UiSchema> {
        static SCHEMA: OnceLock<UiSchema> = OnceLock::new();
        let schema = SCHEMA.get_or_init(|| {
            let mut transform = fret_schema!("Transform";
                "position" => "Position", FieldKind::Vec3 { drag_speed: 0.01 };
            );
            let position = &mut transform.fields[0];
            position.step = Some(0.01);
            position.precision = Some(2);
            position.unit = Some("m".into());
            position.tooltip = Some("World position".into());
            let settings = fret_schema!("Settings";
                "bias" => "Bias", FieldKind::Optional(Box::new(FieldKind::Float {
                    min: None, max: None, drag_speed: 0.01,
                }));
            );
            fret_schema!("SelectionObject";
                "transform" => "Transform", FieldKind::Record(transform), category = "Transform";
                "settings" => "Settings", FieldKind::Record(settings);
                "weights" => "Weight", FieldKind::List(Box::new(FieldKind::Int { min: None, max: None }));
                "overrides" => "Overrides", FieldKind::Map { key: Box::new(FieldKind::String),
                    value: Box::new(FieldKind::Int { min: None, max: None }) };
                "tint" => "Tint", FieldKind::Rgb;
                "mesh" => "Mesh", FieldKind::Asset { types: vec!["Mesh".into()] };
                "strength" => "Strength", FieldKind::Float { min: None, max: None, drag_speed: 0.1 };
            )
        });
        if !self.position_read_only && self.position_kind.is_none() && self.strength_kind.is_none()
        {
            return Cow::Borrowed(schema);
        }
        let mut schema = schema.clone();
        let FieldKind::Record(transform) = &mut schema.fields[0].kind else {
            unreachable!();
        };
        transform.fields[0].read_only = self.position_read_only;
        if let Some(kind) = &self.position_kind {
            transform.fields[0].kind = kind.clone();
        }
        if let Some(kind) = &self.strength_kind {
            schema
                .fields
                .iter_mut()
                .find(|field| field.path == "strength")
                .unwrap()
                .kind = kind.clone();
        }
        Cow::Owned(schema)
    }

    fn get_field(&self, path: &str) -> Option<Value> {
        Some(match path {
            "transform.position" => Value::Vec3(self.position),
            "settings.bias" => self.bias.map_or(Value::Null, Value::F64),
            "weights" => Value::List(self.weights.iter().copied().map(Value::I64).collect()),
            "tint" => Value::Color(self.tint),
            "mesh" => "stage-mesh".into(),
            "strength" => self.strength.clone().unwrap_or(Value::F64(1.0)),
            path if path == map_path() => Value::I64(3),
            path => Value::I64(*self.weights.get(weight_index(path)?)?),
        })
    }

    fn set_field(&mut self, path: &str, value: Value) -> bool {
        if self.reject_write.as_ref() == Some(&value) {
            return false;
        }
        let rejected = self.reject_after_write.as_ref() == Some(&value);
        match (path, value) {
            ("transform.position", Value::Vec3(value)) => self.position = value,
            ("settings.bias", Value::F64(value)) => self.bias = Some(value),
            ("tint", Value::Color(value)) => self.tint = value,
            ("strength", value @ Value::F64(_)) => self.strength = Some(value),
            ("weights", Value::List(values)) => {
                let Some(weights) = values.iter().map(Value::as_i64).collect::<Option<Vec<_>>>()
                else {
                    return false;
                };
                self.weights = weights;
            }
            (path, Value::I64(value)) => {
                let Some(weight) = weight_index(path).and_then(|index| self.weights.get_mut(index))
                else {
                    return false;
                };
                *weight = value;
            }
            _ => return false,
        }
        self.writes += 1;
        !rejected
    }

    fn allows_write(&self, _path: &str, write: ReflectedWrite<'_>) -> bool {
        !matches!(write, ReflectedWrite::SetField(value) if self.reject_preflight.as_ref() == Some(value))
    }

    fn read_only_reason(&self, path: &str) -> Option<smol_str::SmolStr> {
        (path == "overrides").then(|| "Inherited from the stage".into())
    }

    fn field_override(&self, path: &str) -> Option<Option<Value>> {
        (path == "strength").then(|| self.strength.clone())
    }

    fn set_field_override(&mut self, path: &str, value: Option<Value>) -> bool {
        if path != "strength" {
            return false;
        }
        self.strength = value;
        self.writes += 1;
        true
    }

    fn field_keyframe(&self, path: &str) -> Option<Option<Value>> {
        (path == "strength").then(|| self.strength_keyframe.clone())
    }

    fn set_field_keyframe(&mut self, path: &str, value: Option<Value>) -> bool {
        if path != "strength" {
            return false;
        }
        self.strength_keyframe = value;
        self.writes += 1;
        true
    }

    fn list_len(&self, path: &str) -> Option<usize> {
        (path == "weights").then_some(self.weights.len())
    }

    fn list_push_default(&mut self, path: &str) -> bool {
        if path != "weights" {
            return false;
        }
        self.weights.push(0);
        true
    }

    fn list_remove(&mut self, path: &str, index: usize) -> bool {
        if path != "weights" || index >= self.weights.len() {
            return false;
        }
        self.weights.remove(index);
        true
    }

    fn list_move(&mut self, path: &str, from: usize, to: usize) -> bool {
        if path != "weights" || from >= self.weights.len() || to >= self.weights.len() {
            return false;
        }
        let value = self.weights.remove(from);
        self.weights.insert(to, value);
        true
    }

    fn set_present(&mut self, path: &str, present: bool) -> bool {
        if path != "settings.bias" {
            return false;
        }
        self.bias = present.then(|| self.bias.unwrap_or_default());
        true
    }

    fn map_keys(&self, path: &str) -> Option<Vec<smol_str::SmolStr>> {
        (path == "overrides").then(|| vec![WEIGHT_KEY.into()])
    }
}

const A: TargetId = TargetId(3);
const B: TargetId = TargetId(29);
const C: TargetId = TargetId(101);
const D: TargetId = TargetId(250);
const AB: [TargetId; 2] = [A, B];
const CD: [TargetId; 2] = [C, D];
const POSITION: &str = "transform.position";
const ROW_SKIN: &[u8] =
    include_bytes!("../../../registries/fret-ui-studio/components/property_row.fret");
const STUDIO_LIGHT: &[u8] = include_bytes!("../../../registries/fret-ui-studio/themes/light.fret");

fn studio_skin() -> UiBlueprint {
    load_studio_skin(STUDIO_LIGHT, false)
}

fn load_studio_skin(theme: &'static [u8], numbers: bool) -> UiBlueprint {
    const SCRUB: &[u8] =
        include_bytes!("../../../registries/fret-ui-studio/components/scrub_number.fret");
    const VEC3: &[u8] =
        include_bytes!("../../../registries/fret-ui-studio/components/vec3_row.fret");
    let mut roots = PackageRoots::new();
    roots.insert("@fret-ui/studio").unwrap();
    let mut assets = MemoryAssetProvider::new(roots);
    let entry = "@fret-ui/studio/inspector-test.fret";
    let imports = if numbers {
        &b"import \"components/vec3_row.fret\"\nimport \"themes/test.fret\"\n"[..]
    } else {
        &b"import \"components/property_row.fret\"\nimport \"themes/test.fret\"\n"[..]
    };
    for (uri, source) in [
        ("@fret-ui/studio/components/property_row.fret", ROW_SKIN),
        ("@fret-ui/studio/components/scrub_number.fret", SCRUB),
        ("@fret-ui/studio/components/vec3_row.fret", VEC3),
        ("@fret-ui/studio/themes/test.fret", theme),
        (entry, imports),
    ] {
        assets.insert(uri, AssetBytes::Static(source)).unwrap();
    }
    let LoadOutcome::Ready(skin) =
        load_blueprint(&mut assets, &AssetUri::new(entry).unwrap()).unwrap()
    else {
        panic!("Studio assets should be ready");
    };
    skin
}

struct Document {
    objects: HashMap<TargetId, SelectionObject>,
    atomic_edits: Option<usize>,
}

impl Document {
    fn new() -> Self {
        let objects = [
            (A, [0.2, 2.0, 3.0], None, [1, 2], 0.25),
            (B, [0.6, 2.0, 4.0], Some(0.5), [3, 4], 0.75),
            (C, [12.0, 13.0, 14.0], None, [5, 6], 0.5),
            (D, [22.0, 23.0, 24.0], None, [7, 8], 1.0),
        ]
        .into_iter()
        .map(|(id, position, bias, weights, alpha)| {
            (
                id,
                SelectionObject {
                    position,
                    bias,
                    weights: weights.to_vec(),
                    tint: Color::from_linear(0.25, 0.5, 0.75, alpha),
                    strength: Some(Value::F64(f64::from(alpha) + 1.0)),
                    strength_keyframe: None,
                    writes: 0,
                    reject_preflight: None,
                    reject_write: None,
                    reject_after_write: None,
                    position_read_only: false,
                    position_kind: None,
                    strength_kind: None,
                },
            )
        })
        .collect();
        Self {
            objects,
            atomic_edits: None,
        }
    }

    fn get(&self, id: TargetId) -> &SelectionObject {
        &self.objects[&id]
    }

    fn get_mut(&mut self, id: TargetId) -> &mut SelectionObject {
        self.objects.get_mut(&id).unwrap()
    }

    fn positions(&self, ids: [TargetId; 2]) -> [[f32; 3]; 2] {
        ids.map(|id| self.get(id).position)
    }
}

impl InspectTarget for Document {
    fn resolve(&self, id: TargetId) -> Option<&dyn UiReflect> {
        self.objects.get(&id).map(|object| object as &dyn UiReflect)
    }

    fn resolve_mut(&mut self, id: TargetId) -> Option<&mut dyn UiReflect> {
        self.objects
            .get_mut(&id)
            .map(|object| object as &mut dyn UiReflect)
    }

    fn with_atomic_edit(
        &mut self,
        apply: &mut dyn FnMut(&mut dyn InspectTarget) -> Result<(), InspectorReplayError>,
    ) -> Option<Result<(), InspectorReplayError>> {
        *self.atomic_edits.as_mut()? += 1;
        let snapshot = self.objects.clone();
        let result = apply(self);
        if result.is_err() {
            self.objects = snapshot;
        }
        Some(result)
    }
}

struct SelectionFixture {
    tree: UiTree,
    store: DataStore,
    widgets: Widgets,
    inspector: BuiltInspector,
    history: EditHistory<InspectorEdit>,
    document: Document,
}

impl SelectionFixture {
    fn new() -> Self {
        let (mut tree, mut store, mut widgets) =
            (UiTree::new(), DataStore::new(), Widgets::default());
        let document = Document::new();
        let inspector = BuiltInspector::from_targets(
            &mut tree,
            &mut store,
            &mut widgets,
            &document,
            &AB,
            studio_skin(),
        )
        .unwrap();
        Self {
            tree,
            store,
            widgets,
            inspector,
            history: EditHistory::default(),
            document,
        }
    }

    fn send(&mut self, event: InputEvent) -> InputResponse {
        let mut response = self.dispatch(event);
        self.drain(&mut response).unwrap();
        response
    }

    fn dispatch(&mut self, event: InputEvent) -> InputResponse {
        let mut response = self.widgets.dispatch(
            &mut self.tree,
            self.inspector.root,
            event.clone(),
            Default::default(),
        );
        self.inspector
            .resize_labels(&mut self.tree, &mut self.store, &event, &mut response)
            .unwrap();
        response
    }

    fn drain(
        &mut self,
        response: &mut InputResponse,
    ) -> Result<Vec<InspectorAction>, InspectorError> {
        self.inspector.drain_target_actions(
            &mut self.tree,
            &mut self.store,
            &mut self.widgets,
            &mut self.document,
            &mut self.history,
            response,
        )
    }

    fn layout(&mut self) {
        self.tree
            .layout(LayoutPass::new(ViewportMetrics::new([720.0, 480.0])));
        self.widgets.sync_layout(&mut self.tree);
    }

    fn center(&self, node: NodeId) -> [f32; 2] {
        let rect = self.tree.box_model(node).unwrap().border;
        [rect.x + rect.width / 2.0, rect.y + rect.height / 2.0]
    }

    fn click(&mut self, node: NodeId) {
        self.layout();
        let point = self.center(node);
        assert_eq!(
            self.send(InputEvent::PointerDown {
                id: PointerId::Mouse,
                button: PointerButton::Primary,
                point
            })
            .target,
            Some(node)
        );
        self.send(InputEvent::PointerUp {
            id: PointerId::Mouse,
            button: PointerButton::Primary,
            point,
        });
    }

    fn editor(&self, field: &str, channel: Option<VectorChannel>) -> NodeId {
        self.inspector.editor_node(field, channel).unwrap()
    }

    fn axis(&self) -> NodeId {
        self.editor(POSITION, Some(VectorChannel::X))
    }

    fn row(&self, path: &str) -> NodeId {
        self.inspector
            .field_nodes
            .iter()
            .find(|(key, _)| key == path)
            .unwrap()
            .1
    }

    fn start_scrub(&mut self, node: NodeId) -> [f32; 2] {
        self.layout();
        let [x, y] = self.center(node);
        let pressed = self.send(InputEvent::PointerDown {
            id: PointerId::Mouse,
            button: PointerButton::Primary,
            point: [x, y],
        });
        assert_eq!(pressed.target, Some(node));
        let slop = self.tree.gesture_slop(PointerId::Mouse);
        let motion = self.send(InputEvent::PointerMove {
            id: PointerId::Mouse,
            delta: [slop, 0.0],
            point: [x + slop, y],
        });
        assert_eq!(motion.pointer_lock, Some(true));
        [x + slop, y]
    }

    fn scrub_by(&mut self, [x, y]: [f32; 2], dx: f32) -> [f32; 2] {
        let point = [x + dx, y];
        self.send(InputEvent::PointerMove {
            id: PointerId::Mouse,
            delta: [dx, 0.0],
            point,
        });
        point
    }

    fn scrub(&mut self) -> [f32; 2] {
        let point = self.start_scrub(self.axis());
        self.scrub_by(point, 10.0)
    }

    fn release(&mut self, point: [f32; 2]) {
        self.send(InputEvent::PointerUp {
            id: PointerId::Mouse,
            button: PointerButton::Primary,
            point,
        });
    }

    fn refresh(&mut self) {
        self.inspector
            .refresh_targets(
                &mut self.tree,
                &mut self.store,
                &mut self.widgets,
                &self.document,
            )
            .unwrap();
    }

    fn select(&mut self, ids: [TargetId; 2]) {
        self.inspector
            .set_selection(
                &mut self.tree,
                &mut self.store,
                &mut self.widgets,
                &mut self.document,
                &mut self.history,
                &ids,
            )
            .unwrap();
    }

    fn close(&mut self) {
        self.inspector
            .close_targets(
                &mut self.tree,
                &mut self.store,
                &mut self.widgets,
                &mut self.document,
            )
            .unwrap();
    }

    fn undo(&mut self) -> bool {
        let applied = self
            .history
            .undo(|edits| InspectorEdit::undo(edits, &mut self.document));
        if applied {
            self.refresh();
        }
        applied
    }

    fn redo(&mut self) -> bool {
        let applied = self
            .history
            .redo(|edits| InspectorEdit::redo(edits, &mut self.document));
        if applied {
            self.refresh();
        }
        applied
    }

    fn queue_commit(&mut self, field: &str, channel: Option<VectorChannel>, value: Value) {
        let editor = self.editor(field, channel);
        let axis = channel.map_or(0, VectorChannel::index);
        let path = self.inspector.axis_path(field, axis).unwrap();
        self.tree.emit_path_edit(
            editor,
            path,
            EditMode::Absolute(value),
            EditPhase::Commit,
            ChangeSource::Programmatic,
        );
    }

    fn collection(&mut self, path: &str, edit: CollectionEdit) -> bool {
        self.inspector
            .edit_collection(
                &mut self.tree,
                &mut self.store,
                &mut self.widgets,
                &mut self.document,
                &mut self.history,
                path,
                edit,
            )
            .unwrap()
    }
}

#[test]
fn multi_selection_scrubs_per_axis_restores_each_baseline_and_groups_history() {
    let mut fixture = SelectionFixture::new();
    let initial = fixture.document.positions(AB);
    for (channel, expected, value) in [
        (VectorChannel::X, Consensus::Mixed, Value::Null),
        (
            VectorChannel::Y,
            Consensus::Same(Value::F64(2.0)),
            Value::F64(2.0),
        ),
    ] {
        assert_eq!(
            fixture
                .inspector
                .consensus(&fixture.document, POSITION, Some(channel)),
            Some(expected)
        );
        assert_eq!(
            fixture.store.get(
                fixture
                    .inspector
                    .axis_path(POSITION, channel.index())
                    .unwrap()
            ),
            Some(&value)
        );
    }
    let axis = fixture.axis();
    assert_eq!(fixture.widgets.kind(axis), Some(WidgetKind::DragNumber));
    assert!(matches!(fixture.tree.kind(axis), Some(NodeKind::Text(text)) if text == "—"));
    let release = fixture.scrub();
    let moved = fixture.document.positions(AB);
    let delta = moved[0][0] - initial[0][0];
    assert!(delta > 0.0);
    for (before, after) in initial.iter().zip(moved) {
        assert!((after[0] - before[0] - delta).abs() < 1e-6);
        assert_eq!(&after[1..], &before[1..]);
    }
    fixture.document.get_mut(A).position[2] = 42.0;
    assert_eq!(fixture.send(key(KeyCode::Escape)).pointer_lock, Some(false));
    let baseline = [[0.2, 2.0, 42.0], initial[1]];
    assert_eq!(fixture.document.positions(AB), baseline);
    assert_eq!(fixture.history.undo_len(), 0);
    fixture.release(release);
    let release = fixture.scrub();
    fixture.release(release);
    let committed = fixture.document.positions(AB);
    assert_eq!(fixture.history.undo_label(), Some("Edit Position"));
    assert_eq!(fixture.history.undo_len(), 1);
    assert!(fixture.undo());
    assert_eq!(fixture.document.positions(AB), baseline);
    assert!(fixture.redo());
    assert_eq!(fixture.document.positions(AB), committed);
}

#[test]
fn multi_selection_typing_converges_without_losing_the_draft_or_its_baselines() {
    let mut fixture = SelectionFixture::new();
    let initial = fixture.document.positions(AB);
    let axis = fixture.axis();
    fixture.layout();
    for terminal in [KeyCode::Escape, KeyCode::Enter] {
        fixture.tree.set_focus(Some(axis));
        assert!(
            fixture
                .send(InputEvent::Confirm {
                    seat: fret_core::SeatId::PRIMARY,
                    device: ActiveInputDevice::Gamepad
                })
                .consumed
        );
        assert!(fixture.send(InputEvent::TextCommit("0.42".into())).consumed);
        fixture.refresh();
        assert_eq!(fixture.tree.text_edit(axis).unwrap().draft(), "0.42");
        assert_eq!(
            fixture.document.positions(AB).map(|position| position[0]),
            [0.42; 2]
        );
        let cancelled = terminal == KeyCode::Escape;
        assert!(fixture.send(key(terminal)).consumed);
        if cancelled {
            assert_eq!(fixture.document.positions(AB), initial);
            assert_eq!(fixture.history.undo_len(), 0);
        }
    }
    assert_eq!(
        fixture.document.positions(AB).map(|position| position[0]),
        [0.42; 2]
    );
    assert_eq!(fixture.history.undo_len(), 1);
    assert!(matches!(fixture.tree.kind(axis), Some(NodeKind::Text(text)) if text == "0.42 m"));
    assert!(fixture.undo());
    assert_eq!(fixture.document.positions(AB), initial);
}

#[test]
fn recursive_collections_preserve_unrelated_editors_and_undo_structural_changes() {
    let mut fixture = SelectionFixture::new();
    let position = fixture.axis();
    let path = fixture.inspector.field_path("settings.bias?").unwrap();
    assert_eq!(fixture.store.get(path), Some(&Value::Null));
    assert!(fixture.inspector.field_path("settings.bias").is_none());
    assert!(fixture.inspector.field_path(&map_path()).is_some());
    for (path, edit) in [
        ("settings.bias", CollectionEdit::SetPresent(true)),
        ("weights", CollectionEdit::ListPushDefault),
        ("weights", CollectionEdit::ListMove { from: 2, to: 0 }),
        ("weights", CollectionEdit::ListRemove(1)),
    ] {
        assert!(fixture.collection(path, edit));
        assert_eq!(fixture.axis(), position);
    }
    assert_eq!(fixture.document.get(A).bias, Some(0.0));
    assert_eq!(fixture.document.get(B).bias, Some(0.5));
    assert_eq!(fixture.document.get(A).weights, [0, 2]);
    assert_eq!(fixture.document.get(B).weights, [0, 4]);
    assert!(fixture.inspector.field_path("settings.bias").is_some());
    assert!(fixture.inspector.field_path("weights[2]").is_none());
    for _ in 0..4 {
        assert!(fixture.undo());
    }
    assert_eq!(fixture.document.get(A).bias, None);
    assert_eq!(fixture.document.get(A).weights, [1, 2]);
    assert_eq!(fixture.document.get(B).bias, Some(0.5));
    assert_eq!(fixture.document.get(B).weights, [3, 4]);
    assert!(fixture.inspector.field_path("settings.bias").is_none());
    assert_eq!(fixture.axis(), position);
    assert!(fixture.redo());
    assert_eq!(fixture.document.get(A).bias, Some(0.0));
    assert!(fixture.inspector.field_path("settings.bias").is_some());
}

#[test]
fn official_row_defaults_to_the_original_label_and_hides_the_mixed_badge() {
    let mut skin = studio_skin();
    skin.declarations.extend(
        parse_blueprint(
            r#"template DefaultRow {
                use PropertyRow label_width=112 {
                    slot control { text_input id=editor labelled-by="{label_ref}"; }
                }
            }"#,
        )
        .unwrap()
        .declarations,
    );
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mount = skin
        .compile(fret_widgets::WIDGET_TAGS)
        .unwrap()
        .mount(&mut tree, &mut store, "DefaultRow", Default::default())
        .unwrap();
    let label = tree.find_by_key(mount.root(), "property-label").unwrap();
    let label_column = tree.find_by_key(mount.root(), "label-column").unwrap();
    let control = tree.find_by_key(mount.root(), "editor").unwrap();
    assert_eq!(tree.kind(label), Some(&NodeKind::Text("Property".into())));
    assert_eq!(tree.parent(label), Some(label_column));
    assert_eq!(tree.style(label_column).unwrap().width, Length::Px(112.0));
    assert_eq!(
        tree.semantic_node(control).unwrap().labelled_by,
        Some(label_column)
    );
    assert!(tree.find_by_key(mount.root(), "mixed").is_none());
}

#[test]
fn official_row_divider_moves_every_authored_editor_by_twenty_four_pixels() {
    let mut fixture = SelectionFixture::new();
    let axis = fixture.axis();
    let row = fixture.row(POSITION);
    assert_eq!(fixture.tree.key(row), Some("property"));
    let label = fixture.tree.find_by_key(row, "property-label").unwrap();
    let label_column = fixture.tree.find_by_key(row, "label-column").unwrap();
    assert!(matches!(fixture.tree.kind(label), Some(NodeKind::Text(text)) if text == "Position"));
    assert_eq!(
        fixture.tree.semantic_node(axis).unwrap().labelled_by,
        Some(label_column)
    );
    assert_eq!(
        fixture
            .tree
            .semantic_node(axis)
            .unwrap()
            .description
            .as_deref(),
        Some("World position")
    );
    assert!(fixture.tree.find_by_key(row, "mixed").is_some());
    let read_only = fixture.editor(&map_path(), None);
    assert_eq!(
        fixture.tree.style(read_only).unwrap().focus_mode,
        fret_core::FocusMode::All
    );
    assert!(fixture.tree.is_text_selectable(read_only));
    let reason = fixture
        .tree
        .find_by_key(fixture.row(&map_path()), "property-reason")
        .unwrap();
    assert!(
        matches!(fixture.tree.kind(reason), Some(NodeKind::Text(text)) if text == "Inherited from the stage")
    );
    assert_eq!(
        fixture.tree.semantic_node(read_only).unwrap().described_by,
        Some(reason)
    );
    let group = fixture
        .tree
        .find_by_key(fixture.inspector.root, "group-label")
        .unwrap();
    assert!(matches!(fixture.tree.kind(group), Some(NodeKind::Text(text)) if text == "Transform"));

    let width = fixture.inspector.label_width_path().unwrap();
    let path_name = fixture.store.resolve_path(width).unwrap().to_owned();
    assert_eq!(fixture.store.get(width), Some(&Value::F64(112.0)));
    let fields = fixture
        .inspector
        .field_nodes
        .iter()
        .flat_map(|(field, _)| {
            fixture
                .inspector
                .editor_nodes(fixture.inspector.field_path(field).unwrap())
                .iter()
                .copied()
        })
        .collect::<Vec<_>>();
    fixture.layout();
    let origins = fields
        .iter()
        .map(|&field| fixture.tree.box_model(field).unwrap().border.x)
        .collect::<Vec<_>>();
    let divider = fixture.inspector.label_divider().unwrap();
    let header = fixture.tree.parent(divider).unwrap();
    let [property, hairline, value] = fixture.tree.children(header) else {
        panic!("expected two headings separated by the label divider");
    };
    assert_eq!(*hairline, divider);
    assert_eq!(
        fixture.tree.kind(*property),
        Some(&NodeKind::Text("PROPERTY".into()))
    );
    assert_eq!(
        fixture.tree.kind(*value),
        Some(&NodeKind::Text("VALUE".into()))
    );
    assert_eq!(fixture.tree.box_model(header).unwrap().border.height, 22.0);
    let [x, y] = fixture.center(divider);
    let press = fixture.send(InputEvent::PointerDown {
        id: PointerId::Mouse,
        button: PointerButton::Primary,
        point: [x, y],
    });
    assert_eq!(press.target, Some(divider));
    assert!(press.consumed);
    fixture.send(InputEvent::PointerMove {
        id: PointerId::Mouse,
        delta: [24.0, 0.0],
        point: [x + 24.0, y],
    });
    fixture.release([x + 24.0, y]);
    fixture.layout();
    assert_eq!(fixture.store.get(width), Some(&Value::F64(136.0)));
    assert_eq!(
        fixture.tree.style(label_column).unwrap().width,
        Length::Px(136.0)
    );
    for (field, before) in fields.into_iter().zip(origins) {
        assert_eq!(
            fixture.tree.box_model(field).unwrap().border.x - before,
            24.0
        );
    }
    let field = fixture.inspector.field_path(POSITION).unwrap();
    fixture.close();
    assert!(fixture.store.find_path(&path_name).is_none());
    assert!(fixture.store.get(field).is_none());
}

#[test]
fn narrow_inspector_divider_reverses_immediately_from_the_rendered_width_and_cap() {
    let mut fixture = SelectionFixture::new();
    fixture
        .tree
        .layout(LayoutPass::new(ViewportMetrics::new([200.0, 480.0])));
    let width = fixture.inspector.label_width_path().unwrap();
    let divider = fixture.inspector.label_divider().unwrap();
    let track = fixture.tree.parent(divider).unwrap();
    let heading = fixture
        .tree
        .find_by_key(track, "inspector-label-heading")
        .unwrap();
    let rendered = f64::from(fixture.tree.local_bounds(heading).unwrap().width);
    let cap = f64::from(fixture.tree.content_bounds(track).unwrap().width) * 0.44;
    assert!((rendered - cap).abs() < 0.6);
    assert!(fixture.store.get(width).unwrap().as_f64().unwrap() > cap);

    let pointer = PointerId::Mouse;
    let [x, y] = fixture.center(divider);
    let press = fixture.send(InputEvent::PointerDown {
        id: pointer,
        button: PointerButton::Primary,
        point: [x, y],
    });
    assert_eq!(press.target, Some(divider));
    assert!(press.consumed);

    let mut x = x;
    for (delta, expected) in [
        (-6.0, rendered.min(cap) - 6.0),
        (200.0, cap),
        (-8.0, cap - 8.0),
        (-200.0, 48.0),
    ] {
        x += delta;
        assert!(
            fixture
                .send(InputEvent::PointerMove {
                    id: pointer,
                    delta: [delta, 0.0],
                    point: [x, y],
                })
                .consumed
        );
        let stored = fixture.store.get(width).unwrap().as_f64().unwrap();
        assert!((stored - expected).abs() < 0.01, "{stored} != {expected}");
    }
    fixture.release([x, y]);
}

#[test]
fn studio_selection_fits_rgba_ink_and_themed_editors_in_narrow_columns() {
    const DARK: &[u8] = include_bytes!("../../../registries/fret-ui-studio/themes/dark.fret");
    const HIGH_CONTRAST: &[u8] =
        include_bytes!("../../../registries/fret-ui-studio/themes/high-contrast.fret");
    let mut text = TextLayoutCache::new();
    let font = include_bytes!("../../../kits/fret-test/tests/fixtures/FiraMono-subset.ttf");
    assert_eq!(text.register_font_bytes(font), 1);
    let mono_family = smol_str::SmolStr::new_inline("Fira Mono");
    for (theme, primary, input) in [
        (DARK, [230, 234, 240], [18, 21, 26]),
        (STUDIO_LIGHT, [24, 27, 32], [255, 255, 255]),
        (HIGH_CONTRAST, [255, 255, 255], [11, 14, 19]),
    ] {
        let (mut tree, mut store, mut widgets) =
            (UiTree::new(), DataStore::new(), Widgets::default());
        let mut object = Object::new();
        object.values.insert("gain", Value::F64(0.4090000000000001));
        object.values.insert(
            "tint",
            Value::Color(Color::from_linear(0.66538733, 0.06662595, 0.0632, 1.0)),
        );
        let inspector = BuiltInspector::from_targets(
            &mut tree,
            &mut store,
            &mut widgets,
            &object,
            &[A],
            load_studio_skin(theme, true),
        )
        .unwrap();
        let editor = |field, channel| inspector.editor_node(field, channel).unwrap();
        let row = |field: &str| {
            inspector
                .field_nodes
                .iter()
                .find(|(key, _)| key == field)
                .unwrap()
                .1
        };
        let opaque = |[red, green, blue]: [u8; 3]| Color::from_srgb8(red, green, blue, 255);
        let tint_row = row("tint");
        let tint_control = tree.find_by_key(tint_row, "control").unwrap();
        let swatch = tree.find_by_key(tint_row, "color-swatch").unwrap();
        let gain = editor("gain", None);
        let fill = tree.find_by_key(row("gain"), "fill").unwrap();
        assert_eq!(tree.kind(gain), Some(&NodeKind::Text("0.41".into())));
        assert_eq!(tree.style(fill).unwrap().width, Length::Percent(40.9));
        let serial = editor("serial", None);
        assert_eq!(tree.style(serial).unwrap().text_color, opaque(primary));
        assert!(tree.style(serial).unwrap().clip_children);
        for field in ["enabled", "name", "mode"] {
            let control = editor(field, None);
            assert_eq!(tree.style(control).unwrap().background, opaque(input));
        }
        for surface_width in [368.0, 220.0] {
            tree.layout(
                LayoutPass::new(ViewportMetrics::new([surface_width, 600.0]))
                    .with_text(&mut text, 1.0),
            );
            let control = tree.box_model(tint_control).unwrap().content;
            let mut occupied = vec![tree.box_model(swatch).unwrap().border];
            let mut y_positions = Vec::new();
            for (channel, label) in [
                (VectorChannel::X, "0.67"),
                (VectorChannel::Y, "0.07"),
                (VectorChannel::Z, "0.06"),
                (VectorChannel::W, "1.00"),
            ] {
                let node = editor("tint", Some(channel));
                let style = tree.style(node).unwrap();
                let typography = tree.text_style(node).unwrap();
                assert_eq!(tree.kind(node), Some(&NodeKind::Text(label.into())));
                assert_eq!(style.overflow_x, Overflow::Clip);
                assert_eq!(style.text_color, opaque(primary));
                assert_eq!(typography.font_family.as_str(), "ui-monospace, monospace");
                assert!(typography.tabular_nums);
                let frame = tree.parent(node).unwrap();
                let bounds = tree.box_model(frame).unwrap().border;
                assert!(tree.style(frame).unwrap().clip_children);
                assert_eq!(tree.style(frame).unwrap().background, opaque(input));
                assert!(
                    occupied
                        .iter()
                        .all(|area| area.intersection(bounds).is_none())
                );
                occupied.push(bounds);
                y_positions.push(bounds.y.to_bits());
                let mut font_style = typography.resolve(tree.root_direction(), None, 16.0);
                font_style.font_family = &mono_family;
                let (ink, _) = text.measure_intrinsic(
                    (tree.id(), node),
                    label,
                    font_style,
                    AvailableSpace::MaxContent,
                    1.0,
                );
                let room = tree.box_model(node).unwrap().content.width;
                assert!(
                    ink > 25.0 && ink <= room,
                    "{label} at {surface_width}: {ink} > {room}"
                );
            }
            assert!(occupied.into_iter().all(|rect| {
                control.contains(rect.x, rect.y)
                    && control.contains(rect.x + rect.width, rect.y + rect.height)
            }));
            y_positions.dedup();
            assert_eq!(
                y_positions.len(),
                if surface_width == 368.0 { 1 } else { 2 }
            );
        }
    }
}

#[test]
fn studio_color_swatch_forwards_the_field_path_without_editing_channels() {
    let mut fixture = SelectionFixture::new();
    let action_name = "inspector.edit_color";
    assert!(
        fixture
            .inspector
            .set_color_swatch_action(&mut fixture.store, Some(action_name))
    );
    fixture
        .inspector
        .refresh_targets(
            &mut fixture.tree,
            &mut fixture.store,
            &mut fixture.widgets,
            &fixture.document,
        )
        .unwrap();
    fixture.layout();
    let row = fixture.row("tint");
    let swatch = fixture.tree.find_by_key(row, "color-swatch").unwrap();
    let point = fixture.center(swatch);
    let button = PointerButton::Primary;
    let pointer = PointerId::Mouse;
    let press = fixture.dispatch(InputEvent::PointerDown {
        id: pointer,
        button,
        point,
    });
    assert_eq!(press.target, Some(swatch));
    let mut release = fixture.dispatch(InputEvent::PointerUp {
        id: pointer,
        button,
        point,
    });
    let actions = fixture.drain(&mut release).unwrap();
    assert!(matches!(actions.as_slice(),
        [InspectorAction::Forward(UiAction::Trigger { source, action, payload: Some(payload), .. })]
            if *source == swatch
                && fixture.store.action_interner().resolve(*action) == Some(action_name)
                && payload.as_str() == Some("tint")
    ));
    assert_eq!(fixture.history.undo_len(), 0);
}

#[test]
fn studio_color_swatch_rejects_a_foreign_store_with_a_colliding_path_id() {
    let mut fixture = SelectionFixture::new();
    let mut foreign = SelectionFixture::new();
    let swatch_path = |fixture: &mut SelectionFixture| {
        let name = fixture
            .inspector
            .skin_mount()
            .unwrap()
            .namespace()
            .qualify("color_swatch_action");
        fixture.store.find_path(&name).unwrap()
    };
    let path = swatch_path(&mut fixture);
    assert_eq!(path, swatch_path(&mut foreign));
    let original = Value::from("foreign.original");
    assert!(foreign.store.set(path, original.clone()));
    assert!(
        !fixture
            .inspector
            .set_color_swatch_action(&mut foreign.store, Some("inspector.edit_color"))
    );
    assert!(
        !fixture
            .inspector
            .set_color_swatch_action(&mut foreign.store, None)
    );
    assert_eq!(foreign.store.get(path), Some(&original));
    assert_eq!(fixture.store.get(path), Some(&Value::Null));
}

#[test]
fn document_replays_only_captured_ids_after_reselection_and_view_destruction() {
    let mut fixture = SelectionFixture::new();
    let ab = fixture.document.positions(AB);
    let cd = fixture.document.positions(CD);
    let release = fixture.scrub();
    fixture.release(release);
    let edited = fixture.document.positions(AB);
    assert_ne!(edited, ab);
    fixture.select(CD);
    fixture.close();
    let SelectionFixture {
        mut document,
        mut history,
        inspector,
        ..
    } = fixture;
    drop(inspector);
    assert!(history.undo(|edits| InspectorEdit::undo(edits, &mut document)));
    assert_eq!(document.positions(AB), ab);
    assert_eq!(document.positions(CD), cd);
    assert!(history.redo(|edits| InspectorEdit::redo(edits, &mut document)));
    assert_eq!(document.positions(AB), edited);
    assert_eq!(document.positions(CD), cd);
}

#[test]
fn deleted_target_causes_zero_writes_and_keeps_the_document_cursor() {
    let mut fixture = SelectionFixture::new();
    let release = fixture.scrub();
    fixture.release(release);
    fixture.document.objects.remove(&A);
    let writes = fixture.document.get(B).writes;
    let moved = fixture.document.get(B).position;
    let cursor = fixture.history.cursor();
    let version = fixture.history.version();
    assert!(
        !fixture
            .history
            .undo(|edits| InspectorEdit::undo(edits, &mut fixture.document))
    );
    assert_eq!(fixture.history.cursor(), cursor);
    assert_eq!(fixture.history.version(), version);
    assert_eq!(fixture.document.get(B).position, moved);
    assert_eq!(fixture.document.get(B).writes, writes);
}

#[test]
fn undo_restores_inheritance_at_the_saved_revision() {
    let mut fixture = SelectionFixture::new();
    let reset = fixture
        .tree
        .find_by_key(fixture.row("strength"), "reset")
        .unwrap();
    fixture.click(reset);
    fixture.history.mark_saved();

    fixture.queue_commit("strength", None, Value::F64(2.0));
    fixture.drain(&mut InputResponse::default()).unwrap();
    assert!(fixture.history.is_dirty());
    for id in AB {
        assert_eq!(
            fixture.document.get(id).field_override("strength"),
            Some(Some(Value::F64(2.0)))
        );
    }

    assert!(fixture.undo());
    assert!(!fixture.history.is_dirty());
    for id in AB {
        assert_eq!(
            fixture.document.get(id).get_field("strength"),
            Some(Value::F64(1.0))
        );
        assert_eq!(
            fixture.document.get(id).field_override("strength"),
            Some(None)
        );
    }
    assert!(fixture.redo());
    for id in AB {
        assert_eq!(
            fixture.document.get(id).field_override("strength"),
            Some(Some(Value::F64(2.0)))
        );
    }
}

#[test]
fn escape_restores_each_targets_inheritance_or_exact_override() {
    let mut fixture = SelectionFixture::new();
    fixture.document.get_mut(A).strength = None;
    fixture.document.get_mut(B).strength = Some(Value::F64(1.0));
    let b_override = fixture.document.get(B).strength.clone();
    fixture.refresh();

    let editor = fixture.editor("strength", None);
    fixture.layout();
    fixture.tree.set_focus(Some(editor));
    assert!(
        fixture
            .send(InputEvent::Confirm {
                seat: fret_core::SeatId::PRIMARY,
                device: ActiveInputDevice::Gamepad,
            })
            .consumed
    );
    assert!(fixture.send(InputEvent::TextCommit("2".into())).consumed);
    assert!(fixture.document.get(A).strength.is_some());
    assert_ne!(fixture.document.get(B).strength, b_override);
    assert!(fixture.send(key(KeyCode::Escape)).consumed);

    assert_eq!(
        fixture.document.get(A).get_field("strength"),
        Some(Value::F64(1.0))
    );
    assert_eq!(
        fixture.document.get(A).field_override("strength"),
        Some(None)
    );
    assert_eq!(
        fixture.document.get(B).field_override("strength"),
        Some(b_override)
    );
    assert_eq!(fixture.history.undo_len(), 0);
    assert!(!fixture.history.is_dirty());
}

#[test]
fn escape_after_scrubbing_inherited_targets_removes_the_preview_overrides() {
    let mut fixture = SelectionFixture::new();
    for id in AB {
        fixture.document.get_mut(id).strength = None;
    }
    fixture.refresh();

    let point = fixture.start_scrub(fixture.editor("strength", None));
    fixture.scrub_by(point, 10.0);
    assert!(
        AB.into_iter()
            .all(|id| fixture.document.get(id).strength.is_some())
    );
    assert_eq!(fixture.send(key(KeyCode::Escape)).pointer_lock, Some(false));
    for id in AB {
        assert_eq!(
            fixture.document.get(id).get_field("strength"),
            Some(Value::F64(1.0))
        );
        assert_eq!(
            fixture.document.get(id).field_override("strength"),
            Some(None)
        );
    }
    assert_eq!(fixture.history.undo_len(), 0);
}

#[test]
fn replay_preflight_rejects_read_only_incompatible_and_custom_writes_before_any_other_write() {
    let mut fixture = SelectionFixture::new();
    let initial = fixture.document.positions(AB);
    fixture.queue_commit(POSITION, Some(VectorChannel::X), Value::F64(0.42));
    fixture.drain(&mut InputResponse::default()).unwrap();
    let edited = fixture.document.positions(AB);
    let writes = fixture.document.get(B).writes;
    let version = fixture.history.version();
    for (read_only, wrong_kind, denied) in [
        (true, false, false),
        (false, true, false),
        (false, false, true),
    ] {
        let object = fixture.document.get_mut(A);
        object.position_read_only = read_only;
        object.position_kind = wrong_kind.then_some(FieldKind::String);
        object.reject_preflight = denied.then_some(Value::Vec3(initial[0]));

        let result = fixture
            .history
            .try_undo(|edits| InspectorEdit::try_undo(edits, &mut fixture.document));
        assert!(
            matches!(result, Err(InspectorReplayError::Rejected { target: A, ref path }) if path.as_str() == POSITION)
        );
        assert_eq!(fixture.document.positions(AB), edited);
        assert_eq!(fixture.document.get(B).writes, writes);
        assert_eq!(fixture.history.cursor(), 1);
        assert_eq!(fixture.history.version(), version);
    }
}

#[test]
fn replay_preflight_rejects_override_and_keyframe_snapshots_of_an_old_field_kind() {
    for part in ["reset", "keyframe"] {
        let mut fixture = SelectionFixture::new();
        let button = fixture
            .tree
            .find_by_key(fixture.row("strength"), part)
            .unwrap();
        fixture.click(button);
        let writes = fixture.document.get(B).writes;
        fixture.document.get_mut(A).strength_kind = Some(FieldKind::String);

        let result = if part == "reset" {
            fixture
                .history
                .try_undo(|edits| InspectorEdit::try_undo(edits, &mut fixture.document))
        } else {
            // Removing a keyframe has no value to validate. Restoring it does.
            assert!(
                fixture
                    .history
                    .undo(|edits| InspectorEdit::undo(edits, &mut fixture.document))
            );
            fixture
                .history
                .try_redo(|edits| InspectorEdit::try_redo(edits, &mut fixture.document))
        };
        assert!(
            matches!(result, Err(InspectorReplayError::Rejected { target: A, ref path }) if path.as_str() == "strength")
        );
        let removal_writes = usize::from(part == "keyframe");
        assert_eq!(fixture.document.get(B).writes, writes + removal_writes);
    }
}

fn document_with_late_undo_rejection() -> (SelectionFixture, [[f32; 3]; 2], [[f32; 3]; 2]) {
    let mut fixture = SelectionFixture::new();
    let initial = fixture.document.positions(AB);
    fixture.queue_commit(POSITION, Some(VectorChannel::X), Value::F64(0.42));
    fixture.drain(&mut InputResponse::default()).unwrap();
    let edited = fixture.document.positions(AB);
    fixture.document.get_mut(A).reject_after_write = Some(Value::Vec3(initial[0]));
    fixture.document.get_mut(B).reject_write = Some(Value::Vec3(edited[1]));
    (fixture, initial, edited)
}

#[test]
fn replay_reports_late_rollback_failure_and_keeps_the_history_cursor() {
    let (mut fixture, initial, edited) = document_with_late_undo_rejection();
    let result = fixture
        .history
        .try_undo(|edits| InspectorEdit::try_undo(edits, &mut fixture.document));
    assert!(
        matches!(result, Err(InspectorReplayError::RollbackFailed { cause, failed })
        if matches!(*cause, InspectorReplayError::Rejected { target: A, .. }) && failed == [B])
    );
    assert_eq!(fixture.document.positions(AB), [edited[0], initial[1]]);
    assert_eq!(fixture.history.cursor(), 1);
    assert_eq!(fixture.history.redo_len(), 0);
}

#[test]
fn atomic_document_hook_restores_the_exact_state_after_a_late_rejection() {
    let (mut fixture, initial, edited) = document_with_late_undo_rejection();
    fixture.document.atomic_edits = Some(0);
    let writes = fixture.document.get(B).writes;
    let result = fixture
        .history
        .try_undo(|edits| InspectorEdit::try_undo(edits, &mut fixture.document));
    assert!(matches!(
        result,
        Err(InspectorReplayError::Rejected { target: A, .. })
    ));
    assert_eq!(fixture.document.atomic_edits, Some(1));
    assert_eq!(fixture.document.positions(AB), edited);
    assert_eq!(fixture.document.get(B).writes, writes);
    assert_eq!(fixture.history.cursor(), 1);

    fixture.document.get_mut(A).reject_after_write = None;
    assert!(fixture.undo());
    assert_eq!(fixture.document.atomic_edits, Some(2));
    assert_eq!(fixture.document.positions(AB), initial);
}

#[test]
fn escape_after_target_deletion_restores_every_survivor_and_releases_the_edit() {
    for (deleted, survivor) in [(A, B), (B, A)] {
        let mut fixture = SelectionFixture::new();
        let baseline = fixture.document.get(survivor).position;
        let release = fixture.scrub();
        assert_ne!(fixture.document.get(survivor).position, baseline);
        fixture.document.objects.remove(&deleted);
        assert_eq!(fixture.send(key(KeyCode::Escape)).pointer_lock, Some(false));
        assert_eq!(fixture.document.get(survivor).position, baseline);
        assert_eq!(fixture.history.undo_len(), 0);

        fixture.select(CD);
        fixture.release(release);
        let release = fixture.scrub();
        fixture.release(release);
        assert_eq!(fixture.history.undo_len(), 1);
    }
}

#[test]
fn escape_reports_a_surviving_rollback_refusal_and_records_only_the_remaining_diff() {
    let mut fixture = SelectionFixture::new();
    let baseline = fixture.document.positions(AB);
    fixture.scrub();
    let previews = fixture.document.positions(AB);
    fixture.document.get_mut(B).reject_write = Some(Value::Vec3(baseline[1]));

    let mut response = fixture.dispatch(key(KeyCode::Escape));
    assert!(
        matches!(fixture.drain(&mut response), Err(InspectorError::PreviewRollback { ref path, ref failed, .. })
        if path.as_str() == POSITION && failed == &[B])
    );
    assert_eq!(response.pointer_lock, Some(false));
    assert_eq!(fixture.document.positions(AB), [baseline[0], previews[1]]);
    assert_eq!(fixture.history.undo_len(), 1);

    fixture.document.get_mut(A).position[0] = 23.0;
    fixture.document.get_mut(B).reject_write = None;
    assert!(fixture.undo());
    assert_eq!(fixture.document.get(A).position[0], 23.0);
    assert_eq!(fixture.document.get(B).position, baseline[1]);
    fixture.select(CD);
}

#[test]
fn uniform_multi_selection_rebases_relative_scrub_after_an_external_target_write() {
    let mut fixture = SelectionFixture::new();
    for id in AB {
        fixture.document.get_mut(id).strength = None;
    }
    fixture.refresh();
    assert_eq!(
        fixture
            .inspector
            .consensus(&fixture.document, "strength", None),
        Some(Consensus::Same(Value::F64(1.0)))
    );
    let point = fixture.start_scrub(fixture.editor("strength", None));
    fixture.document.get_mut(B).strength = Some(Value::F64(7.0));
    let point = fixture.scrub_by(point, 10.0);
    for (id, expected) in [(A, 2.0), (B, 8.0)] {
        let actual = fixture
            .document
            .get(id)
            .get_field("strength")
            .unwrap()
            .as_f64()
            .unwrap();
        assert!((actual - expected).abs() < 1e-6);
    }
    fixture.release(point);
    assert_eq!(fixture.history.undo_len(), 1);
    assert!(fixture.undo());
    assert_eq!(
        fixture.document.get(A).field_override("strength"),
        Some(None)
    );
    assert_eq!(
        fixture.document.get(B).field_override("strength"),
        Some(Some(Value::F64(7.0)))
    );
}

#[test]
fn selection_change_cancels_old_preview_and_ignores_its_terminal_action() {
    let mut fixture = SelectionFixture::new();
    let ab = fixture.document.positions(AB);
    let cd = fixture.document.positions(CD);
    let old_editor = fixture.axis();
    let old_path = fixture.inspector.axis_path(POSITION, 0).unwrap();
    let release = fixture.scrub();
    assert_ne!(fixture.document.positions(AB), ab);
    fixture.select(CD);
    assert_eq!(fixture.document.positions(AB), ab);
    assert_eq!(fixture.document.positions(CD), cd);
    assert_ne!(fixture.axis(), old_editor);
    assert!(fixture.tree.pointer_capture(PointerId::Mouse).is_none());
    fixture.tree.emit_path_edit(
        old_editor,
        old_path,
        EditMode::Absolute(Value::F64(99.0)),
        EditPhase::Commit,
        ChangeSource::Mouse,
    );
    assert_eq!(
        fixture
            .send(InputEvent::PointerUp {
                id: PointerId::Mouse,
                button: PointerButton::Primary,
                point: release
            })
            .pointer_lock,
        Some(false)
    );
    assert_eq!(fixture.document.positions(CD), cd);
    assert_eq!(fixture.history.undo_len(), 0);
}

#[test]
fn selection_change_applies_queued_discrete_commits_and_cancels_the_active_drag() {
    let mut fixture = SelectionFixture::new();
    let original = fixture.document.positions(AB);
    let cd = fixture.document.positions(CD);
    fixture.queue_commit(POSITION, Some(VectorChannel::X), Value::F64(0.42));
    fixture.select(CD);
    let committed = fixture.document.positions(AB);
    assert_eq!(committed.map(|p| p[0]), [0.42; 2]);
    assert_eq!(fixture.history.undo_len(), 1);

    fixture.select(AB);
    let release = fixture.scrub();
    assert_ne!(fixture.document.positions(AB), committed);
    let reset = fixture
        .tree
        .find_by_key(fixture.row("strength"), "reset")
        .unwrap();
    let id = fixture
        .store
        .action_interner_mut()
        .intern("fret.inspector.reset");
    fixture.tree.emit_trigger(
        reset,
        id,
        None,
        ChangeSource::Programmatic,
        fret_core::SeatId::PRIMARY,
    );
    fixture.queue_commit(POSITION, Some(VectorChannel::Y), Value::F64(4.0));
    fixture.select(CD);
    fixture.release(release);

    assert_eq!(
        fixture.document.positions(AB),
        [[0.42, 4.0, 3.0], [0.42, 4.0, 4.0]]
    );
    assert!(
        AB.into_iter()
            .all(|id| fixture.document.get(id).strength.is_none())
    );
    assert_eq!(fixture.document.positions(CD), cd);
    assert_eq!(fixture.history.undo_len(), 3);
    assert!(fixture.tree.pointer_capture(PointerId::Mouse).is_none());

    for _ in 0..3 {
        assert!(fixture.undo());
    }
    assert_eq!(fixture.document.positions(AB), original);
    assert_eq!(fixture.document.get(A).strength, Some(Value::F64(1.25)));
    assert_eq!(fixture.document.get(B).strength, Some(Value::F64(1.75)));
    assert_eq!(fixture.document.positions(CD), cd);
}

#[test]
fn selection_change_replays_completed_scrubs_queued_against_the_old_selection() {
    for drain_begin in [false, true] {
        let mut fixture = SelectionFixture::new();
        let original = fixture.document.positions(AB);
        let cd = fixture.document.positions(CD);
        let [x, y] = if drain_begin {
            fixture.start_scrub(fixture.axis())
        } else {
            fixture.layout();
            let [x, y] = fixture.center(fixture.axis());
            let slop = fixture.tree.gesture_slop(PointerId::Mouse);
            for event in [
                InputEvent::PointerDown {
                    id: PointerId::Mouse,
                    button: PointerButton::Primary,
                    point: [x, y],
                },
                InputEvent::PointerMove {
                    id: PointerId::Mouse,
                    delta: [slop, 0.0],
                    point: [x + slop, y],
                },
            ] {
                fixture.dispatch(event);
            }
            [x + slop, y]
        };
        for event in [
            InputEvent::PointerMove {
                id: PointerId::Mouse,
                delta: [10.0, 0.0],
                point: [x + 10.0, y],
            },
            InputEvent::PointerUp {
                id: PointerId::Mouse,
                button: PointerButton::Primary,
                point: [x + 10.0, y],
            },
        ] {
            fixture.dispatch(event);
        }
        assert_eq!(fixture.document.positions(AB), original);
        assert!(fixture.tree.pending_actions().iter().any(|action| matches!(
            action,
            UiAction::SetPath {
                phase: EditPhase::Commit,
                ..
            }
        )));

        fixture.select(CD);
        for (old, new) in original.into_iter().zip(fixture.document.positions(AB)) {
            assert!((new[0] - old[0] - 0.1).abs() < 1e-6);
        }
        assert_eq!(fixture.document.positions(CD), cd);
        assert_eq!(fixture.history.undo_len(), 1);
        assert!(fixture.undo());
        assert_eq!(fixture.document.positions(AB), original);
    }
}

#[test]
fn studio_reset_keyframe_and_rgb_controls_use_reflected_hooks() {
    let mut fixture = SelectionFixture::new();
    let mesh = fixture.inspector.field_meta("mesh").unwrap();
    assert!(mesh.kind.accepts_asset_type("Mesh"));
    assert!(!mesh.kind.accepts_asset_type("Material"));
    assert_eq!(
        fixture
            .tree
            .semantic_node(fixture.editor("mesh", None))
            .unwrap()
            .role,
        fret_core::semantics::SemanticsRole::Button
    );
    assert!(
        fixture
            .inspector
            .editor_node("tint", Some(VectorChannel::W))
            .is_none()
    );
    assert_eq!(FieldKind::Color.channels().last().unwrap().label, "A");
    let red = fixture.editor("tint", Some(VectorChannel::X));
    let path = fixture.inspector.axis_path("tint", 0).unwrap();
    fixture.tree.emit_path_edit(
        red,
        path,
        EditMode::Absolute(Value::F64(0.625)),
        EditPhase::Commit,
        ChangeSource::Programmatic,
    );
    fixture.send(key(KeyCode::Escape));
    for (id, alpha) in [(A, 0.25), (B, 0.75)] {
        let tint = fixture.document.get(id).tint;
        assert_eq!(tint.to_array(), [0.625, 0.5, 0.75, alpha]);
    }
    let row = fixture.row("strength");
    let reset = fixture.tree.find_by_key(row, "reset").unwrap();
    fixture.click(reset);
    assert_eq!(fixture.history.undo_label(), Some("Reset Strength"));
    assert!(
        AB.into_iter()
            .all(|id| fixture.document.get(id).strength.is_none())
    );
    assert!(fixture.tree.find_by_key(row, "reset").is_none());
    assert!(fixture.undo());
    assert_eq!(fixture.document.get(A).strength, Some(Value::F64(1.25)));
    assert_eq!(fixture.document.get(B).strength, Some(Value::F64(1.75)));
    let keyframe = fixture.tree.find_by_key(row, "keyframe").unwrap();
    fixture.click(keyframe);
    assert_eq!(fixture.history.undo_label(), Some("Keyframe Strength"));
    assert_eq!(
        fixture.document.get(A).strength_keyframe,
        Some(Value::F64(1.25))
    );
    assert_eq!(
        fixture.document.get(B).strength_keyframe,
        Some(Value::F64(1.75))
    );
    assert!(fixture.undo());
    assert!(
        AB.into_iter()
            .all(|id| fixture.document.get(id).strength_keyframe.is_none())
    );
}
