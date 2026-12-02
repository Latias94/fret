use std::{borrow::Cow, collections::HashMap, sync::Arc};

use fret_core::{
    ChangeSource, InputEvent, InputResponse, NodeId, NodeKind, NodeStyle, PointerButton, PointerId,
    SeatId, SurfaceOrigin, UiAction, UiTree, UiValue,
    input::{DropZone, KeyCode, KeyStroke, PointerPhase},
    layout::{LayoutPass, Length, ViewportMetrics},
};
use fret_data::{
    DataStore, FieldKind, UiBlueprint, UiReflect, UiSchema,
    asset::{AssetBytes, AssetUri, LoadOutcome, MemoryAssetProvider, PackageRoots, load_blueprint},
    fret_schema,
};
use fret_widgets::{
    BuiltInspector, EditHistory, InspectTarget, InspectorEdit, TargetId, Widgets,
    asset::{AssetAssignment, AssetCatalog, AssetId, AssetInfo, AssetPicker, asset_drag_payload},
    property_inspector::{CollectionEdit, InspectorReplayError},
};

const STAGE: AssetId = AssetId(u64::MAX);
const SCENE: AssetId = AssetId(52);
const OPTICS: AssetId = AssetId(73);
const A: TargetId = TargetId(101);
const B: TargetId = TargetId(102);

fn asset(id: AssetId, reference: &str, name: &str, asset_type: &str) -> AssetInfo {
    AssetInfo {
        id,
        reference: reference.into(),
        name: name.into(),
        asset_type: asset_type.into(),
    }
}

fn catalog() -> AssetCatalog {
    AssetCatalog::new([
        asset(STAGE, "meshes/stage", "Stage", "Mesh"),
        asset(SCENE, "meshes/scene", "Scène", "Mesh"),
        asset(OPTICS, "materials/optics", "Optics", "Material"),
    ])
    .unwrap()
}

#[derive(Default)]
struct Preview {
    mesh: String,
    accepted_type: Option<&'static str>,
    customizable: bool,
    local_mesh: Option<UiValue>,
    keyframe: Option<UiValue>,
    details: Option<UiValue>,
    details_mesh_is_text: bool,
    locked: bool,
    writes: usize,
}

impl UiReflect for Preview {
    fn schema(&self) -> Cow<'static, UiSchema> {
        let mesh = || FieldKind::Asset {
            types: vec![self.accepted_type.unwrap_or("Mesh").into()],
        };
        let details_mesh = if self.details_mesh_is_text {
            FieldKind::String
        } else {
            mesh()
        };
        let details = fret_schema!("Details";
            "mesh" => "Details Mesh", details_mesh;
            "note" => "Note", FieldKind::String;
        );
        Cow::Owned(fret_schema!("Preview";
            "mesh" => "Preview Mesh", mesh();
            "details" => "Details", FieldKind::Optional(Box::new(FieldKind::Record(details)));
        ))
    }

    fn get_field(&self, path: &str) -> Option<UiValue> {
        match path {
            "mesh" => Some(
                self.local_mesh
                    .clone()
                    .unwrap_or_else(|| self.mesh.as_str().into()),
            ),
            "details" => Some(self.details.clone().unwrap_or_default()),
            _ => self
                .details
                .as_ref()?
                .as_object()?
                .get(path.strip_prefix("details.")?)
                .cloned(),
        }
    }

    fn set_field(&mut self, path: &str, value: UiValue) -> bool {
        self.writes += 1;
        if path == "details" && value.as_object().is_some() {
            self.details = Some(value);
            return true;
        }
        if path == "mesh"
            && !self.locked
            && let Some(value) = value.as_str()
        {
            self.mesh = value.to_owned();
            return true;
        }
        false
    }

    fn field_override(&self, path: &str) -> Option<Option<UiValue>> {
        (path == "mesh" && self.customizable).then(|| self.local_mesh.clone())
    }

    fn set_field_override(&mut self, path: &str, value: Option<UiValue>) -> bool {
        if path != "mesh" || !self.customizable {
            return false;
        }
        self.writes += 1;
        self.local_mesh = value;
        true
    }

    fn field_keyframe(&self, path: &str) -> Option<Option<UiValue>> {
        (path == "mesh" && self.customizable).then(|| self.keyframe.clone())
    }

    fn set_field_keyframe(&mut self, path: &str, value: Option<UiValue>) -> bool {
        if path != "mesh" || !self.customizable {
            return false;
        }
        self.writes += 1;
        self.keyframe = value;
        true
    }

    fn set_present(&mut self, path: &str, present: bool) -> bool {
        if path != "details" || present {
            return false;
        }
        self.writes += 1;
        self.details = None;
        true
    }

    fn read_only_reason(&self, path: &str) -> Option<smol_str::SmolStr> {
        (path == "mesh" && self.locked).then(|| "Locked preview".into())
    }
}

