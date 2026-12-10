use std::{borrow::Cow, collections::BTreeMap, sync::Arc};

use fret_canvas::{BezierCurve, GradientRamp};
use fret_core::{
    ChangeSource, EditMode, EditPhase, InputEvent, KeyCode, KeyStroke, NodeId, NodeKind, SeatId,
    TransactionId, UiAction, UiTree,
    input::{ContextFallback, ContextLookup, EventKind},
    layout::{LayoutPass, ViewportMetrics},
};
use fret_data::{
    DataStore, FieldKind, FieldRejection, UiReflect, UiSchema, UiValue,
    frame::SettlementOutcome,
    fret_schema, parse_blueprint,
    patch::{MountOptions, MountedBlueprint},
    reflect::{KeyframeAddress, map_entry_path},
};
use fret_inspector::{
    Consensus, DocumentEdit, DocumentId, EditHistory, FieldKindId, FieldWidget, FieldWidgetKind,
    GroupId, InspectorAction, InspectorController, InspectorModel, InspectorParts, InspectorPin,
    InspectorTargets, KeyframeMark, ModelInspectorParts, OverrideState, ReflectedSink, SchemaId,
    TargetId, TargetRef, TransactionSink,
};
use fret_render::Color;

mod model;

const DOCUMENT: DocumentId = DocumentId(5);
const A: TargetId = TargetId(1);
const B: TargetId = TargetId(2);

const SKIN: &str = r#"@fret(1)

extern ledger_rows: List<InspectorFieldRow>

action fret_inspector_fold(String) = "fret.inspector.fold"
action fret_inspector_optional(String) = "fret.inspector.optional"
action fret_inspector_list_add(String) = "fret.inspector.list_add"
action fret_inspector_list_remove(String) = "fret.inspector.list_remove"
action fret_inspector_list_up(String) = "fret.inspector.list_up"
action fret_inspector_map_remove(String) = "fret.inspector.map_remove"

export component Ledger() {
    state query: String = ""
    reflection_inspector &ledger(rows: ledger_rows) {
        col(gap: 3dp, w: 640dp) {
            row &heading {
                text_input &sieve(value <=> query using .change, a11y_label: "Find in ledger", w: 180dp, h: 28dp) as part filter
            }
            col &sheet as part sections {
                for line, idx in ledger_rows key line.id {
                    col {
                        if line.role == "section" {
                            button(value: line.label, w: 180dp, h: 24dp) {
                                on click => emit fret_inspector_fold(line.id)
                            }
                        }
                        if line.role == "map-key" {
                            text_input(
                                value <=> ledger_rows[idx].editor using .change,
                                inspector_row: line.id,
                                a11y_label: "Entry key",
                                w: 180dp,
                                h: 24dp,
                            )
                            if line.label == "1" {
                                button(value: "Delete entry", test_id: "delete_one") {
                                    on click => emit fret_inspector_map_remove(line.id)
                                }
                            }
                        }
                        if line.role == "field" && line.kind == "string" {
                            text_input(
                                value <=> ledger_rows[idx].editor using .change,
                                inspector_row: line.id,
                                a11y_label: line.label,
                                w: 180dp,
                                h: 24dp,
                            )
                        }
                        if line.optional == true && line.path == "maybe" {
                            button(value: "Toggle presence", test_id: "presence") {
                                on click => emit fret_inspector_optional(line.id)
                            }
                        }
                        if line.kind == "list" && line.path == "items" {
                            button(value: "Add item", test_id: "add_sample") {
                                on click => emit fret_inspector_list_add(line.id)
                            }
                        }
                        if line.list_item == true && line.path == "items[0]" {
                            button(value: "Remove first", test_id: "remove_first") {
                                on click => emit fret_inspector_list_remove(line.id)
                            }
                        }
                        if line.list_item == true && line.path == "items[2]" {
                            button(value: "Move third up", test_id: "move_third") {
                                on click => emit fret_inspector_list_up(line.id)
                            }
                        }
                        if let error = line.error {
                            if error != "" { text(error) }
                        }
                    }
                }
            }
        }
    }
}
"#;

fn object(values: impl IntoIterator<Item = (&'static str, UiValue)>) -> UiValue {
    UiValue::Object(
        values
            .into_iter()
            .map(|(key, value)| (key.into(), value))
            .collect::<BTreeMap<_, _>>()
            .into(),
    )
}

#[derive(Clone)]
struct Entry {
    schema_name: &'static str,
    omitted_field: Option<&'static str>,
    values: BTreeMap<&'static str, UiValue>,
    local: Option<UiValue>,
    playhead: u64,
    keyframes: Option<BTreeMap<u64, UiValue>>,
    animated: bool,
    rejects_title: bool,
    rejects_item: bool,
    rejects_widget: bool,
    widget_writes: usize,
    weight_locked: bool,
    tint_locked: bool,
    title_locked: bool,
}

impl Entry {
    fn new() -> Self {
        Self {
            schema_name: "Entry",
            omitted_field: None,
            values: [
                ("title", "Cloth".into()),
                ("maybe", UiValue::Null),
                (
                    "items",
                    UiValue::List([10_i64.into(), 20_i64.into()].into()),
                ),
                ("keys", object([("1", "one".into()), ("2", "two".into())])),
                ("offset", UiValue::Vec2([4.0, 8.0])),
                ("maybe_offset", UiValue::Null),
                ("position", UiValue::Vec3([1.0, 2.0, 3.0])),
                ("rotation", UiValue::Vec4([1.0, 2.0, 3.0, 4.0])),
                (
                    "tint",
                    UiValue::Color(Color::from_linear(2.0, 0.5, 0.25, 0.4)),
                ),
                ("curve", UiValue::List([UiValue::Vec2([0.5, 0.2])].into())),
                (
                    "ramp",
                    UiValue::List([Color::WHITE.into(), Color::TRANSPARENT.into()].into()),
                ),
            ]
            .into(),
            local: Some(42.0.into()),
            playhead: 0,
            keyframes: Some(BTreeMap::new()),
            animated: false,
            rejects_title: false,
            rejects_item: false,
            rejects_widget: false,
            widget_writes: 0,
            weight_locked: false,
            tint_locked: false,
            title_locked: false,
        }
    }
}

impl UiReflect for Entry {
    fn schema(&self) -> Cow<'static, UiSchema> {
        let mut schema = fret_schema!("Entry";
            "title" => "Fabric", FieldKind::String, category = "Description";
            "maybe" => "Optional text", FieldKind::Optional(Box::new(FieldKind::String)), category = "Description";
            "items" => "Samples", FieldKind::List(Box::new(FieldKind::Int { min: None, max: None })), category = "Data";
            "keys" => "Indices", FieldKind::Map { key: Box::new(FieldKind::Int { min: None, max: None }), value: Box::new(FieldKind::String) }, category = "Data";
            "offset" => "UV", FieldKind::Vec2 { drag_speed: 1.0 }, category = "Values";
            "maybe_offset" => "Optional UV", FieldKind::Optional(Box::new(FieldKind::Vec2 { drag_speed: 1.0 })), category = "Values";
            "position" => "Position", FieldKind::Vec3 { drag_speed: 1.0 }, category = "Values";
            "rotation" => "Rotation", FieldKind::Vec4 { drag_speed: 1.0 }, category = "Values";
            "tint" => "Tint", FieldKind::Color, category = "Values";
            "weight" => "Weight", FieldKind::Float { min: None, max: None, drag_speed: 1.0 }, category = "Values";
            "curve" => "Curve", FieldKind::List(Box::new(FieldKind::Vec2 { drag_speed: 1.0 })), category = "Values";
            "ramp" => "Ramp", FieldKind::List(Box::new(FieldKind::Color)), category = "Values";
        );
        schema.type_name = self.schema_name.into();
        schema
            .fields
            .retain(|field| self.omitted_field != Some(field.path.as_str()));
        Cow::Owned(schema)
    }

    fn get_field(&self, path: &str) -> Option<UiValue> {
        if path == "weight" {
            return Some(self.local.clone().unwrap_or(17.0.into()));
        }
        if let Some(key) = path
            .strip_prefix("items[")
            .and_then(|key| key.strip_suffix(']'))
        {
            return self
                .values
                .get("items")?
                .as_list()?
                .get(key.parse::<usize>().ok()?)
                .cloned();
        }
        if path.starts_with("keys[") {
            return self
                .values
                .get("keys")?
                .as_object()?
                .iter()
                .find(|(key, _)| map_entry_path("keys", key) == path)
                .map(|(_, value)| value.clone());
        }
        self.values.get(path).cloned()
    }

    fn set_field(&mut self, path: &str, value: UiValue) -> bool {
        if path == "items[0]"
            && let Some(UiValue::List(items)) = self.values.get_mut("items")
        {
            std::sync::Arc::make_mut(items)[0] = value;
            return true;
        }
        if let Some(old) = self.values.get_mut(path) {
            *old = value;
            true
        } else {
            false
        }
    }

    fn try_set_field(&mut self, path: &str, value: UiValue) -> Result<(), FieldRejection> {
        if self.rejects_item && path == "items[0]" {
            return Err(FieldRejection {
                code: "item.locked".into(),
                message: "The item is locked".into(),
            });
        }
        if self.rejects_title && path == "title" && value.as_str() == Some("reserved") {
            return Err(FieldRejection {
                code: "name.reserved".into(),
                message: "Choose another fabric name".into(),
            });
        }
        if matches!(path, "curve" | "ramp") {
            if self.rejects_widget {
                return Err(FieldRejection {
                    code: "widget.rejected".into(),
                    message: "The target rejected the widget draft".into(),
                });
            }
            self.widget_writes += 1;
        }
        self.set_field(path, value)
            .then_some(())
            .ok_or_else(|| FieldRejection {
                code: "fixture.no_field".into(),
                message: "Cannot write this field".into(),
            })
    }

    fn field_override(&self, path: &str) -> Option<Option<UiValue>> {
        (path == "weight").then(|| self.local.clone())
    }

    fn read_only_reason(&self, path: &str) -> Option<fret_data::reflect::SmolStr> {
        ((self.weight_locked && path == "weight")
            || (self.tint_locked && path == "tint")
            || (self.title_locked && path == "title"))
            .then(|| "Locked by permissions".into())
    }

    fn set_field_override(&mut self, path: &str, value: Option<UiValue>) -> bool {
        if path != "weight" {
            return false;
        }
        self.local = value;
        true
    }

    fn field_keyframe_address(&self, path: &str) -> Option<KeyframeAddress> {
        (path == "weight" && self.keyframes.is_some()).then_some(KeyframeAddress(self.playhead))
    }

    fn field_keyframe_at(&self, path: &str, address: KeyframeAddress) -> Option<Option<UiValue>> {
        (path == "weight").then_some(())?;
        Some(self.keyframes.as_ref()?.get(&address.0).cloned())
    }

    fn field_is_animated(&self, path: &str) -> bool {
        path == "weight" && self.animated
    }

    fn set_field_keyframe_at(
        &mut self,
        path: &str,
        address: KeyframeAddress,
        value: Option<UiValue>,
    ) -> bool {
        let Some(keys) = self.keyframes.as_mut().filter(|_| path == "weight") else {
            return false;
        };
        if let Some(value) = value {
            keys.insert(address.0, value);
        } else {
            keys.remove(&address.0);
        }
        true
    }
}

