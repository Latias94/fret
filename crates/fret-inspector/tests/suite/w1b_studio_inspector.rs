use std::{borrow::Cow, collections::BTreeMap};

use fret_base::{BaseRuntime, CONTROL_TAGS, TreeViewSkin};
use fret_core::{
    EditMode, InputEvent, PointerButton, PointerId, UiTree, UiValue,
    layout::{LayoutPass, ViewportMetrics},
    text::TextLayoutCache,
};
use fret_data::{
    DataStore, FieldKind, FieldMeta, UiReflect, UiSchema, parse_blueprint, patch::MountOptions,
};
use fret_inspector::{
    Consensus, DocumentId, GroupId, InspectorController, InspectorTargets, ReflectedSink, SchemaId,
    TargetId, TargetRef,
    asset::{
        ASSET_CLEAR_ACTION, ASSET_PICK_ACTION, ASSET_PICKER_TAG, AssetCatalog, AssetId, AssetInfo,
        AssetPicker, AssetPickerConfig,
    },
};
use fret_render::Color;

struct SimpleTarget {
    schema: UiSchema,
    values: BTreeMap<&'static str, UiValue>,
}

impl UiReflect for SimpleTarget {
    fn schema(&self) -> Cow<'static, UiSchema> {
        Cow::Owned(self.schema.clone())
    }

    fn get_field(&self, path: &str) -> Option<UiValue> {
        self.values.get(path).cloned()
    }

    fn set_field(&mut self, path: &str, value: UiValue) -> bool {
        let key = match path {
            "transform.x" => "transform.x",
            "intensity" => "intensity",
            "roughness" => "roughness",
            "tint" => "tint",
            "albedo" => "albedo",
            _ => return false,
        };
        self.values.insert(key, value);
        true
    }
}

struct MapTargets(BTreeMap<TargetRef, SimpleTarget>);

impl InspectorTargets for MapTargets {
    fn resolve(&self, target: TargetRef) -> Option<&dyn UiReflect> {
        self.0.get(&target).map(|entry| entry as &dyn UiReflect)
    }

    fn resolve_mut(&mut self, target: TargetRef) -> Option<&mut dyn UiReflect> {
        self.0
            .get_mut(&target)
            .map(|entry| entry as &mut dyn UiReflect)
    }
}

fn float_meta(
    path: &str,
    label: &str,
    category: &str,
    min: Option<f64>,
    max: Option<f64>,
    read_only: bool,
) -> FieldMeta {
    FieldMeta {
        path: path.into(),
        label: label.into(),
        kind: FieldKind::Float {
            min,
            max,
            drag_speed: 0.1,
        },
        read_only,
        category: Some(category.into()),
        unit: None,
        precision: None,
        step: Some(0.1),
        tooltip: None,
    }
}

fn color_meta(path: &str, label: &str, category: &str) -> FieldMeta {
    FieldMeta {
        path: path.into(),
        label: label.into(),
        kind: FieldKind::Color,
        read_only: false,
        category: Some(category.into()),
        unit: None,
        precision: None,
        step: None,
        tooltip: None,
    }
}