struct Document(HashMap<TargetId, Preview>);

impl InspectTarget for Document {
    fn resolve(&self, id: TargetId) -> Option<&dyn UiReflect> {
        self.0.get(&id).map(|preview| preview as &dyn UiReflect)
    }

    fn resolve_mut(&mut self, id: TargetId) -> Option<&mut dyn UiReflect> {
        self.0
            .get_mut(&id)
            .map(|preview| preview as &mut dyn UiReflect)
    }
}

fn studio(entry: &'static str) -> UiBlueprint {
    let mut roots = PackageRoots::new();
    roots.insert("@fret-ui/studio").unwrap();
    let mut provider = MemoryAssetProvider::new(roots);
    let entry_uri = "@fret-ui/studio/asset-picker-test.fret";
    for (uri, source) in [
        (
            "@fret-ui/studio/components/property_row.fret",
            &include_bytes!("../../../registries/fret-ui-studio/components/property_row.fret")[..],
        ),
        (
            "@fret-ui/studio/themes/light.fret",
            &include_bytes!("../../../registries/fret-ui-studio/themes/light.fret")[..],
        ),
        (
            "@fret-ui/studio/components/asset_picker_popover.fret",
            &include_bytes!(
                "../../../registries/fret-ui-studio/components/asset_picker_popover.fret"
            )[..],
        ),
        (entry_uri, entry.as_bytes()),
    ] {
        provider.insert(uri, AssetBytes::Static(source)).unwrap();
    }
    let LoadOutcome::Ready(blueprint) =
        load_blueprint(&mut provider, &AssetUri::new(entry_uri).unwrap()).unwrap()
    else {
        panic!("the memory provider should return the complete skin");
    };
    blueprint
}

struct InspectorFixture {
    tree: UiTree,
    store: DataStore,
    widgets: Widgets,
    inspector: BuiltInspector,
    document: Document,
    history: EditHistory<InspectorEdit>,
    catalog: AssetCatalog,
}

impl InspectorFixture {
    fn new(ids: &[TargetId]) -> Self {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let mut widgets = Widgets::default();
        let document = Document([(A, Preview::default()), (B, Preview::default())].into());
        let skin = studio(
            "import \"components/asset_picker_popover.fret\"\nimport \"themes/light.fret\"\n",
        );
        let inspector =
            BuiltInspector::from_targets(&mut tree, &mut store, &mut widgets, &document, ids, skin)
                .unwrap();
        Self {
            tree,
            store,
            widgets,
            inspector,
            document,
            history: EditHistory::new(16),
            catalog: catalog(),
        }
    }

    fn target(&self) -> NodeId {
        self.inspector.editor_node("mesh", None).unwrap()
    }

    fn find(&self, key: &str) -> NodeId {
        self.tree.find_by_key(self.inspector.root, key).unwrap()
    }

    fn refresh(&mut self) {
        self.inspector
            .refresh_targets_with_assets(
                &mut self.tree,
                &mut self.store,
                &mut self.widgets,
                &self.document,
                &self.catalog,
            )
            .unwrap();
    }

    fn layout(&mut self) {
        let pass = || LayoutPass::new(ViewportMetrics::new([720.0, 480.0]));
        self.tree.layout(pass());
        self.widgets.sync_layout(&mut self.tree);
        self.tree.layout(pass());
    }

    fn drain(&mut self, response: &mut InputResponse) {
        let _ = self
            .inspector
            .drain_target_actions_with_assets(
                &mut self.tree,
                &mut self.store,
                &mut self.widgets,
                &mut self.document,
                &mut self.history,
                &self.catalog,
                response,
            )
            .unwrap();
    }