#[test]
fn switching_selection_retires_widget_gestures_for_the_same_field() {
    let mut ui = Harness::new();
    ui.inspector.widgets.register_tag(
        "curve",
        FieldWidget {
            part: "curve".into(),
            kind: FieldWidgetKind::Curve1D,
        },
    );
    ui.inspector
        .widgets
        .tag_field(SchemaId("Entry".into()), "curve", "curve");
    let mut old_curve = BezierCurve::new(0.0..=1.0, 0.0..=1.0).unwrap();
    let old_key = old_curve.add_key([0.5, 0.2]).unwrap();
    let old = ui
        .inspector
        .begin_curve("curve", &mut old_curve)
        .unwrap()
        .unwrap();
    assert!(old_curve.drag_key(old_key, [0.7, 0.6]));

    ui.inspector.set_selection(DOCUMENT, [B]);
    ui.refresh();
    let mut curve = BezierCurve::new(0.0..=1.0, 0.0..=1.0).unwrap();
    let key = curve.add_key([0.5, 0.2]).unwrap();
    let gesture = ui
        .inspector
        .begin_curve("curve", &mut curve)
        .unwrap()
        .unwrap();
    assert_ne!(gesture, old);
    assert!(curve.drag_key(key, [0.8, 0.7]));
    let encode = |curve: &BezierCurve| {
        UiValue::List(
            curve
                .keys()
                .iter()
                .map(|key| UiValue::Vec2(key.position))
                .collect(),
        )
    };
    let mut sink = ReflectedSink(&mut ui.entries);
    let old_error = ui
        .inspector
        .commit_curve(
            "curve",
            &mut old_curve,
            old,
            |_| panic!("retired gesture encoded"),
            &mut sink,
        )
        .unwrap_err();
    assert_eq!(old_error.code, "widget.gesture");
    assert!(!ui.inspector.cancel_curve("curve", &mut old_curve, old));
    let expected = encode(&curve);
    assert!(
        ui.inspector
            .commit_curve("curve", &mut curve, gesture, encode, &mut sink)
            .unwrap()
            .is_some()
    );
    assert_eq!(ui.entries.0[&target(A)].widget_writes, 0);
    assert_eq!(ui.entries.0[&target(B)].widget_writes, 1);
    assert_eq!(ui.entries.0[&target(B)].values["curve"], expected);
}

#[test]
fn rejected_canvas_gestures_keep_the_live_drafts_and_begin_snapshots() {
    let mut ui = Harness::new();
    ui.inspector.set_selection(DOCUMENT, [A, B]);
    ui.entries.0.get_mut(&target(B)).unwrap().rejects_widget = true;
    ui.refresh();
    for (path, kind) in [
        ("curve", FieldWidgetKind::Curve1D),
        ("ramp", FieldWidgetKind::Gradient),
    ] {
        ui.inspector.widgets.register_tag(
            path,
            FieldWidget {
                part: path.into(),
                kind,
            },
        );
        ui.inspector
            .widgets
            .tag_field(SchemaId("Entry".into()), path, path);
    }
    let mut history = EditHistory::<DocumentEdit>::default();
    let mut curve = BezierCurve::new(0.0..=1.0, 0.0..=1.0).unwrap();
    let key = curve.add_key([0.5, 0.2]).unwrap();
    let curve_baseline = curve.snapshot();
    let curve_gesture = ui
        .inspector
        .begin_curve("curve", &mut curve)
        .unwrap()
        .unwrap();
    assert!(curve.drag_key(key, [0.7, 0.6]));
    let curve_live = curve.snapshot();
    let mut ramp = GradientRamp::new(Color::WHITE, Color::TRANSPARENT).unwrap();
    let ramp_baseline = ramp.snapshot();
    let ramp_gesture = ui
        .inspector
        .begin_gradient("ramp", &mut ramp)
        .unwrap()
        .unwrap();
    ramp.add_stop(0.4).unwrap();
    let ramp_live = ramp.snapshot();

    let before = ["curve", "ramp"].map(|path| ui.entries.0[&target(A)].values[path].clone());
    let mut sink = ReflectedSink(&mut ui.entries);
    let mut recording = history.recording(&mut sink);
    let mut other_curve = BezierCurve::new(0.0..=1.0, 0.0..=1.0).unwrap();
    other_curve.restore(&curve_baseline);
    assert!(other_curve.begin_gesture());
    assert!(other_curve.drag_key(key, [0.7, 0.6]));
    assert_eq!(
        ui.inspector
            .commit_curve(
                "curve",
                &mut other_curve,
                curve_gesture,
                |_| panic!("foreign curve must not be encoded"),
                &mut recording,
            )
            .unwrap_err()
            .code,
        "widget.gesture"
    );
    let other_gesture = other_curve.active_gesture().unwrap();
    assert!(
        !ui.inspector
            .cancel_curve("curve", &mut other_curve, curve_gesture)
    );
    assert!(
        !ui.inspector
            .cancel_curve("curve", &mut other_curve, other_gesture)
    );
    assert_eq!(other_curve.active_gesture(), Some(other_gesture));
    assert_eq!(other_curve.snapshot(), curve_live);

    let mut other_ramp = GradientRamp::new(Color::WHITE, Color::TRANSPARENT).unwrap();
    assert!(other_ramp.begin_gesture());
    other_ramp.add_stop(0.4).unwrap();
    assert_eq!(
        ui.inspector
            .commit_gradient(
                "ramp",
                &mut other_ramp,
                ramp_gesture,
                |_| panic!("foreign ramp must not be encoded"),
                &mut recording,
            )
            .unwrap_err()
            .code,
        "widget.gesture"
    );
    assert!(
        !ui.inspector
            .cancel_gradient("ramp", &mut other_ramp, ramp_gesture)
    );
    assert_eq!(other_ramp.snapshot(), ramp_live);

    let curve_error = ui
        .inspector
        .commit_curve(
            "curve",
            &mut curve,
            curve_gesture,
            |curve| {
                UiValue::List(
                    curve
                        .keys()
                        .iter()
                        .map(|key| UiValue::Vec2(key.position))
                        .collect(),
                )
            },
            &mut recording,
        )
        .unwrap_err();
    let ramp_error = ui
        .inspector
        .commit_gradient(
            "ramp",
            &mut ramp,
            ramp_gesture,
            |ramp| UiValue::List(ramp.stops().iter().map(|stop| stop.color.into()).collect()),
            &mut recording,
        )
        .unwrap_err();
    assert_eq!(curve_error.code, "widget.rejected");
    assert_eq!(ramp_error.code, "widget.rejected");
    assert_eq!(history.undo_len(), 0);
    assert_eq!(ui.entries.0[&target(A)].widget_writes, 4);
    assert_eq!(ui.entries.0[&target(B)].widget_writes, 0);
    for id in [A, B] {
        assert_eq!(
            ["curve", "ramp"].map(|path| ui.entries.0[&target(id)].values[path].clone()),
            before
        );
    }
    assert_eq!(curve.snapshot(), curve_live);
    assert_eq!(ramp.snapshot(), ramp_live);
    assert!(
        ui.inspector
            .cancel_curve("curve", &mut curve, curve_gesture)
    );
    assert!(
        ui.inspector
            .cancel_gradient("ramp", &mut ramp, ramp_gesture)
    );
    assert_eq!(curve.snapshot(), curve_baseline);
    assert_eq!(ramp.snapshot(), ramp_baseline);
    let restarted = ui
        .inspector
        .begin_curve("curve", &mut curve)
        .unwrap()
        .unwrap();
    assert!(
        !ui.inspector
            .cancel_curve("curve", &mut curve, curve_gesture)
    );
    assert!(ui.inspector.cancel_curve("curve", &mut curve, restarted));
}

