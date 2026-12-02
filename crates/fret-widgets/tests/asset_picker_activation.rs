use std::borrow::Cow;

use fret_core::{
    ChangeSource, InputEvent, InputResponse, KeyCode, KeyStroke, NavDirection, NodeId,
    PointerButton, PointerId, SeatId, UiAction, UiTree, UiValue,
    input::PointerPhase,
    layout::{LayoutPass, ViewportMetrics},
};
use fret_data::{
    DataStore, FieldKind, UiBlueprint, UiReflect, UiSchema,
    asset::{AssetBytes, AssetUri, LoadOutcome, MemoryAssetProvider, PackageRoots, load_blueprint},
    fret_schema,
};
use fret_widgets::{
    BuiltInspector, EditHistory, InspectTarget, InspectorEdit, TargetId, Widgets,
    asset::{ASSET_PICK_ACTION, AssetAssignment, AssetCatalog, AssetId, AssetInfo, AssetPicker},
};

const TARGET: TargetId = TargetId(1);
const FIRST: AssetId = AssetId(1);
const SECOND: AssetId = AssetId(2);

#[derive(Default)]
struct Document {
    mesh: String,
    writes: usize,
}

impl UiReflect for Document {
    fn schema(&self) -> Cow<'static, UiSchema> {
        Cow::Owned(fret_schema!("Document";
            "mesh" => "Mesh", FieldKind::Asset { types: vec!["Mesh".into()] };
        ))
    }

    fn get_field(&self, path: &str) -> Option<UiValue> {
        (path == "mesh").then(|| self.mesh.as_str().into())
    }

    fn set_field(&mut self, path: &str, value: UiValue) -> bool {
        if let Some(reference) = value.as_str().filter(|_| path == "mesh") {
            self.mesh = reference.to_owned();
            self.writes += 1;
            return true;
        }
        false
    }
}

impl InspectTarget for Document {
    fn resolve(&self, id: TargetId) -> Option<&dyn UiReflect> {
        (id == TARGET).then_some(self)
    }

    fn resolve_mut(&mut self, id: TargetId) -> Option<&mut dyn UiReflect> {
        (id == TARGET).then_some(self)
    }
}

fn studio_skin() -> UiBlueprint {
    let mut roots = PackageRoots::new();
    roots.insert("@fret-ui/studio").unwrap();
    let mut provider = MemoryAssetProvider::new(roots);
    for (uri, bytes) in [
        (
            "@fret-ui/studio/components/property_row.fret",
            include_bytes!("../../../registries/fret-ui-studio/components/property_row.fret")
                .as_slice(),
        ),
        (
            "@fret-ui/studio/components/asset_picker_popover.fret",
            include_bytes!(
                "../../../registries/fret-ui-studio/components/asset_picker_popover.fret"
            )
            .as_slice(),
        ),
        (
            "@fret-ui/studio/themes/light.fret",
            include_bytes!("../../../registries/fret-ui-studio/themes/light.fret").as_slice(),
        ),
        (
            "@fret-ui/studio/fixture.fret",
            b"import \"components/asset_picker_popover.fret\"\nimport \"themes/light.fret\"\n"
                .as_slice(),
        ),
    ] {
        provider.insert(uri, AssetBytes::Static(bytes)).unwrap();
    }
    let uri = AssetUri::new("@fret-ui/studio/fixture.fret").unwrap();
    match load_blueprint(&mut provider, &uri).unwrap() {
        LoadOutcome::Ready(blueprint) => blueprint,
        _ => panic!("expected the official Studio skin"),
    }
}

struct Fixture {
    tree: UiTree,
    store: DataStore,
    widgets: Widgets,
    document: Document,
    inspector: BuiltInspector,
    history: EditHistory<InspectorEdit>,
    catalogue: AssetCatalog,
}

impl Fixture {
    fn new() -> Self {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let mut widgets = Widgets::default();
        let document = Document::default();
        let inspector = BuiltInspector::from_targets(
            &mut tree,
            &mut store,
            &mut widgets,
            &document,
            &[TARGET],
            studio_skin(),
        )
        .unwrap();
        let catalogue = AssetCatalog::new([(FIRST, "First"), (SECOND, "Second")].map(
            |(id, name)| AssetInfo {
                id,
                reference: format!("meshes/{name}").into(),
                name: name.into(),
                asset_type: "Mesh".into(),
            },
        ))
        .unwrap();
        Self {
            tree,
            store,
            widgets,
            document,
            inspector,
            history: EditHistory::new(4),
            catalogue,
        }
    }