    fn send(&mut self, event: InputEvent) -> InputResponse {
        let mut response = self.widgets.dispatch(
            &mut self.tree,
            self.inspector.root,
            event,
            Default::default(),
        );
        self.drain(&mut response);
        response
    }

    fn click(&mut self, node: NodeId) {
        self.layout();
        let bounds = self.tree.visual_bounds(node).unwrap();
        let point = [
            bounds.x + bounds.width * 0.5,
            bounds.y + bounds.height * 0.5,
        ];
        let down = PointerPhase::Down(PointerButton::Primary);
        let up = PointerPhase::Up(PointerButton::Primary);
        assert!(self.send(down.at(PointerId::Mouse, point)).consumed);
        let _ = self.send(up.at(PointerId::Mouse, point));
    }

    fn assign(&mut self, assignment: AssetAssignment) -> bool {
        self.inspector
            .assign_asset(
                &mut self.tree,
                &mut self.store,
                &mut self.widgets,
                &mut self.document,
                &mut self.history,
                &self.catalog,
                "mesh",
                assignment,
            )
            .unwrap()
    }

    fn undo(&mut self) -> Result<bool, InspectorReplayError> {
        self.history.try_undo(|edits| {
            InspectorEdit::try_undo_with_assets(edits, &mut self.document, &self.catalog)
        })
    }

    fn redo(&mut self) -> Result<bool, InspectorReplayError> {
        self.history.try_redo(|edits| {
            InspectorEdit::try_redo_with_assets(edits, &mut self.document, &self.catalog)
        })
    }

    fn allows(&self, asset: AssetId) -> bool {
        self.inspector.allows_asset_drop(
            &self.document,
            &self.catalog,
            self.target(),
            &asset_drag_payload(asset),
            DropZone::Inside,
        )
    }

    fn drop_asset(&mut self, asset: AssetId) -> bool {
        let action = UiAction::DragDrop {
            source: None,
            target: self.target(),
            payload: asset_drag_payload(asset),
            zone: DropZone::Inside,
            source_kind: ChangeSource::Mouse,
            surface: SurfaceOrigin {
                tree: self.tree.id(),
                root: self.inspector.root,
            },
        };
        self.inspector
            .apply_asset_drop(
                &mut self.tree,
                &mut self.store,
                &mut self.widgets,
                &mut self.document,
                &mut self.history,
                &self.catalog,
                &action,
            )
            .unwrap()
    }

    fn transfer_drag(&mut self, asset: AssetId) {
        let mut origin = UiTree::new();
        let source = origin.spawn(
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.width = Length::Px(100.0);
                style.height = Length::Px(80.0);
            }),
        );
        origin.set_drag_source(source, Some(asset_drag_payload(asset)));
        origin.layout(LayoutPass::new(ViewportMetrics::new([100.0, 80.0])));
        for event in [
            PointerPhase::Down(PointerButton::Primary).at(PointerId::Mouse, [5.0, 5.0]),
            PointerPhase::Move([16.0, 0.0]).at(PointerId::Mouse, [21.0, 5.0]),
        ] {
            let _ = origin.dispatch(source, event, Default::default());
        }
        self.layout();
        let target = self.tree.visual_bounds(self.target()).unwrap();
        let point = [
            target.x + target.width * 0.5,
            target.y + target.height * 0.5,
        ];
        self.tree
            .resume_drag_session(
                self.inspector.root,
                origin.take_drag_session().unwrap(),
                point,
            )
            .unwrap();
        let mut response = self.widgets.dispatch(
            &mut self.tree,
            self.inspector.root,
            PointerPhase::Up(PointerButton::Primary).at(PointerId::Mouse, point),
            fret_core::DispatchOptions {
                drop_allowed: Some(&|_, source, target, payload, zone| {
                    assert!(source.is_none());
                    self.inspector.allows_asset_drop(
                        &self.document,
                        &self.catalog,
                        target,
                        payload,
                        zone,
                    )
                }),
                ..Default::default()
            },
        );
        self.drain(&mut response);
    }
}