#[derive(Default)]
struct Entries(BTreeMap<TargetRef, Entry>);

impl InspectorTargets for Entries {
    fn resolve(&self, id: TargetRef) -> Option<&dyn UiReflect> {
        self.0.get(&id).map(|entry| entry as &dyn UiReflect)
    }
    fn resolve_mut(&mut self, id: TargetRef) -> Option<&mut dyn UiReflect> {
        self.0.get_mut(&id).map(|entry| entry as &mut dyn UiReflect)
    }
}

fn target(target: TargetId) -> TargetRef {
    TargetRef {
        document: DOCUMENT,
        target,
    }
}

fn tracked_mount() -> MountOptions {
    MountOptions {
        track_changes: true,
        ..Default::default()
    }
}

fn compile_skin(skin: &str) -> Arc<fret_data::patch::CompiledModule> {
    let types = include_str!("../fixtures/inspector_rows.fret");
    let skin = skin.strip_prefix("@fret(1)").unwrap();
    let mut tags = fret_base::CONTROL_TAGS.to_vec();
    tags.push(InspectorParts::TAG_SPEC);
    parse_blueprint(&format!("{types}\n{skin}"))
        .unwrap()
        .compile(&tags)
        .unwrap()
}

struct Harness {
    inspector: InspectorController,
    tree: UiTree,
    store: DataStore,
    mount: MountedBlueprint,
    parts: InspectorParts,
    entries: Entries,
}

impl Harness {
    fn new() -> Self {
        Self::with_skin(SKIN)
    }

    fn with_skin(skin: &str) -> Self {
        let (mut tree, mut store) = (UiTree::new(), DataStore::new());
        let module = compile_skin(skin);
        let rows = store.path("ledger_rows");
        assert!(store.set(rows, UiValue::List([].into())));
        let mount = module
            .mount(&mut tree, &mut store, "Ledger", tracked_mount())
            .unwrap();
        let root = mount.named_node("ledger").unwrap();
        let parts = InspectorParts::attach(&tree, &store, &mount, root).unwrap();
        let mut harness = Self {
            inspector: InspectorController::default(),
            tree,
            store,
            mount,
            parts,
            entries: Entries(BTreeMap::from([
                (target(A), Entry::new()),
                (target(B), Entry::new()),
            ])),
        };
        harness.inspector.set_selection(DOCUMENT, [A]);
        harness.refresh();
        harness
    }

    fn refresh(&mut self) {
        self.inspector.refresh(&self.entries);
        self.inspector
            .sync_command_context(&mut self.tree, self.parts.root(), &self.entries);
        self.parts
            .publish(
                &mut self.inspector,
                &mut self.tree,
                &mut self.store,
                &mut self.mount,
            )
            .unwrap();
        self.tree
            .layout(LayoutPass::new(ViewportMetrics::new([640.0, 720.0])));
    }

    fn row(&self, role: &str, label: &str) -> &BTreeMap<fret_data::reflect::SmolStr, UiValue> {
        self.rows()
            .find(|row| {
                row.get("role").and_then(UiValue::as_str) == Some(role)
                    && row.get("label").and_then(UiValue::as_str) == Some(label)
            })
            .unwrap()
    }

    fn rows(&self) -> impl Iterator<Item = &BTreeMap<fret_data::reflect::SmolStr, UiValue>> {
        self.store
            .get(self.parts.rows)
            .and_then(UiValue::as_list)
            .unwrap()
            .iter()
            .filter_map(UiValue::as_object)
    }

    fn editor(&self, role: &str, label: &str) -> NodeId {
        let id = self.row(role, label)["id"].as_str().unwrap();
        self.editor_for_row(id)
    }

    fn editor_for_row(&self, id: &str) -> NodeId {
        self.mount
            .live_nodes()
            .find(|&node| {
                self.mount
                    .active_prop(&self.store, node, "inspector_row")
                    .as_ref()
                    .and_then(UiValue::as_str)
                    == Some(id)
            })
            .unwrap()
    }

    fn input(&mut self, node: NodeId, text: &str) -> InspectorAction {
        self.queue_input(node, text);
        self.deliver()
    }

    fn queue_input(&mut self, node: NodeId, text: &str) {
        let root = self.mount.root();
        assert!(self.tree.set_focus_in(root, node));
        let end = self
            .tree
            .text_edit(node)
            .unwrap()
            .draft()
            .encode_utf16()
            .count();
        assert!(self.tree.set_text_selection_utf16(node, [0, end]));
        let event = if text.is_empty() {
            InputEvent::KeyDown {
                stroke: KeyStroke::logical(KeyCode::Backspace, Default::default()),
                repeat: false,
            }
        } else {
            InputEvent::TextCommit(text.into())
        };
        assert!(self.tree.dispatch(root, event, Default::default()).consumed);
    }

    fn activate(&mut self, key: &str) -> InspectorAction {
        self.queue_activation(key);
        self.deliver()
    }

    fn queue_activation(&mut self, key: &str) {
        let node = node_with_test_id(&self.mount, &self.store, key).unwrap();
        assert!(
            self.tree
                .trigger(node, &EventKind::Click, ChangeSource::Keyboard)
        );
    }

    fn deliver(&mut self) -> InspectorAction {
        let [outcome] = self.deliver_all().try_into().unwrap();
        outcome
    }

    fn deliver_all(&mut self) -> Vec<InspectorAction> {
        let mut outcomes = Vec::new();
        let batch = self
            .store
            .publish_frame(&mut self.tree, [&mut self.mount])
            .unwrap();
        assert!(batch.confirmations.is_empty());
        if batch.settlements.iter().any(|receipt| {
            receipt.occupant.node == self.parts.filter
                && matches!(receipt.outcome, SettlementOutcome::Applied { .. })
        }) {
            let query = self.store.public_value(self.parts.query).unwrap();
            self.inspector.set_filter(query.as_str().unwrap());
            outcomes.push(InspectorAction::Handled);
        }
        for action in batch.actions {
            let result = self.parts.handle_published_action(
                &mut self.inspector,
                &self.tree,
                &self.store,
                &self.mount,
                &action,
                &mut ReflectedSink(&mut self.entries),
            );
            assert_ne!(result, InspectorAction::Forward);
            outcomes.push(result);
        }
        self.refresh();
        outcomes
    }
}