#[test]
fn heterogeneous_multi_select_intersects_schemas_and_supports_fuzzy_subsequence_filter() {
    let doc = DocumentId(1);
    let light_ref = TargetRef {
        document: doc,
        target: TargetId(10),
    };
    let mesh_ref = TargetRef {
        document: doc,
        target: TargetId(20),
    };

    let light = SimpleTarget {
        schema: UiSchema {
            type_name: "Light".into(),
            fields: vec![
                float_meta(
                    "transform.x",
                    "Transform X",
                    "Transform",
                    Some(-100.0),
                    Some(100.0),
                    false,
                ),
                float_meta(
                    "intensity",
                    "Intensity",
                    "Light",
                    Some(0.0),
                    Some(50.0),
                    false,
                ),
                color_meta("tint", "Tint", "Common"),
            ],
        },
        values: [
            ("transform.x", UiValue::F64(5.0)),
            ("intensity", UiValue::F64(10.0)),
            (
                "tint",
                UiValue::Color(Color::from_linear(0.25, 0.5, 1.0, 0.75)),
            ),
        ]
        .into(),
    };
    let mesh = SimpleTarget {
        schema: UiSchema {
            type_name: "Mesh".into(),
            fields: vec![
                float_meta(
                    "transform.x",
                    "Transform X",
                    "Transform",
                    Some(-50.0),
                    Some(200.0),
                    true,
                ),
                float_meta(
                    "roughness",
                    "Roughness",
                    "Surface",
                    Some(0.0),
                    Some(1.0),
                    false,
                ),
                color_meta("tint", "Tint", "Common"),
            ],
        },
        values: [
            ("transform.x", UiValue::F64(15.0)),
            ("roughness", UiValue::F64(0.5)),
            (
                "tint",
                UiValue::Color(Color::from_linear(0.25, 0.5, 1.0, 0.75)),
            ),
        ]
        .into(),
    };

    let targets = MapTargets([(light_ref, light), (mesh_ref, mesh)].into());
    let mut inspector = InspectorController::default();
    inspector.set_selection(doc, [TargetId(10), TargetId(20)]);
    inspector.refresh(&targets);

    let view = inspector.view();
    assert_eq!(view.schema, Some(SchemaId("Light+Mesh".into())));
    let paths: Vec<&str> = view
        .sections
        .iter()
        .flat_map(|s| s.fields.iter().map(|f| f.meta.path.as_str()))
        .collect();
    assert!(paths.contains(&"transform.x"));
    assert!(paths.contains(&"tint"));
    assert!(!paths.contains(&"intensity"));
    assert!(!paths.contains(&"roughness"));

    // Conservative bounds intersection: max(min) = -50, min(max) = 100; read_only = true.
    let tx = view
        .sections
        .iter()
        .flat_map(|s| s.fields.iter())
        .find(|f| f.meta.path == "transform.x")
        .unwrap();
    assert!(tx.meta.read_only);
    assert_eq!(
        tx.meta.kind,
        FieldKind::Float {
            min: Some(-50.0),
            max: Some(100.0),
            drag_speed: 0.1,
        }
    );
    assert_eq!(tx.value, Consensus::Mixed);

    // Subsequence fuzzy filter: "tx" matches "Transform X" while hiding "Tint".
    inspector.set_filter("tx");
    let filtered = inspector.view();
    let filtered_paths: Vec<&str> = filtered
        .sections
        .iter()
        .flat_map(|s| s.fields.iter().map(|f| f.meta.path.as_str()))
        .collect();
    assert_eq!(filtered_paths, vec!["transform.x"]);
    assert_eq!(filtered.sections[0].id, GroupId("Transform".into()));
}

#[test]
fn color_exposure_applies_relative_ev_and_linear_scale_preserving_alpha() {
    let doc = DocumentId(2);
    let a = TargetRef {
        document: doc,
        target: TargetId(1),
    };
    let b = TargetRef {
        document: doc,
        target: TargetId(2),
    };
    let schema = UiSchema {
        type_name: "Light".into(),
        fields: vec![color_meta("albedo", "Albedo", "Look")],
    };
    let mut targets = MapTargets(
        [
            (
                a,
                SimpleTarget {
                    schema: schema.clone(),
                    values: [(
                        "albedo",
                        UiValue::Color(Color::from_linear(0.25, 0.5, 0.1, 0.8)),
                    )]
                    .into(),
                },
            ),
            (
                b,
                SimpleTarget {
                    schema,
                    values: [(
                        "albedo",
                        UiValue::Color(Color::from_linear(0.5, 0.25, 0.2, 0.4)),
                    )]
                    .into(),
                },
            ),
        ]
        .into(),
    );

    let mut inspector = InspectorController::default();
    inspector.set_selection(doc, [TargetId(1), TargetId(2)]);
    inspector.refresh(&targets);

    let mut sink = ReflectedSink(&mut targets);
    inspector
        .apply_field_mode("albedo", None, EditMode::RelativeDelta(1.0), &mut sink)
        .unwrap();
    let out1 = targets.0[&a].values["albedo"].as_color().unwrap();
    assert!((out1.r - 0.5).abs() < 1e-5);
    assert!((out1.g - 1.0).abs() < 1e-5);
    assert!((out1.b - 0.2).abs() < 1e-5);
    assert!((out1.a - 0.8).abs() < 1e-5);

    let out2 = targets.0[&b].values["albedo"].as_color().unwrap();
    assert!((out2.r - 1.0).abs() < 1e-5);
    assert!((out2.g - 0.5).abs() < 1e-5);
    assert!((out2.b - 0.4).abs() < 1e-5);
    assert!((out2.a - 0.4).abs() < 1e-5);

    inspector.refresh(&targets);
    let mut sink = ReflectedSink(&mut targets);
    inspector
        .apply_field_mode("albedo", None, EditMode::ScaleRatio(0.5), &mut sink)
        .unwrap();
    let scaled1 = targets.0[&a].values["albedo"].as_color().unwrap();
    assert!((scaled1.r - 0.25).abs() < 1e-5);
    assert!((scaled1.g - 0.5).abs() < 1e-5);
    assert!((scaled1.a - 0.8).abs() < 1e-5);
}