#[test]
fn catalog_search_filters_types_and_retains_full_width_project_ids() {
    let catalog = catalog();
    let mesh = FieldKind::Asset {
        types: vec!["Mesh".into()],
    };
    let rows = AssetPicker::rows(&catalog, &mesh, "  SCÈNE  ");
    let [row] = rows.as_list().unwrap() else {
        panic!("expected one matching mesh");
    };
    assert_eq!(row.as_object().unwrap()["id"].as_str(), Some("52"));
    assert!(
        AssetPicker::rows(&catalog, &mesh, "Optics")
            .as_list()
            .unwrap()
            .is_empty()
    );
    let rows = AssetPicker::rows(&catalog, &mesh, "Stage");
    let row = rows.as_list().unwrap()[0].as_object().unwrap();
    assert_eq!(row["id"].as_str(), Some("18446744073709551615"));
    assert_eq!(row["label"].as_str(), Some("Stage · Mesh"));
    assert_eq!(catalog.by_reference("meshes/stage").unwrap().id, STAGE);
}

#[test]
fn pick_detached_drop_and_clear_share_document_history() {
    let mut fixture = InspectorFixture::new(&[A]);
    assert!(fixture.assign(AssetAssignment::Set(SCENE)));
    assert_eq!(fixture.document.0[&A].mesh, "meshes/scene");
    assert!(fixture.allows(STAGE));
    fixture.transfer_drag(STAGE);
    assert_eq!(fixture.document.0[&A].mesh, "meshes/stage");
    assert!(fixture.assign(AssetAssignment::Clear));
    assert!(!fixture.assign(AssetAssignment::Clear));
    assert_eq!(fixture.document.0[&A].writes, 3);
    assert_eq!(fixture.history.undo_len(), 3);

    fixture
        .inspector
        .set_selection(
            &mut fixture.tree,
            &mut fixture.store,
            &mut fixture.widgets,
            &mut fixture.document,
            &mut fixture.history,
            &[B],
        )
        .unwrap();
    for reference in ["meshes/stage", "meshes/scene", ""] {
        assert!(fixture.undo().unwrap());
        assert_eq!(fixture.document.0[&A].mesh, reference);
    }
    assert_eq!(fixture.document.0[&B].writes, 0);
    assert!(fixture.redo().unwrap());
    assert_eq!(fixture.document.0[&A].mesh, "meshes/scene");
}

#[test]
fn incompatible_stale_and_read_only_asset_requests_do_not_call_setters() {
    let mut fixture = InspectorFixture::new(&[A, B]);
    assert!(!fixture.allows(OPTICS));
    assert!(!fixture.drop_asset(OPTICS));
    assert!(!fixture.assign(AssetAssignment::Set(OPTICS)));

    assert!(fixture.allows(STAGE));
    fixture.catalog.remove(STAGE).unwrap();
    assert!(!fixture.drop_asset(STAGE));
    assert!(!fixture.assign(AssetAssignment::Set(STAGE)));

    fixture.document.0.get_mut(&B).unwrap().locked = true;
    assert!(!fixture.allows(SCENE));
    assert!(!fixture.drop_asset(SCENE));
    assert!(!fixture.assign(AssetAssignment::Set(SCENE)));
    assert!(!fixture.assign(AssetAssignment::Clear));
    assert_eq!(fixture.document.0[&A].writes, 0);
    assert_eq!(fixture.document.0[&B].writes, 0);
    assert_eq!(fixture.history.undo_len(), 0);

    fixture.document.0.remove(&B).unwrap();
    assert!(!fixture.allows(SCENE));
    assert!(!fixture.drop_asset(SCENE));
    assert_eq!(fixture.document.0[&A].writes, 0);
    assert_eq!(fixture.history.undo_len(), 0);
}

#[test]
fn assignment_preflights_each_targets_current_asset_type_before_any_write() {
    let mut fixture = InspectorFixture::new(&[A, B]);
    assert!(fixture.allows(STAGE));

    fixture.document.0.get_mut(&B).unwrap().accepted_type = Some("Material");
    assert!(!fixture.assign(AssetAssignment::Set(STAGE)));
    assert!(!fixture.allows(STAGE));
    assert!(!fixture.drop_asset(STAGE));
    assert_eq!(fixture.document.0[&A].writes, 0);
    assert_eq!(fixture.document.0[&B].writes, 0);
    assert_eq!(fixture.history.cursor(), 0);

    fixture.document.0.get_mut(&A).unwrap().accepted_type = Some("Material");
    assert!(fixture.assign(AssetAssignment::Set(OPTICS)));
    assert_eq!(fixture.document.0[&A].mesh, "materials/optics");
    assert_eq!(fixture.document.0[&B].mesh, "materials/optics");
}