#[test]
fn flat_mixed_row_scrub_preserves_target_offsets_and_undo() {
    use fret_base::{BaseRuntime, PartId};
    use fret_core::{PointerButton, PointerId, input::PointerPhase};

    let skin = SKIN.replace(
        "                        if line.optional",
        r#"
                        if line.path == "weight" && line.role == "field" {
                            FlatNumber(value <=> ledger_rows[idx].number_value, row_id: line.id)
                        }
                        if line.optional"#,
    );
    let skin = format!(
        "{skin}{}",
        r#"
component FlatNumber(inout! value: Number?, row_id: String) wraps headless::DragNumber {
    drag_number(value <=> value using .change, allow_empty: true, drag_speed: 1.0, inspector_row: row_id) {
        row {
            frame(w: 120dp, h: 24dp, hit: .opaque) as part handle
            text_input(w: 100dp, h: 24dp) as part input
        }
    }
}"#
    );
    let mut ui = Harness::with_skin(&skin);
    let before = [UiValue::F64(10.0), UiValue::F64(30.0)];
    for (id, value) in [A, B].into_iter().zip(&before) {
        ui.entries.0.get_mut(&target(id)).unwrap().local = Some(value.clone());
    }
    ui.inspector.set_selection(DOCUMENT, [A, B]);
    ui.refresh();
    let values = |ui: &Harness| [A, B].map(|id| ui.entries.0[&target(id)].local.clone().unwrap());
    let control = ui.editor("field", "Weight");
    assert_eq!(ui.row("field", "Weight")["number_value"], UiValue::Null);
    let mut base = BaseRuntime::default();
    base.attach(&mut ui.tree, &mut ui.store, &ui.mount).unwrap();
    let handle = base
        .state(base.control(control).unwrap())
        .unwrap()
        .part(PartId("handle"))
        .unwrap();
    ui.tree
        .layout(LayoutPass::new(ViewportMetrics::new([640.0, 720.0])));
    let bounds = ui.tree.visual_bounds(handle).unwrap();
    let start = [bounds.x + 10.0, bounds.y + 8.0];
    let distance = ui.tree.gesture_slop(PointerId::Mouse) + 6.0;
    let end = [start[0] + distance, start[1]];
    let mut history = EditHistory::<DocumentEdit>::default();
    let mut delta = None;
    for (phase, point) in [
        (PointerPhase::Down(PointerButton::Primary), start),
        (PointerPhase::Move([distance, 0.0]), end),
        (PointerPhase::Up(PointerButton::Primary), end),
    ] {
        base.dispatch(
            &mut ui.tree,
            &mut ui.store,
            ui.mount.root(),
            phase.at(PointerId::Mouse, point),
            Default::default(),
        );
        let batch = ui
            .store
            .publish_frame(&mut ui.tree, [&mut ui.mount])
            .unwrap();
        for published in &batch.actions {
            let UiAction::SetPath {
                mode: EditMode::RelativeDelta(offset),
                phase,
                ..
            } = published.action
            else {
                panic!("expected relative row proposal: {published:?}")
            };
            let outcome = ui.parts.handle_published_action(
                &mut ui.inspector,
                &ui.tree,
                &ui.store,
                &ui.mount,
                published,
                &mut history.recording(&mut ReflectedSink(&mut ui.entries)),
            );
            if phase == EditPhase::Commit {
                assert!(
                    matches!(outcome, InspectorAction::Applied(receipt) if receipt.applied.changes.len() == 2)
                );
                assert!(delta.replace(offset).is_none());
            } else {
                assert_eq!(outcome, InspectorAction::Handled);
                assert_eq!(values(&ui), before);
                assert_eq!(history.undo_len(), 0);
            }
        }
    }
    let delta = delta.unwrap();
    assert!(delta > 0.0);
    assert_eq!(
        values(&ui),
        [UiValue::F64(10.0 + delta), UiValue::F64(30.0 + delta)]
    );
    assert_eq!(history.undo_len(), 1);
    assert!(
        history
            .try_undo(|edits| ReflectedSink(&mut ui.entries)
                .apply(edits[0].reversed())
                .map(drop))
            .unwrap()
    );
    assert_eq!(values(&ui), before);
}

fn node_with_test_id(mount: &MountedBlueprint, store: &DataStore, key: &str) -> Option<NodeId> {
    mount.live_nodes().find(|&node| {
        mount
            .active_prop(store, node, "test_id")
            .as_ref()
            .and_then(UiValue::as_str)
            == Some(key)
    })
}

#[test]
fn authored_skin_filters_and_remounts_with_its_own_layout_and_accessible_editors() {
    let mut ui = Harness::new();
    let data = GroupId("Data".into());
    ui.inspector
        .folds
        .set(SchemaId("Entry".into()), data.clone(), true);
    let folds = ui.inspector.folds.clone();
    ui.refresh();
    assert_eq!(ui.row("section", "Data")["expanded"], false.into());
    assert_eq!(
        ui.input(ui.parts.filter, "indices"),
        InspectorAction::Handled
    );
    assert_eq!(ui.row("section", "Data")["expanded"], true.into());
    assert_eq!(ui.row("field", "Indices")["kind"], "map".into());
    assert_eq!(ui.inspector.folds, folds);
    assert_eq!(ui.input(ui.parts.filter, ""), InspectorAction::Handled);
    assert_eq!(ui.row("section", "Data")["expanded"], false.into());
    ui.inspector.set_selection(DOCUMENT, [B]);
    ui.refresh();
    assert_eq!(ui.row("section", "Data")["expanded"], false.into());

    let skin = SKIN
        .replace("component Ledger", "component Cabinet")
        .replace("&ledger", "&cabinet")
        .replace("&heading", "&toolbar")
        .replace("gap: 3dp", "gap: 6dp");
    ui.mount.unmount(&mut ui.tree, &mut ui.store);
    let module = compile_skin(&skin);
    ui.mount = module
        .mount(&mut ui.tree, &mut ui.store, "Cabinet", tracked_mount())
        .unwrap();
    let root = ui.mount.named_node("cabinet").unwrap();
    ui.parts = InspectorParts::attach(&ui.tree, &ui.store, &ui.mount, root).unwrap();
    ui.refresh();
    assert_eq!(ui.row("section", "Data")["expanded"], false.into());
    let editor = ui.editor("field", "Fabric");
    assert!(ui.tree.set_focus_in(ui.mount.root(), editor));
    assert_eq!(
        ui.tree.semantic_node(editor).unwrap().label.as_deref(),
        Some("Fabric")
    );
    assert!(matches!(
        ui.input(editor, "Satin"),
        InspectorAction::Applied(_)
    ));
    assert_eq!(
        ui.entries.resolve(target(B)).unwrap().get_field("title"),
        Some("Satin".into())
    );
}

#[test]
fn duplicate_and_invalid_map_renames_keep_the_same_focused_draft() {
    let mut ui = Harness::new();
    let editor = ui.editor("map-key", "1");
    assert!(ui.tree.set_focus_in(ui.mount.root(), editor));
    let id = ui
        .inspector
        .map_drafts("keys")
        .find(|draft| draft.original.as_deref() == Some("1"))
        .unwrap()
        .id;
    ui.queue_input(editor, "02");
    ui.queue_activation("presence");
    let outcomes = ui.deliver_all();
    assert!(
        matches!(outcomes.as_slice(), [InspectorAction::Rejected(issue), InspectorAction::Applied(_)] if issue.code == "map.duplicate_key")
    );
    assert_eq!(ui.inspector.map_draft(id).unwrap().text, "02");
    assert_eq!(ui.tree.focused(), Some(editor));
    assert_eq!(ui.editor("map-key", "1"), editor);
    assert_eq!(ui.tree.kind(editor), Some(&NodeKind::Text("02".into())));
    let outcome = ui.input(editor, "two");
    assert!(matches!(outcome, InspectorAction::Rejected(issue) if issue.code == "map.key_type"));
    assert!(matches!(ui.input(editor, "3"), InspectorAction::Applied(_)));
    assert_eq!(
        ui.inspector.map_draft(id).unwrap().original.as_deref(),
        Some("3")
    );
    assert_eq!(ui.editor("map-key", "3"), editor);
    assert_eq!(ui.tree.focused(), Some(editor));
    assert_eq!(
        ui.entries.resolve(target(A)).unwrap().get_field("keys"),
        Some(object([("2", "two".into()), ("3", "one".into())]))
    );

    let pending = ui.inspector.begin_map_insert("keys").unwrap();
    assert!(ui.inspector.edit_map_key(pending, "4"));
    ui.inspector
        .commit_map_key(
            pending,
            Some("four".into()),
            &mut ReflectedSink(&mut ui.entries),
        )
        .unwrap();
    ui.refresh();
    assert_eq!(
        ui.inspector.map_draft(pending).unwrap().original.as_deref(),
        Some("4")
    );
    ui.inspector
        .remove_map_key(pending, &mut ReflectedSink(&mut ui.entries))
        .unwrap();
    ui.refresh();
    assert!(ui.inspector.map_draft(pending).is_none());
}

#[test]
fn map_delete_precedes_queued_rename_and_authored_actions_keep_their_queue_position() {
    let mut ui = Harness::new();
    let editor = ui.editor("map-key", "1");
    ui.queue_activation("delete_one");
    ui.queue_input(editor, "3");
    ui.queue_activation("presence");
    ui.queue_activation("add_sample");

    let outcomes = ui.deliver_all();
    assert!(matches!(outcomes.as_slice(), [
        InspectorAction::Applied(delete),
        InspectorAction::Handled,
        InspectorAction::Applied(presence),
        InspectorAction::Applied(add),
    ] if delete.applied.path == "keys" && presence.applied.path == "maybe" && add.applied.path == "items"));
    assert_eq!(
        ui.entries.resolve(target(A)).unwrap().get_field("keys"),
        Some(object([("2", "two".into())]))
    );
}

#[test]
fn external_list_reorder_invalidates_rejected_indexed_draft() {
    let mut ui = Harness::new();
    let before = ui.row("field", "0")["id"].clone();
    ui.entries.0.get_mut(&target(A)).unwrap().rejects_item = true;
    let issue = ui
        .inspector
        .write_field(
            "items[0]",
            None,
            99_i64.into(),
            &mut ReflectedSink(&mut ui.entries),
        )
        .unwrap_err();
    assert_eq!(issue.code, "item.locked");

    let entry = ui.entries.0.get_mut(&target(A)).unwrap();
    entry.rejects_item = false;
    let reordered = UiValue::List([20_i64.into(), 10_i64.into()].into());
    assert!(entry.set_field("items", reordered.clone()));
    ui.refresh();

    assert!(
        ui.inspector
            .commit_field_draft("items[0]", None, &mut ReflectedSink(&mut ui.entries))
            .is_err()
    );
    assert_eq!(
        ui.entries.resolve(target(A)).unwrap().get_field("items"),
        Some(reordered)
    );
    assert_ne!(ui.row("field", "0")["id"], before);
}