    fn layout(&mut self) {
        let pass = || LayoutPass::new(ViewportMetrics::new([720.0, 480.0]));
        self.tree.layout(pass());
        self.widgets.sync_layout(&mut self.tree);
        self.tree.layout(pass());
    }

    fn dispatch(&mut self, event: InputEvent) -> InputResponse {
        self.widgets.dispatch(
            &mut self.tree,
            self.inspector.root,
            event,
            Default::default(),
        )
    }

    fn flush_actions(&mut self, mut response: InputResponse) {
        self.inspector
            .drain_target_actions_with_assets(
                &mut self.tree,
                &mut self.store,
                &mut self.widgets,
                &mut self.document,
                &mut self.history,
                &self.catalogue,
                &mut response,
            )
            .unwrap();
    }

    fn node(&self, key: &str) -> NodeId {
        self.tree.find_by_key(self.inspector.root, key).unwrap()
    }

    fn pointer(&mut self, node: NodeId, phase: PointerPhase) -> InputResponse {
        let bounds = self.tree.visual_bounds(node).unwrap();
        let point = [
            bounds.x + bounds.width * 0.5,
            bounds.y + bounds.height * 0.5,
        ];
        self.dispatch(phase.at(PointerId::Mouse, point))
    }
}

#[test]
fn clicking_an_asset_row_emits_one_assignment_even_when_keyboard_already_selected_it() {
    let primary = PointerButton::Primary;
    for keyboard_selected in [true, false] {
        let mut ui = Fixture::new();
        ui.layout();
        let trigger = ui.inspector.editor_node("mesh", None).unwrap();
        assert!(ui.pointer(trigger, PointerPhase::Down(primary)).consumed);
        let opened = ui.pointer(trigger, PointerPhase::Up(primary));
        ui.flush_actions(opened);
        ui.layout();

        let results = ui.node("asset-picker-results");
        let panel = ui.node("asset-picker-panel");
        assert_eq!(ui.tree.layer_surface(panel), Some(ui.inspector.root));
        let row = ui.widgets.tree_row(results, "2").unwrap();
        if keyboard_selected {
            assert!(ui.widgets.focus_tree_row(
                &mut ui.tree,
                ui.inspector.root,
                results,
                "1",
                SeatId::PRIMARY,
            ));
            let arrow = ui.dispatch(InputEvent::KeyDown {
                stroke: KeyStroke::logical(KeyCode::Arrow(NavDirection::Down), Default::default()),
                repeat: false,
            });
            assert!(arrow.consumed);
            assert_eq!(ui.tree.focused(), Some(row));
            assert!(ui.widgets.tree_selection(results).unwrap().contains("2"));
            assert!(
                ui.tree
                    .pending_actions()
                    .iter()
                    .all(|action| AssetPicker::assignment(&ui.store, action).is_none())
            );
            ui.flush_actions(arrow);
            assert_eq!(ui.document.writes, 0);
            assert_eq!(ui.history.undo_len(), 0);
            assert_eq!(ui.tree.layer_surface(panel), Some(ui.inspector.root));
        } else {
            assert!(ui.widgets.tree_selection(results).unwrap().is_empty());
        }

        let down = ui.pointer(row, PointerPhase::Down(primary));
        assert!(down.consumed);
        ui.flush_actions(down);
        assert_eq!(ui.document.writes, 0);
        let up = ui.pointer(row, PointerPhase::Up(primary));
        let picks: Vec<_> = ui
            .tree
            .pending_actions()
            .iter()
            .filter(|action| {
                matches!(action, UiAction::Trigger { action, .. }
                if ui.store.action_interner().resolve(*action) == Some(ASSET_PICK_ACTION))
            })
            .collect();
        let [pick] = picks.as_slice() else {
            panic!("expected one pick action, got {picks:?}");
        };
        assert!(matches!(pick, UiAction::Trigger {
            source, payload: Some(UiValue::Str(key)), source_kind: ChangeSource::Mouse, ..
        } if *source == results && key.as_ref() == "2"));
        assert_eq!(
            AssetPicker::assignment(&ui.store, pick),
            Some(AssetAssignment::Set(SECOND))
        );
        ui.flush_actions(up);
        assert_eq!(ui.document.mesh, "meshes/Second");
        assert_eq!(ui.document.writes, 1);
        assert_eq!(ui.history.undo_len(), 1);
        assert_eq!(ui.tree.layer_surface(panel), None);
        assert!(
            ui.history
                .undo(|edits| InspectorEdit::undo(edits, &mut ui.document))
        );
        assert!(ui.document.mesh.is_empty());
        assert_eq!(ui.history.undo_len(), 0);
    }
}