#[test]
fn replay_rejects_deleted_replaced_and_incompatible_asset_ids_atomically() {
    const COMMON: AssetId = AssetId(91);
    const REPLACEMENT: AssetId = AssetId(92);
    let mut fixture = InspectorFixture::new(&[A, B]);
    fixture.document.0.get_mut(&A).unwrap().mesh = "meshes/stage".to_owned();
    fixture.document.0.get_mut(&B).unwrap().mesh = "meshes/scene".to_owned();
    fixture
        .catalog
        .insert(asset(COMMON, "meshes/common", "Common", "Mesh"))
        .unwrap();
    assert!(fixture.assign(AssetAssignment::Set(COMMON)));
    let version = fixture.history.version();
    let rejected = |target| InspectorReplayError::Rejected {
        target,
        path: "mesh".into(),
    };

    assert!(
        !fixture
            .history
            .undo(|edits| InspectorEdit::undo(edits, &mut fixture.document))
    );
    let stage = fixture.catalog.remove(STAGE).unwrap();
    assert_eq!(fixture.undo(), Err(rejected(A)));
    assert_eq!(fixture.history.cursor(), 1);
    assert_eq!(fixture.history.version(), version);
    for id in [A, B] {
        assert_eq!(fixture.document.0[&id].mesh, "meshes/common");
        assert_eq!(fixture.document.0[&id].writes, 1);
    }
    fixture.catalog.insert(stage).unwrap();
    assert!(fixture.undo().unwrap());
    let version = fixture.history.version();

    fixture.document.0.get_mut(&B).unwrap().accepted_type = Some("Material");
    assert_eq!(fixture.redo(), Err(rejected(B)));
    fixture.document.0.get_mut(&B).unwrap().accepted_type = None;

    let common = fixture.catalog.remove(COMMON).unwrap();
    fixture
        .catalog
        .insert(asset(REPLACEMENT, &common.reference, "Replacement", "Mesh"))
        .unwrap();
    assert_eq!(fixture.redo(), Err(rejected(A)));
    fixture.catalog.remove(REPLACEMENT).unwrap();
    fixture
        .catalog
        .insert(asset(COMMON, &common.reference, "Common", "Material"))
        .unwrap();
    assert_eq!(fixture.redo(), Err(rejected(A)));
    fixture.catalog.remove(COMMON).unwrap();

    assert_eq!(fixture.history.cursor(), 0);
    assert_eq!(fixture.history.version(), version);
    assert_eq!(fixture.document.0[&A].mesh, "meshes/stage");
    assert_eq!(fixture.document.0[&B].mesh, "meshes/scene");
    assert_eq!(
        [fixture.document.0[&A].writes, fixture.document.0[&B].writes],
        [2, 2]
    );
    fixture.catalog.insert(common).unwrap();
    assert!(fixture.redo().unwrap());
}

#[test]
fn undo_can_clear_a_reference_whose_asset_was_deleted() {
    let mut fixture = InspectorFixture::new(&[A]);
    assert!(fixture.assign(AssetAssignment::Set(STAGE)));
    fixture.catalog.remove(STAGE).unwrap();
    assert!(fixture.undo().unwrap());
    assert!(fixture.document.0[&A].mesh.is_empty());
    assert!(fixture.redo().is_err());
    assert_eq!(fixture.document.0[&A].writes, 2);
    assert_eq!(fixture.history.cursor(), 0);
}