#[test]
fn closed_pin_masks_both_slots_in_an_existing_fallback() {
    let mut ui = Harness::new();
    ui.tree.push_context_fallback(ContextFallback::new([
        ("document", "foreign-doc".into()),
        ("target", "foreign-target".into()),
    ]));
    ui.inspector.set_pin(InspectorPin::Pinned(A));
    ui.refresh();
    let capture = |ui: &Harness| {
        ui.tree
            .capture_command_context(ui.mount.root(), SeatId::PRIMARY, Some(ui.parts.filter))
            .unwrap()
    };
    let pinned = capture(&ui);
    assert_eq!(
        pinned.slot_typed("target", UiValue::as_str),
        ContextLookup::Found("1")
    );
    assert_eq!(
        pinned.slot_typed("document", UiValue::as_str),
        ContextLookup::Found("5")
    );
    ui.entries.0.remove(&target(A));
    ui.inspector.set_selection(DocumentId(9), [B]);
    ui.refresh();
    assert!(!pinned.is_valid_in(&ui.tree));
    assert_eq!(capture(&ui).slot("target"), ContextLookup::Masked);
    assert_eq!(capture(&ui).slot("document"), ContextLookup::Masked);
    ui.inspector.set_pin(InspectorPin::FollowSelection);
    ui.refresh();
    assert_eq!(
        capture(&ui).slot_typed("document", UiValue::as_str),
        ContextLookup::Found("foreign-doc")
    );
}

#[test]
fn rejection_preserves_text_and_atomic_rollback_replays_the_other_target() {
    let mut ui = Harness::new();
    ui.entries.0.get_mut(&target(B)).unwrap().rejects_title = true;
    ui.inspector.set_selection(DOCUMENT, [A, B]);
    ui.refresh();
    let editor = ui.editor("field", "Fabric");
    assert!(ui.tree.set_focus_in(ui.mount.root(), editor));
    let result = ui.input(editor, "reserved");
    assert!(matches!(result, InspectorAction::Rejected(issue) if issue.code == "name.reserved"));
    assert_eq!(
        ui.row("field", "Fabric")["error"],
        "Choose another fabric name".into()
    );
    assert_eq!(ui.tree.focused(), Some(editor));
    assert_eq!(
        ui.inspector.draft("title", None).unwrap().mode,
        EditMode::Absolute("reserved".into())
    );
    for id in [A, B] {
        assert_eq!(
            ui.entries.resolve(target(id)).unwrap().get_field("title"),
            Some("Cloth".into())
        );
    }
    let entry = ui.entries.0.get_mut(&target(B)).unwrap();
    entry.rejects_title = false;
    assert!(entry.set_field("title", "Host update".into()));
    ui.refresh();
    let issue = ui
        .inspector
        .commit_field_draft("title", None, &mut ReflectedSink(&mut ui.entries))
        .unwrap_err();
    assert_eq!(issue.code, "edit.conflict");
    assert_eq!(
        ui.entries.resolve(target(B)).unwrap().get_field("title"),
        Some("Host update".into())
    );
    assert!(matches!(
        ui.input(editor, "retry"),
        InspectorAction::Applied(_)
    ));
}

fn view_field(ui: &Harness, path: &str) -> fret_inspector::FieldView {
    ui.inspector
        .view()
        .sections
        .into_iter()
        .flat_map(|section| section.fields)
        .find(|field| field.meta.path == path)
        .unwrap()
}

fn favorite_paths(controller: &InspectorController) -> Vec<smol_str::SmolStr> {
    controller
        .view()
        .favorites()
        .iter()
        .map(|field| field.meta.path.clone())
        .collect()
}

#[test]
fn favorites_restore_in_host_order_across_schemas_and_search() {
    let mut entries = Entries(BTreeMap::from([
        (target(A), Entry::new()),
        (target(B), Entry::new()),
    ]));
    entries.0.get_mut(&target(B)).unwrap().schema_name = "Other";
    let entry = SchemaId("Entry".into());
    let other = SchemaId("Other".into());
    let mut controller = InspectorController::default();
    controller.set_favorites(
        entry.clone(),
        ["position", "missing", "title", "position", "items[0]"],
    );
    controller.set_favorites(other.clone(), ["tint", "title"]);
    assert_eq!(
        controller.favorites(entry.clone()),
        ["position", "missing", "title", "items[0]"]
    );
    assert!(controller.view().favorites().is_empty());
    controller.set_selection(DOCUMENT, [A]);
    controller.refresh(&entries);
    assert_eq!(
        favorite_paths(&controller),
        ["position", "title", "items[0]"]
    );
    assert!(controller.is_favorite(entry.clone(), "missing"));

    let revision = controller.structure_revision();
    controller.set_favorites(
        entry.clone(),
        ["position", "missing", "title", "items[0]", "position"],
    );
    assert_eq!(controller.structure_revision(), revision);
    assert!(controller.toggle_favorite(other.clone(), "weight"));
    assert_eq!(controller.structure_revision(), revision);
    assert!(!controller.toggle_favorite(entry.clone(), "title"));
    assert!(controller.toggle_favorite(entry.clone(), "title"));
    assert_eq!(controller.structure_revision(), revision + 2);
    assert_eq!(
        favorite_paths(&controller),
        ["position", "items[0]", "title"]
    );

    let view = controller.view();
    let items = view
        .sections
        .iter()
        .flat_map(|section| &section.fields)
        .find(|field| field.meta.path == "items")
        .unwrap();
    assert_eq!(view.favorites()[1], items.children[0]);
    assert!(items.children[0].favorite);
    assert!(!items.favorite);
    controller
        .folds
        .set(entry.clone(), GroupId("Description".into()), true);
    assert_eq!(
        favorite_paths(&controller),
        ["position", "items[0]", "title"]
    );
    for (filter, expected) in [
        ("  FABRIC ", vec!["title"]),
        ("data", vec!["items[0]"]),
        ("position", vec!["position"]),
        ("no-matching-field", vec![]),
    ] {
        controller.set_filter(filter);
        assert_eq!(favorite_paths(&controller), expected);
    }
    controller.set_filter("");

    // Persist the public lists and restore them on a fresh pane before selecting anything.
    let saved = [entry.clone(), other.clone()].map(|schema| {
        let paths = controller.favorites(schema.clone()).to_vec();
        (schema, paths)
    });
    let mut restored = InspectorController::default();
    for (schema, paths) in saved {
        restored.set_favorites(schema, paths);
    }
    restored.set_selection(DOCUMENT, [B]);
    restored.refresh(&entries);
    assert_eq!(favorite_paths(&restored), ["tint", "title", "weight"]);
    restored.set_selection(DOCUMENT, [A]);
    restored.refresh(&entries);
    assert_eq!(favorite_paths(&restored), ["position", "items[0]", "title"]);

    entries.0.get_mut(&target(A)).unwrap().omitted_field = Some("title");
    restored.refresh(&entries);
    assert_eq!(favorite_paths(&restored), ["position", "items[0]"]);
    assert!(restored.is_favorite(entry.clone(), "title"));
    let revision = restored.structure_revision();
    restored.clear_favorites(other.clone());
    assert_eq!(restored.structure_revision(), revision);
    restored.clear_favorites(entry.clone());
    restored.clear_favorites(entry.clone());
    assert_eq!(restored.structure_revision(), revision + 1);
    assert!(restored.favorites(entry).is_empty());
    assert!(restored.view().favorites().is_empty());
    restored.clear_selection();
    restored.refresh(&entries);
    assert!(restored.view().favorites().is_empty());
}