#[test]
fn asset_browser_marquee_selects_offscreen_virtual_rows_across_scroll() {
    const SKIN: &str = include_str!("../fixtures/asset_picker.fret");
    let catalog = AssetCatalog::new((1..=20).map(|i| AssetInfo {
        id: AssetId(i),
        reference: format!("models/item_{i:02}").into(),
        name: format!("Item {i:02}").into(),
        asset_type: "Mesh".into(),
    }))
    .unwrap();
    let field = FieldKind::Asset {
        types: vec!["Mesh".into()],
    };

    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut runtime = BaseRuntime::default();
    let mut text = TextLayoutCache::new();
    let mut tags = CONTROL_TAGS.to_vec();
    tags.push(ASSET_PICKER_TAG);
    let source = SKIN
        .replace("cabinet.choose", ASSET_PICK_ACTION)
        .replace("cabinet.unlink", ASSET_CLEAR_ACTION);
    let module = parse_blueprint(&source).unwrap().compile(&tags).unwrap();
    let mut mount = module
        .mount(
            &mut tree,
            &mut store,
            "ReferenceCabinet",
            MountOptions {
                track_changes: true,
                ..Default::default()
            },
        )
        .unwrap();
    runtime.attach(&mut tree, &mut store, &mount).unwrap();
    let cabinet_node = tree.find_by_key(mount.root(), "cabinet").unwrap();
    let mut picker = AssetPicker::attach(
        &mut tree,
        &mut store,
        &mut runtime,
        &mount,
        cabinet_node,
        TreeViewSkin::new(module, "InventoryCard", 5).with_overscan(0),
        AssetPickerConfig::default(),
    )
    .unwrap();
    picker
        .refresh(
            &mut tree,
            &mut store,
            &mut runtime,
            &mut mount,
            &catalog,
            &field,
            "",
        )
        .unwrap();
    let layout = |tree: &mut UiTree,
                  store: &mut DataStore,
                  runtime: &mut BaseRuntime,
                  picker: &mut AssetPicker,
                  text: &mut TextLayoutCache| {
        tree.layout(LayoutPass::new(ViewportMetrics::new([420.0, 250.0])).with_text(text, 1.0));
        picker.refresh_layout(tree, store, runtime).unwrap();
        tree.layout(LayoutPass::new(ViewportMetrics::new([420.0, 250.0])).with_text(text, 1.0));
    };
    layout(&mut tree, &mut store, &mut runtime, &mut picker, &mut text);

    let viewport = tree.find_by_key(mount.root(), "viewport").unwrap();
    let rect = tree.visual_bounds(viewport).unwrap();
    let results_id = runtime.control(picker.parts().results).unwrap();

    // Start marquee in blank bottom margin at scroll=0, then scroll down so early rows unmount,
    // and release near the bottom of the viewport.
    let start = [rect.x + rect.width - 4.0, rect.y + 4.0];
    let end = [rect.x + 12.0, rect.y + rect.height - 6.0];
    picker
        .dispatch(
            &mut tree,
            &mut store,
            &mut runtime,
            &mut mount,
            &catalog,
            InputEvent::PointerDown {
                id: PointerId::Mouse,
                point: start,
                button: PointerButton::Primary,
            },
            Default::default(),
        )
        .unwrap();
    assert!(picker.marquee().is_some());

    // Scroll far down so item 1 unmounts while dragging.
    let _ = tree.set_scroll_offset(viewport, [0.0, 240.0]);
    layout(&mut tree, &mut store, &mut runtime, &mut picker, &mut text);
    let view = runtime.tree_view(results_id).unwrap();
    assert!(
        view.row_node("1").is_none(),
        "item 1 must be unmounted after scrolling down"
    );

    picker
        .dispatch(
            &mut tree,
            &mut store,
            &mut runtime,
            &mut mount,
            &catalog,
            InputEvent::PointerMove {
                id: PointerId::Mouse,
                point: end,
                delta: [end[0] - start[0], end[1] - start[1]],
            },
            Default::default(),
        )
        .unwrap();
    picker
        .dispatch(
            &mut tree,
            &mut store,
            &mut runtime,
            &mut mount,
            &catalog,
            InputEvent::PointerUp {
                id: PointerId::Mouse,
                point: end,
                button: PointerButton::Primary,
            },
            Default::default(),
        )
        .unwrap();

    assert!(picker.marquee().is_none());
    let mut selected: Vec<AssetId> = picker.selection().iter().copied().collect();
    selected.sort_unstable();
    assert!(
        selected.contains(&AssetId(1)) && selected.len() >= 8,
        "marquee must include scrolled-offscreen virtual rows, got {selected:?}"
    );
}