#[test]
fn asset_keyframes_check_live_types_and_replay_the_captured_ids() {
    let mut fixture = InspectorFixture::new(&[A, B]);
    for (id, reference) in [(A, "meshes/stage"), (B, "meshes/scene")] {
        let preview = fixture.document.0.get_mut(&id).unwrap();
        preview.customizable = true;
        preview.mesh = reference.to_owned();
    }
    fixture.refresh();
    let keyframe = fixture.find("keyframe");

    fixture.document.0.get_mut(&B).unwrap().accepted_type = Some("Material");
    fixture.click(keyframe);
    assert_eq!(fixture.document.0[&A].writes, 0);
    assert_eq!(fixture.document.0[&B].writes, 0);
    assert_eq!(fixture.history.cursor(), 0);

    fixture.document.0.get_mut(&B).unwrap().accepted_type = None;
    fixture.click(keyframe);
    assert_eq!(fixture.document.0[&A].keyframe, Some("meshes/stage".into()));
    assert_eq!(fixture.document.0[&B].keyframe, Some("meshes/scene".into()));
    assert!(fixture.undo().unwrap());
    let version = fixture.history.version();
    let scene = fixture.catalog.remove(SCENE).unwrap();
    fixture
        .catalog
        .insert(asset(AssetId(200), &scene.reference, "Replacement", "Mesh"))
        .unwrap();
    assert!(matches!(
        fixture.redo(),
        Err(InspectorReplayError::Rejected { target: B, .. })
    ));
    assert_eq!(fixture.history.cursor(), 0);
    assert_eq!(fixture.history.version(), version);
    for id in [A, B] {
        assert_eq!(fixture.document.0[&id].writes, 2);
        assert_eq!(fixture.document.0[&id].keyframe, None);
    }
}

#[test]
fn undo_asset_override_reset_preflights_every_restored_reference() {
    let mut fixture = InspectorFixture::new(&[A, B]);
    for (id, reference) in [(A, "meshes/stage"), (B, "meshes/scene")] {
        let preview = fixture.document.0.get_mut(&id).unwrap();
        preview.customizable = true;
        preview.local_mesh = Some(reference.into());
    }
    fixture.refresh();
    fixture.click(fixture.find("reset"));
    assert_eq!(fixture.history.cursor(), 1);
    let stage = fixture.catalog.remove(STAGE).unwrap();
    assert!(matches!(
        fixture.undo(),
        Err(InspectorReplayError::Rejected { target: A, .. })
    ));
    assert_eq!(fixture.history.cursor(), 1);
    for id in [A, B] {
        assert_eq!(fixture.document.0[&id].writes, 1);
        assert_eq!(fixture.document.0[&id].local_mesh, None);
    }
    fixture.catalog.insert(stage).unwrap();
    assert!(fixture.undo().unwrap());
    assert_eq!(
        fixture.document.0[&A].local_mesh,
        Some("meshes/stage".into())
    );
}

#[test]
fn optional_record_replay_checks_asset_references_even_without_captured_ids() {
    for routed in [false, true] {
        let mut fixture = InspectorFixture::new(&[A, B]);
        let details = |reference: &str| {
            UiValue::Object(Arc::new(
                [
                    ("mesh".into(), reference.into()),
                    ("note".into(), "free text outside the catalog".into()),
                ]
                .into(),
            ))
        };
        let originals = [details("meshes/stage"), details("meshes/scene")];
        for (id, details) in [A, B].into_iter().zip(&originals) {
            fixture.document.0.get_mut(&id).unwrap().details = Some(details.clone());
        }
        fixture.refresh();
        if routed {
            fixture.click(fixture.inspector.editor_node("details?", None).unwrap());
        } else {
            assert!(
                fixture
                    .inspector
                    .edit_collection(
                        &mut fixture.tree,
                        &mut fixture.store,
                        &mut fixture.widgets,
                        &mut fixture.document,
                        &mut fixture.history,
                        "details",
                        CollectionEdit::SetPresent(false),
                    )
                    .unwrap()
            );
        }
        let version = fixture.history.version();
        assert!(
            !fixture
                .history
                .undo(|edits| InspectorEdit::undo(edits, &mut fixture.document))
        );
        let stage = fixture.catalog.remove(STAGE).unwrap();
        assert!(matches!(
            fixture.undo(),
            Err(InspectorReplayError::Rejected { target: A, .. })
        ));
        if routed {
            let replacement = AssetId(201);
            fixture
                .catalog
                .insert(asset(replacement, &stage.reference, "Replacement", "Mesh"))
                .unwrap();
            assert!(matches!(
                fixture.undo(),
                Err(InspectorReplayError::Rejected { target: A, .. })
            ));
            fixture.catalog.remove(replacement).unwrap();
        }
        assert_eq!(fixture.history.cursor(), 1);
        assert_eq!(fixture.history.version(), version);
        for id in [A, B] {
            assert_eq!(fixture.document.0[&id].writes, 1);
            assert_eq!(fixture.document.0[&id].details, None);
        }
        fixture.catalog.insert(stage).unwrap();
        fixture.document.0.get_mut(&A).unwrap().details_mesh_is_text = true;
        assert!(matches!(
            fixture.undo(),
            Err(InspectorReplayError::Rejected { target: A, .. })
        ));
        assert_eq!(fixture.history.cursor(), 1);
        assert_eq!(fixture.history.version(), version);
        assert_eq!(
            [fixture.document.0[&A].writes, fixture.document.0[&B].writes],
            [1, 1]
        );
        fixture.document.0.get_mut(&A).unwrap().details_mesh_is_text = false;
        assert!(fixture.undo().unwrap());
        for (id, details) in [A, B].into_iter().zip(originals) {
            assert_eq!(fixture.document.0[&id].details, Some(details));
        }
    }
}