#[test]
fn favorite_rows_share_drafts_permissions_and_history_with_canonical_rows() {
    let mut ui = Harness::new();
    let schema = SchemaId("Entry".into());
    ui.inspector
        .set_favorites(schema.clone(), ["title", "items", "items[0]"]);
    ui.entries
        .0
        .get_mut(&target(B))
        .unwrap()
        .values
        .insert("title", "Linen".into());
    ui.inspector.set_selection(DOCUMENT, [A, B]);
    ui.refresh();
    let rows = |ui: &Harness| {
        ui.rows()
            .filter(|row| {
                row.get("role").and_then(UiValue::as_str) == Some("field")
                    && row.get("path").and_then(UiValue::as_str) == Some("title")
            })
            .cloned()
            .collect::<Vec<_>>()
    };
    let pair = rows(&ui);
    assert_eq!(pair.len(), 2);
    assert_eq!(pair[0]["in_favorites"], true.into());
    assert_eq!(pair[1]["in_favorites"], false.into());
    assert_ne!(pair[0]["id"], pair[1]["id"]);
    for row in &pair {
        assert_eq!(row["favorite"], true.into());
        assert_eq!(row["state"], "mixed".into());
    }
    let favorite = ui.editor_for_row(pair[0]["id"].as_str().unwrap());
    let canonical = ui.editor_for_row(pair[1]["id"].as_str().unwrap());
    let unique_ids: std::collections::HashSet<_> =
        ui.rows().map(|row| row["id"].as_str().unwrap()).collect();
    assert_eq!(unique_ids.len(), ui.rows().count());
    let mut history = EditHistory::<DocumentEdit>::default();
    let deliver = |ui: &mut Harness,
                   history: &mut EditHistory<DocumentEdit>,
                   source,
                   tx,
                   phase,
                   text: &str| {
        let action = UiAction::SetPath {
            source,
            path: ui.mount.write_binding(source, "value").unwrap().path,
            mode: EditMode::Absolute(text.into()),
            phase,
            reason: fret_core::ChangeReason::Typing,
            source_kind: ChangeSource::Keyboard,
            seat: SeatId::PRIMARY,
            surface: ui.tree.surface_origin(ui.mount.root()),
            tx,
            channel: None,
        };
        ui.parts.handle_action(
            &mut ui.inspector,
            &ui.tree,
            &ui.store,
            &ui.mount,
            &action,
            &mut history.recording(&mut ReflectedSink(&mut ui.entries)),
        )
    };
    let assert_same_view = |ui: &Harness| {
        let canonical = view_field(ui, "title");
        assert_eq!(&ui.inspector.view().favorites()[0], &canonical);
        canonical
    };
    assert_eq!(assert_same_view(&ui).value, Consensus::Mixed);
    for terminal in [EditPhase::Cancel, EditPhase::Commit] {
        let tx = TransactionId::allocate();
        for phase in [EditPhase::Begin, EditPhase::Live] {
            assert_eq!(
                deliver(&mut ui, &mut history, favorite, tx, phase, "Wool"),
                InspectorAction::Handled
            );
            assert_eq!(
                assert_same_view(&ui).draft.unwrap().mode,
                EditMode::Absolute("Wool".into())
            );
            assert_eq!(history.undo_len(), 0);
        }
        ui.refresh();
        for row in rows(&ui) {
            assert_eq!(row["value"], "Wool".into());
        }
        // The canonical editor addresses the same field and cannot take over an active gesture.
        assert_eq!(
            deliver(
                &mut ui,
                &mut history,
                canonical,
                TransactionId::allocate(),
                EditPhase::Commit,
                "Other"
            ),
            InspectorAction::Handled
        );
        let result = deliver(&mut ui, &mut history, favorite, tx, terminal, "Wool");
        if terminal == EditPhase::Cancel {
            assert_eq!(result, InspectorAction::Handled);
            assert_eq!(assert_same_view(&ui).value, Consensus::Mixed);
        } else {
            assert!(
                matches!(result, InspectorAction::Applied(receipt) if receipt.applied.changes.len() == 2)
            );
            assert_eq!(assert_same_view(&ui).value, Consensus::Same("Wool".into()));
        }
        assert!(assert_same_view(&ui).draft.is_none());
        ui.refresh();
    }
    assert_eq!(history.undo_len(), 1);
    assert!(
        history
            .try_undo(|edits| ReflectedSink(&mut ui.entries)
                .apply(edits[0].reversed())
                .map(drop))
            .unwrap()
    );
    ui.refresh();
    assert_eq!(assert_same_view(&ui).value, Consensus::Mixed);

    ui.entries.0.get_mut(&target(B)).unwrap().title_locked = true;
    ui.refresh();
    for source in [favorite, canonical] {
        assert!(
            matches!(deliver(&mut ui, &mut history, source, TransactionId::allocate(), EditPhase::Commit, "Blocked"), InspectorAction::Rejected(issue) if issue.code == "field.read_only")
        );
    }
    assert!(assert_same_view(&ui).read_only);
    assert_eq!(
        assert_same_view(&ui).read_only_reason.as_deref(),
        Some("Locked by permissions")
    );
    ui.entries.0.get_mut(&target(B)).unwrap().title_locked = false;
    ui.inspector.set_field_driven("title", true);
    ui.refresh();
    for source in [favorite, canonical] {
        assert!(
            matches!(deliver(&mut ui, &mut history, source, TransactionId::allocate(), EditPhase::Begin, "Blocked"), InspectorAction::Rejected(issue) if issue.code == "field.read_only")
        );
    }
    assert!(assert_same_view(&ui).driven);
    assert_eq!(history.undo_len(), 0);

    ui.inspector.set_field_driven("title", false);
    ui.entries.0.get_mut(&target(B)).unwrap().rejects_title = true;
    ui.refresh();
    assert!(
        matches!(deliver(&mut ui, &mut history, favorite, TransactionId::allocate(), EditPhase::Commit, "reserved"), InspectorAction::Rejected(issue) if issue.code == "name.reserved")
    );
    assert_eq!(
        assert_same_view(&ui).draft.unwrap().issue.unwrap().code,
        "name.reserved"
    );
    ui.refresh();
    for row in rows(&ui) {
        assert_eq!(row["error_code"], "name.reserved".into());
    }
    assert_eq!(history.undo_len(), 0);

    ui.inspector.set_selection(DOCUMENT, [A]);
    ui.refresh();
    let pair = rows(&ui);
    let favorite = ui.editor_for_row(pair[0]["id"].as_str().unwrap());
    assert!(
        matches!(deliver(&mut ui, &mut history, favorite, TransactionId::allocate(), EditPhase::Commit, "Silk"), InspectorAction::Applied(receipt) if receipt.applied.changes.len() == 1)
    );
    assert_eq!(assert_same_view(&ui).value, Consensus::Same("Silk".into()));
    assert_eq!(history.undo_len(), 1);
}