#[test]
fn authored_popover_searches_a_virtual_catalog_and_picks_and_clears_from_the_field() {
    let mut fixture = InspectorFixture::new(&[A]);
    for id in 1000..11000_u64 {
        fixture
            .catalog
            .insert(asset(AssetId(id), &id.to_string(), "Batch asset", "Mesh"))
            .unwrap();
    }
    let root = fixture.inspector.root;
    let picker = fixture.target();
    let panel = fixture.find("asset-picker-panel");
    let results = fixture.find("asset-picker-results");
    fixture.click(picker);
    fixture.layout();
    assert_eq!(fixture.tree.layer_surface(panel), Some(root));
    assert_eq!(
        fixture.widgets.tree_model(results).unwrap().visible().len(),
        10_002
    );
    assert!(fixture.widgets.tree_row(results, "52").is_some());
    assert!(fixture.widgets.tree_row(results, "10999").is_none());
    let resident = (1000..11000)
        .filter(|id| fixture.widgets.tree_row(results, &id.to_string()).is_some())
        .count();
    assert!(resident <= 9, "resident rows {resident}");

    fixture.click(fixture.find("asset-picker-search"));
    assert!(
        fixture
            .send(InputEvent::TextCommit("Stage".into()))
            .consumed
    );
    fixture.layout();
    let key = STAGE.0.to_string();
    let model = fixture.widgets.tree_model(results).unwrap();
    assert_eq!(model.visible().len(), 1);
    assert_eq!(model.visible()[0], key);
    assert_eq!(fixture.document.0[&A].writes, 0);
    assert!(fixture.widgets.focus_tree_row(
        &mut fixture.tree,
        root,
        results,
        &key,
        SeatId::PRIMARY
    ));
    let _ = fixture.send(InputEvent::KeyDown {
        stroke: KeyStroke::logical(KeyCode::Enter, Default::default()),
        repeat: false,
    });
    assert_eq!(fixture.document.0[&A].mesh, "meshes/stage");
    assert_eq!(fixture.tree.layer_surface(panel), None);
    assert_eq!(
        fixture.tree.kind(fixture.find("reference")),
        Some(&NodeKind::Text("Stage".into()))
    );

    fixture.click(picker);
    fixture.click(fixture.find("asset-picker-clear"));
    assert_eq!(fixture.document.0[&A].mesh, "");
    assert_eq!(fixture.document.0[&A].writes, 2);
    assert_eq!(fixture.history.undo_len(), 2);

    fixture.click(picker);
    fixture.click(fixture.widgets.tree_row(results, "52").unwrap());
    assert_eq!(fixture.document.0[&A].mesh, "meshes/scene");
    assert_eq!(fixture.tree.layer_surface(panel), None);
    assert_eq!(fixture.document.0[&A].writes, 3);
    assert_eq!(fixture.history.undo_len(), 3);

    fixture.click(picker);
    fixture.catalog.remove(SCENE).unwrap();
    fixture.click(fixture.widgets.tree_row(results, "52").unwrap());
    assert_eq!(fixture.document.0[&A].writes, 3);
    assert_eq!(fixture.history.undo_len(), 3);
    assert!(fixture.widgets.tree_row(results, "52").is_none());
    assert_eq!(fixture.tree.layer_surface(panel), Some(root));
    let _ = fixture.send(InputEvent::KeyDown {
        stroke: KeyStroke::logical(KeyCode::Escape, Default::default()),
        repeat: false,
    });
    assert_eq!(fixture.tree.layer_surface(panel), None);
}