#[test]
fn mixed_channel_steps_and_scrubs_preserve_offsets_and_absolute_entry_replaces_them() {
    use fret_base::{BaseRuntime, CONTROL_TAGS, WriteOutcome};
    use fret_core::{
        NavDirection, PointerButton, PointerId, SeatId,
        input::PointerPhase,
        semantics::{SemanticActionRequest, SemanticsActions},
    };

    #[derive(Clone, Copy, Debug)]
    enum NumberInput {
        Scrub,
        Arrow(NavDirection),
        Wheel(f32),
        Semantic(SemanticsActions),
        Text,
    }

    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let selection = store.path("selection");
    assert!(
        store.set(
            selection,
            InspectorModel {
                document: DOCUMENT,
                targets: vec![A, B],
            }
            .to_value(),
        )
    );
    let mut entries = Entries(BTreeMap::from([
        (target(A), Entry::new()),
        (target(B), Entry::new()),
    ]));
    entries
        .0
        .get_mut(&target(B))
        .unwrap()
        .values
        .insert("position", UiValue::Vec3([4.0, 5.0, 9.0]));
    model::initialize_rows(&mut store);
    let source = model::SKIN.replace(
        "button(value: \"Edit\",",
        r#"ChannelNumber(
            initial: match channel.value { .Same(n) => n, _ => null },
            name: f"{row.label}/{idx}",
        ) {
            on change(value) => emit edit({ channel: channel.id, number: value })
        }
        button(value: "Edit","#,
    );
    let number = r#"
        component ChannelNumber(initial: Number?, name: String) wraps headless::DragNumber {
            event change(Number?)
            drag_number(value: initial, allow_empty: true, drag_speed: 1.0, wheel_adjust: true) {
                row {
                    frame(test_id: f"{name}/scrub", w: 60dp, h: 20dp, hit: .opaque) as part handle
                    text_input(test_id: f"{name}/entry", w: 60dp, h: 20dp) as part input
                }
            }
        }
    "#;
    let source = model::model_source(&format!("{source}{number}"));
    let mut tags = CONTROL_TAGS.to_vec();
    tags.push(ModelInspectorParts::TAG_SPEC);
    let mut mount = parse_blueprint(&source)
        .unwrap()
        .compile(&tags)
        .unwrap()
        .mount(
            &mut tree,
            &mut store,
            "Main",
            fret_data::patch::MountOptions {
                track_changes: true,
                ..Default::default()
            },
        )
        .unwrap();
    let root = mount.named_node("panel").unwrap();
    let mut parts = ModelInspectorParts::attach(&tree, &store, &mount, root).unwrap();
    let mut controller = InspectorController::default();
    parts
        .publish(&mut controller, &entries, &mut tree, &mut store, &mut mount)
        .unwrap();
    let mut base = BaseRuntime::default();
    base.attach(&mut tree, &mut store, &mount).unwrap();
    let mut edit = |test_id, input, entries: &mut Entries| {
        let surface = mount.root();
        tree.layout(LayoutPass::new(ViewportMetrics::new([600.0, 800.0])));
        let node = mount
            .live_nodes()
            .find(|&node| {
                mount
                    .active_prop(&store, node, "test_id")
                    .as_ref()
                    .and_then(UiValue::as_str)
                    == Some(test_id)
            })
            .unwrap();
        let mut inputs = Vec::new();
        if matches!(input, NumberInput::Scrub) {
            let bounds = tree.visual_bounds(node).unwrap();
            let start = [bounds.x + 10.0, bounds.y + 8.0];
            let distance = tree.gesture_slop(PointerId::Mouse) + 3.0;
            let end = [start[0] + distance, start[1]];
            for (phase, point) in [
                (PointerPhase::Down(PointerButton::Primary), start),
                (PointerPhase::Move([distance, 0.0]), end),
                (PointerPhase::Move([2.0, 0.0]), [end[0] + 2.0, end[1]]),
                (
                    PointerPhase::Up(PointerButton::Primary),
                    [end[0] + 2.0, end[1]],
                ),
            ] {
                inputs.push(phase.at(PointerId::Mouse, point));
            }
        } else if matches!(input, NumberInput::Text) {
            assert!(tree.set_focus_in(surface, node));
            tree.set_text_editing(node, true);
            let len = tree.text_edit(node).unwrap().draft().encode_utf16().count();
            assert!(tree.set_text_selection_utf16(node, [0, len]));
            inputs.extend([
                InputEvent::TextCommit("12".into()),
                InputEvent::KeyDown {
                    stroke: KeyStroke::logical(KeyCode::Enter, Default::default()),
                    repeat: false,
                },
            ]);
        } else {
            assert!(tree.set_focus_in(surface, node));
            match input {
                NumberInput::Arrow(direction) => inputs.push(InputEvent::KeyDown {
                    stroke: KeyStroke::logical(KeyCode::Arrow(direction), Default::default()),
                    repeat: false,
                }),
                NumberInput::Wheel(direction) => {
                    let bounds = tree.visual_bounds(node).unwrap();
                    inputs.push(InputEvent::Wheel {
                        id: PointerId::Mouse,
                        point: [bounds.x + 10.0, bounds.y + 8.0],
                        delta: [0.0, direction],
                        modifiers: Default::default(),
                    });
                }
                NumberInput::Semantic(action) => {
                    // The native adapter supplies the result computed from the projected range.
                    let numeric = tree.semantic_node(node).unwrap().numeric.unwrap();
                    let request = SemanticActionRequest::new(
                        &tree,
                        node,
                        action,
                        numeric.action_value(action, None),
                    );
                    assert!(
                        base.dispatch_semantic(
                            &mut tree,
                            &mut store,
                            surface,
                            SeatId::PRIMARY,
                            request
                        )
                        .is_some()
                    );
                }
                _ => unreachable!(),
            }
        }
        for event in inputs {
            base.dispatch(&mut tree, &mut store, surface, event, Default::default());
        }
        let mut delta = None;
        let batch = store.publish_frame(&mut tree, [&mut mount]).unwrap();
        for request in &batch.actions {
            let proposal = request.edit.as_ref().unwrap();
            let result = parts.handle_action(
                &mut controller,
                &tree,
                &store,
                &mount,
                request,
                &mut ReflectedSink(entries),
            );
            if proposal.phase != EditPhase::Commit {
                assert_eq!(result, InspectorAction::Handled);
                continue;
            }
            let InspectorAction::Applied(receipt) = result else {
                panic!("expected an applied edit, got {result:?}");
            };
            assert_eq!(receipt.applied.changes.len(), 2);
            assert!(delta.is_none(), "duplicate commit for {input:?}");
            delta = Some(if !matches!(input, NumberInput::Text) {
                let EditMode::RelativeDelta(delta) = proposal.mode else {
                    panic!(
                        "expected a relative delta for {input:?}, got {:?}",
                        proposal.mode
                    );
                };
                assert!(batch.actions.iter().any(|request| {
                    request.edit.as_ref().is_some_and(|begin| {
                        begin.tx == proposal.tx && begin.phase == EditPhase::Begin
                    })
                }));
                delta
            } else {
                assert_eq!(proposal.mode, EditMode::Absolute(UiValue::F64(12.0)));
                0.0
            });
            let key = base.edit_key_for_action(&request.action).unwrap();
            let revision = base.state(key.control).unwrap().revision();
            assert!(base.acknowledge_write(
                &mut tree,
                &mut store,
                key,
                WriteOutcome::Accepted {
                    canonical: UiValue::Null,
                    revision
                },
            ));
        }
        delta.unwrap_or_else(|| panic!("expected a published Commit for {input:?}: {batch:?}"))
    };
    let mut expected = [2.0_f32, 5.0];
    for (input, step) in [
        (NumberInput::Arrow(NavDirection::Up), 1.0),
        (NumberInput::Arrow(NavDirection::Down), -1.0),
        (NumberInput::Wheel(-10.0), 1.0),
        (NumberInput::Wheel(10.0), -1.0),
        (NumberInput::Semantic(SemanticsActions::INCREMENT), 1.0),
        (NumberInput::Semantic(SemanticsActions::DECREMENT), -1.0),
    ] {
        assert_eq!(edit("Position/1/entry", input, &mut entries), step);
        expected = expected.map(|before| before + step as f32);
        assert_eq!(
            entries.0[&target(A)].values["position"],
            UiValue::Vec3([1.0, expected[0], 3.0])
        );
        assert_eq!(
            entries.0[&target(B)].values["position"],
            UiValue::Vec3([4.0, expected[1], 9.0])
        );
    }
    assert_eq!(expected, [2.0, 5.0]);
    for _ in 0..2 {
        let delta = edit("Position/1/scrub", NumberInput::Scrub, &mut entries);
        assert!(delta > 0.0);
        expected = expected.map(|before| (f64::from(before) + delta) as f32);
        assert_eq!(
            entries.0[&target(A)].values["position"],
            UiValue::Vec3([1.0, expected[0], 3.0])
        );
        assert_eq!(
            entries.0[&target(B)].values["position"],
            UiValue::Vec3([4.0, expected[1], 9.0])
        );
        let y = |id| match entries.0[&target(id)].values["position"] {
            UiValue::Vec3([_, y, _]) => y,
            ref value => panic!("expected a vector, got {value:?}"),
        };
        assert_eq!(y(B) - y(A), 3.0);
    }
    edit("Position/1/entry", NumberInput::Text, &mut entries);
    assert_eq!(
        entries.0[&target(A)].values["position"],
        UiValue::Vec3([1.0, 12.0, 3.0])
    );
    assert_eq!(
        entries.0[&target(B)].values["position"],
        UiValue::Vec3([4.0, 12.0, 9.0])
    );
}

#[test]
fn generic_read_only_reasons_and_driven_fields_project_independently() {
    let mut ui = Harness::new();
    ui.entries.0.get_mut(&target(A)).unwrap().weight_locked = true;
    ui.refresh();
    let weight = view_field(&ui, "weight");
    assert!(weight.read_only);
    assert_eq!(
        weight.read_only_reason.as_deref(),
        Some("Locked by permissions")
    );
    assert!(!weight.driven);
    ui.inspector.set_field_driven("weight", true);
    ui.refresh();
    assert!(view_field(&ui, "weight").driven);
    ui.inspector.set_field_driven("weight", false);
    ui.refresh();
    assert!(!view_field(&ui, "weight").driven);
    assert!(view_field(&ui, "weight").read_only);
}

#[test]
fn unmounting_an_editor_retires_its_absolute_draft() {
    let mut ui = Harness::new();
    let editor = ui.editor("field", "Fabric");
    let mode = EditMode::Absolute("Pending fabric".into());
    let tx = TransactionId::allocate();
    let surface = ui.tree.surface_origin(ui.mount.root());
    for phase in [EditPhase::Begin, EditPhase::Live] {
        let action = UiAction::SetPath {
            source: editor,
            path: ui.mount.write_binding(editor, "value").unwrap().path,
            mode: mode.clone(),
            phase,
            reason: fret_core::ChangeReason::Typing,
            source_kind: ChangeSource::Keyboard,
            seat: SeatId::PRIMARY,
            surface,
            tx,
            channel: None,
        };
        assert_eq!(
            ui.parts.handle_action(
                &mut ui.inspector,
                &ui.tree,
                &ui.store,
                &ui.mount,
                &action,
                &mut ReflectedSink(&mut ui.entries)
            ),
            InspectorAction::Handled
        );
    }
    assert!(ui.inspector.draft("title", None).is_some());
    ui.inspector.set_filter("Indices");
    ui.refresh();
    assert!(!ui.mount.is_live_node(editor));
    assert!(ui.inspector.draft("title", None).is_none());
    ui.inspector.set_filter("");
    ui.refresh();
    assert_eq!(ui.row("field", "Fabric")["value"], UiValue::from("Cloth"));
}

#[test]
fn consensus_keeps_null_distinct_and_reports_per_axis_keyframes_and_inheritance() {
    let mut ui = Harness::new();
    ui.inspector.set_selection(DOCUMENT, [A, B]);
    ui.refresh();
    assert_eq!(view_field(&ui, "maybe").value, Consensus::SameNull);
    let b = ui.entries.0.get_mut(&target(B)).unwrap();
    b.values.insert("maybe", "some".into());
    b.values.insert("offset", UiValue::Vec2([4.0, 9.0]));
    b.values.insert("position", UiValue::Vec3([1.0, 2.0, 4.0]));
    b.values
        .insert("rotation", UiValue::Vec4([1.0, 2.0, 3.0, 5.0]));
    b.values.insert(
        "tint",
        UiValue::Color(Color::from_linear(2.0, 0.5, 0.25, 0.5)),
    );
    ui.refresh();
    assert_eq!(view_field(&ui, "maybe").value, Consensus::Mixed);
    for path in ["offset", "position", "rotation", "tint"] {
        let field = view_field(&ui, path);
        assert_eq!(field.value, Consensus::Mixed);
        assert!(matches!(field.channels[0].value, Consensus::Same(_)));
        assert_eq!(field.channels.last().unwrap().value, Consensus::Mixed);
    }

    for (keyframe, animated, mark) in [
        (None, false, KeyframeMark::Unsupported),
        (Some(None), false, KeyframeMark::Unanimated),
        (Some(None), true, KeyframeMark::AnimatedUnkeyed),
        (Some(Some(1.0.into())), true, KeyframeMark::KeyedAtPlayhead),
    ] {
        for entry in ui.entries.0.values_mut() {
            entry.keyframes = keyframe
                .clone()
                .map(|key| key.into_iter().map(|value| (0, value)).collect());
            entry.animated = animated;
        }
        ui.refresh();
        assert_eq!(view_field(&ui, "weight").keyframe, Consensus::Same(mark));
    }
    ui.entries.0.get_mut(&target(A)).unwrap().keyframes = Some(BTreeMap::new());
    ui.refresh();
    assert_eq!(view_field(&ui, "weight").keyframe, Consensus::Mixed);
    ui.inspector
        .toggle_keyframe("weight", &mut ReflectedSink(&mut ui.entries))
        .unwrap();
    ui.refresh();
    assert_eq!(
        view_field(&ui, "weight").keyframe,
        Consensus::Same(KeyframeMark::KeyedAtPlayhead)
    );
    assert_eq!(
        view_field(&ui, "weight").override_state,
        Consensus::Same(OverrideState::Overridden)
    );
    let mut history = EditHistory::<DocumentEdit>::default();
    ui.inspector
        .revert_override(
            "weight",
            &mut history.recording(&mut ReflectedSink(&mut ui.entries)),
        )
        .unwrap();
    ui.refresh();
    assert_eq!(
        view_field(&ui, "weight").override_state,
        Consensus::Same(OverrideState::Inherited)
    );
    assert_eq!(
        view_field(&ui, "weight").value,
        Consensus::Same(17.0.into())
    );
    assert!(
        history
            .try_undo(|edits| {
                let [edit] = edits else {
                    panic!("expected one document edit")
                };
                ReflectedSink(&mut ui.entries)
                    .apply(edit.reversed())
                    .map(drop)
            })
            .unwrap()
    );
    ui.refresh();
    assert_eq!(
        view_field(&ui, "weight").value,
        Consensus::Same(42.0.into())
    );
    ui.entries.0.remove(&target(B));
    ui.refresh();
    assert!(
        matches!(view_field(&ui, "maybe").value, Consensus::Unavailable(reason) if reason.0 == "target.unavailable")
    );
}

#[test]
fn keyframe_history_replays_at_the_captured_frame_after_the_playhead_moves() {
    let mut ui = Harness::new();
    let entry = ui.entries.0.get_mut(&target(A)).unwrap();
    entry.playhead = 10;
    entry.keyframes.as_mut().unwrap().insert(20, 42.0.into());
    ui.refresh();

    let mut history = EditHistory::<DocumentEdit>::default();
    ui.inspector
        .toggle_keyframe(
            "weight",
            &mut history.recording(&mut ReflectedSink(&mut ui.entries)),
        )
        .unwrap();
    let entry = ui.entries.0.get_mut(&target(A)).unwrap();
    assert_eq!(
        entry.keyframes,
        Some(BTreeMap::from([(10, 42.0.into()), (20, 42.0.into())]))
    );
    entry.playhead = 20;
    ui.refresh();

    assert!(
        history
            .try_undo(|edits| {
                let [edit] = edits else {
                    panic!("expected one document edit")
                };
                ReflectedSink(&mut ui.entries)
                    .apply(edit.reversed())
                    .map(drop)
            })
            .unwrap()
    );
    assert_eq!(
        ui.entries.0[&target(A)].keyframes,
        Some(BTreeMap::from([(20, 42.0.into())]))
    );
    assert!(
        history
            .try_redo(|edits| {
                let [edit] = edits else {
                    panic!("expected one document edit")
                };
                ReflectedSink(&mut ui.entries).apply(edit.clone()).map(drop)
            })
            .unwrap()
    );
    assert_eq!(
        ui.entries.0[&target(A)].keyframes,
        Some(BTreeMap::from([(10, 42.0.into()), (20, 42.0.into())]))
    );

    // The inspector still shows frame 20 when the playhead moves before dispatch.
    ui.entries.0.get_mut(&target(A)).unwrap().playhead = 10;
    ui.inspector
        .toggle_keyframe("weight", &mut ReflectedSink(&mut ui.entries))
        .unwrap();
    assert_eq!(
        ui.entries.0[&target(A)].keyframes,
        Some(BTreeMap::from([(10, 42.0.into())]))
    );
}

#[test]
fn option_list_and_canvas_transactions_share_the_same_document_sink() {
    let mut ui = Harness::new();
    assert!(matches!(
        ui.activate("presence"),
        InspectorAction::Applied(_)
    ));
    assert_eq!(
        view_field(&ui, "maybe").presence,
        Some(Consensus::Same(true))
    );
    assert!(matches!(
        ui.activate("presence"),
        InspectorAction::Applied(_)
    ));
    assert_eq!(
        view_field(&ui, "maybe").presence,
        Some(Consensus::Same(false))
    );
    for button in ["add_sample", "move_third", "remove_first"] {
        assert!(matches!(ui.activate(button), InspectorAction::Applied(_)));
    }
    assert_eq!(
        view_field(&ui, "items").value,
        Consensus::Same(UiValue::List([0_i64.into(), 20_i64.into()].into()))
    );
    let curve_widget = FieldWidget {
        part: "bezier".into(),
        kind: FieldWidgetKind::Curve1D,
    };
    let gradient_widget = FieldWidget {
        part: "ramp".into(),
        kind: FieldWidgetKind::Gradient,
    };
    ui.inspector
        .widgets
        .register_tag("Curve1D", curve_widget.clone());
    ui.inspector
        .widgets
        .tag_field(SchemaId("Entry".into()), "curve", "Curve1D");
    ui.inspector
        .widgets
        .register_kind(FieldKindId::List, gradient_widget.clone());
    assert_eq!(view_field(&ui, "curve").widget, Some(curve_widget));
    assert_eq!(view_field(&ui, "ramp").widget, Some(gradient_widget));

    let mut curve = BezierCurve::new(0.0..=1.0, 0.0..=1.0).unwrap();
    let key = curve.add_key([0.5, 0.2]).unwrap();
    let mut curve_history = EditHistory::<DocumentEdit>::default();
    let curve_gesture = ui
        .inspector
        .begin_curve("curve", &mut curve)
        .unwrap()
        .unwrap();
    assert!(curve.drag_key(key, [0.6, 0.4]));
    assert!(curve.drag_key(key, [0.7, 0.6]));
    ui.inspector
        .commit_curve(
            "curve",
            &mut curve,
            curve_gesture,
            |curve| {
                UiValue::List(
                    curve
                        .keys()
                        .iter()
                        .map(|key| UiValue::Vec2(key.position))
                        .collect(),
                )
            },
            &mut curve_history.recording(&mut ReflectedSink(&mut ui.entries)),
        )
        .unwrap()
        .unwrap();
    assert_eq!(curve.active_gesture(), None);
    assert!(
        curve_history
            .try_undo(|edits| {
                let [edit] = edits else {
                    panic!("expected one document edit")
                };
                ReflectedSink(&mut ui.entries)
                    .apply(edit.reversed())
                    .map(drop)
            })
            .unwrap()
    );
    assert!(curve_history.undo_entry().is_none());
    assert_eq!(
        ui.entries.resolve(target(A)).unwrap().get_field("curve"),
        Some(UiValue::List([UiValue::Vec2([0.5, 0.2])].into()))
    );

    let mut gradient = GradientRamp::new(Color::WHITE, Color::TRANSPARENT).unwrap();
    let mut ramp_history = EditHistory::<DocumentEdit>::default();
    let ramp_gesture = ui
        .inspector
        .begin_gradient("ramp", &mut gradient)
        .unwrap()
        .unwrap();
    let stop = gradient.add_stop(0.3).unwrap();
    assert!(gradient.set_offset(stop, 0.6));
    assert!(gradient.set_color(stop, Color::from_linear(2.0, 0.5, 0.25, 0.4)));
    ui.inspector
        .commit_gradient(
            "ramp",
            &mut gradient,
            ramp_gesture,
            |ramp| UiValue::List(ramp.stops().iter().map(|stop| stop.color.into()).collect()),
            &mut ramp_history.recording(&mut ReflectedSink(&mut ui.entries)),
        )
        .unwrap()
        .unwrap();
    assert_eq!(gradient.active_gesture(), None);
    assert!(
        ramp_history
            .try_undo(|edits| {
                let [edit] = edits else {
                    panic!("expected one document edit")
                };
                ReflectedSink(&mut ui.entries)
                    .apply(edit.reversed())
                    .map(drop)
            })
            .unwrap()
    );
    assert!(ramp_history.undo_entry().is_none());
    assert_eq!(
        ui.entries.resolve(target(A)).unwrap().get_field("ramp"),
        Some(UiValue::List(
            [Color::WHITE.into(), Color::TRANSPARENT.into()].into()
        ))
    );
}
