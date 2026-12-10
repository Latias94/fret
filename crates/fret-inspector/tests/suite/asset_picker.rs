use fret_base::{BaseRuntime, CONTROL_TAGS, ControlId, PartId, WriteIssue};
use fret_core::{
    ActiveInputDevice, InputEvent, InputResponse, KeyCode, KeyStroke, Modifiers, NavDirection,
    NodeId, PointerButton, PointerId, SeatId, UiAction, UiTree, UiValue,
    layout::{LayoutPass, ViewportMetrics},
    semantics::{SemanticActionRequest, SemanticsActions, SemanticsFlags, SemanticsRole},
    text::TextLayoutCache,
};
use fret_data::{
    DataStore, FieldKind, parse_blueprint,
    patch::{MountOptions, MountedBlueprint, patch_blueprint},
};
use fret_inspector::asset::{
    ASSET_CLEAR_ACTION, ASSET_PICK_ACTION, ASSET_PICKER_TAG, AssetAssignment, AssetCatalog,
    AssetCatalogError, AssetId, AssetInfo, AssetPicker, AssetPickerConfig, AssetPickerRequest,
    AssetReference, asset_drag_payload,
};

const SKIN: &str = include_str!("../fixtures/asset_picker.fret");
const CHAIR: AssetId = AssetId(42);
const TABLE: AssetId = AssetId(73);
const STAGE: AssetId = AssetId(u64::MAX);
const GLASS: AssetId = AssetId(75);

fn asset(id: AssetId, reference: &str, name: &str, asset_type: &str) -> AssetInfo {
    AssetInfo {
        id,
        reference: reference.into(),
        name: name.into(),
        asset_type: asset_type.into(),
    }
}

fn inventory() -> AssetCatalog {
    AssetCatalog::new([
        asset(STAGE, "models/stage", "Stage", "Mesh"),
        asset(CHAIR, "models/chair", "Chair", "Mesh"),
        asset(TABLE, "models/table", "Table", "Mesh"),
        asset(GLASS, "materials/glass", "Glass", "Material"),
    ])
    .unwrap()
}

fn field() -> FieldKind {
    FieldKind::Asset {
        types: vec!["Mesh".into()],
    }
}

struct Cabinet {
    tree: UiTree,
    store: DataStore,
    runtime: BaseRuntime,
    mount: MountedBlueprint,
    picker: AssetPicker,
    catalog: AssetCatalog,
    text: TextLayoutCache,
    field: FieldKind,
    reference: String,
}

impl Cabinet {
    fn new(catalog: AssetCatalog, reference: &str, use_defaults: bool) -> Self {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let mut runtime = BaseRuntime::default();
        let mut tags = CONTROL_TAGS.to_vec();
        tags.push(ASSET_PICKER_TAG);
        let mut config = AssetPickerConfig::default();
        config.suggestion_limit = 2;
        if !use_defaults {
            config.pick_action = "cabinet.choose".into();
            config.clear_action = "cabinet.unlink".into();
        }
        let source = if use_defaults {
            SKIN.replace("cabinet.choose", ASSET_PICK_ACTION)
                .replace("cabinet.unlink", ASSET_CLEAR_ACTION)
        } else {
            SKIN.to_owned()
        };
        let module = parse_blueprint(&source).unwrap().compile(&tags).unwrap();
        let mount = module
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
        let root = mount.named_node("cabinet").unwrap();
        let picker =
            AssetPicker::attach(&mut tree, &mut store, &mut runtime, &mount, root, config).unwrap();
        let mut cabinet = Self {
            tree,
            store,
            runtime,
            mount,
            picker,
            catalog,
            text: TextLayoutCache::new(),
            field: field(),
            reference: reference.into(),
        };
        cabinet.refresh();
        cabinet
    }

    fn refresh(&mut self) {
        self.picker
            .refresh(
                &mut self.tree,
                &mut self.store,
                &mut self.runtime,
                &mut self.mount,
                &self.catalog,
                &self.field,
                &self.reference,
            )
            .unwrap();
        self.layout();
    }

    fn layout(&mut self) {
        self.tree.layout(
            LayoutPass::new(ViewportMetrics::new([420.0, 250.0])).with_text(&mut self.text, 1.0),
        );
        self.picker
            .refresh_layout(
                &mut self.tree,
                &mut self.store,
                &mut self.runtime,
                &mut self.mount,
            )
            .unwrap();
        self.tree.layout(
            LayoutPass::new(ViewportMetrics::new([420.0, 250.0])).with_text(&mut self.text, 1.0),
        );
    }

    fn node(&self, key: &str) -> NodeId {
        match key {
            "phrase" => self
                .runtime
                .state(self.search())
                .unwrap()
                .part(PartId("input"))
                .unwrap(),
            _ => self.mount.named_node(key).unwrap(),
        }
    }

    fn row(&self, id: AssetId) -> NodeId {
        self.picker.result_row(&self.tree, id).unwrap()
    }

    fn model(&self, key: &str) -> &UiValue {
        let path = self.mount.state_path(None, "inventory").unwrap();
        &self.store.get(path).unwrap().as_object().unwrap()[key]
    }

    fn search(&self) -> ControlId {
        self.runtime.control(self.picker.parts().search).unwrap()
    }

    fn popup_open(&self) -> bool {
        self.runtime
            .collection(self.search())
            .unwrap()
            .open_state(&self.tree)
            .presented
    }

    fn focus(&mut self, node: NodeId) {
        assert!(self.tree.set_focus_in(self.mount.root(), node));
    }

    fn send(&mut self, event: InputEvent) -> InputResponse {
        self.picker
            .dispatch(
                &mut self.tree,
                &mut self.store,
                &mut self.runtime,
                &mut self.mount,
                &self.catalog,
                event,
                Default::default(),
            )
            .unwrap()
    }

    fn key(&mut self, key: KeyCode) {
        assert!(
            self.send(InputEvent::KeyDown {
                stroke: KeyStroke::logical(key, Modifiers::default()),
                repeat: false,
            })
            .consumed
        );
    }

    fn semantic_activate(&mut self, target: NodeId) -> bool {
        let request =
            SemanticActionRequest::new(&self.tree, target, SemanticsActions::ACTIVATE, None);
        self.picker.dispatch_semantic(
            &mut self.tree,
            &mut self.store,
            &mut self.runtime,
            &self.catalog,
            SeatId::PRIMARY,
            request,
        )
    }

    fn selection(&self) -> Vec<AssetId> {
        let mut ids: Vec<_> = self.picker.selection().iter().copied().collect();
        ids.sort_unstable();
        ids
    }

    fn center(&self, node: NodeId) -> [f32; 2] {
        let rect = self.tree.visual_bounds(node).unwrap();
        [rect.x + rect.width / 2.0, rect.y + rect.height / 2.0]
    }

    fn down(&mut self, point: [f32; 2]) {
        self.send(InputEvent::PointerDown {
            id: PointerId::Mouse,
            point,
            button: PointerButton::Primary,
        });
    }

    fn up(&mut self, point: [f32; 2]) {
        self.send(InputEvent::PointerUp {
            id: PointerId::Mouse,
            point,
            button: PointerButton::Primary,
        });
    }

    fn move_pointer(&mut self, from: [f32; 2], point: [f32; 2]) {
        self.send(InputEvent::PointerMove {
            id: PointerId::Mouse,
            point,
            delta: [point[0] - from[0], point[1] - from[1]],
        });
    }

    fn click(&mut self, id: AssetId, modifiers: Modifiers) {
        self.tree.set_input_modifiers(modifiers);
        let point = self.center(self.row(id));
        self.down(point);
        self.up(point);
    }

    fn drag_asset(&mut self, id: AssetId) {
        let source = self.node("parcel");
        self.tree
            .set_drag_source(source, Some(asset_drag_payload(id)));
        let start = self.center(source);
        let end = self.center(self.picker.parts().drop_target.unwrap());
        self.down(start);
        self.move_pointer(start, end);
        self.up(end);
    }

    fn actions(&mut self) -> Vec<(UiAction, AssetPickerRequest)> {
        self.store
            .publish_frame(&mut self.tree, [])
            .unwrap()
            .into_actions()
            .filter_map(|action| {
                let request = self.picker.request(&self.tree, &self.runtime, &action)?;
                Some((action, request))
            })
            .collect()
    }

    fn action(&mut self) -> (UiAction, AssetPickerRequest) {
        let actions = self.actions();
        assert_eq!(actions.len(), 1);
        actions.into_iter().next().unwrap()
    }
}

#[test]
fn catalog_preserves_persisted_references_and_checks_typed_assignments() {
    let mut catalog = inventory();
    let field = field();
    assert_eq!(
        catalog.insert(asset(CHAIR, "different", "New", "Mesh")),
        Err(AssetCatalogError::DuplicateId(CHAIR))
    );
    assert_eq!(
        catalog.insert(asset(AssetId(1), "models/chair", "New", "Mesh")),
        Err(AssetCatalogError::DuplicateReference("models/chair".into()))
    );
    assert_eq!(
        catalog.insert(asset(AssetId(1), "", "New", "Mesh")),
        Err(AssetCatalogError::EmptyReference)
    );
    assert_eq!(
        catalog
            .query(&field, " MODELS/ ")
            .map(|asset| asset.id)
            .collect::<Vec<_>>(),
        [CHAIR, TABLE, STAGE]
    );
    assert_eq!(
        catalog.resolve_assignment(&field, AssetAssignment::Set(STAGE)),
        Ok("models/stage")
    );
    assert_eq!(
        catalog
            .resolve_assignment(&field, AssetAssignment::Set(GLASS))
            .unwrap_err()
            .code,
        "asset-type"
    );
    assert_eq!(
        catalog
            .resolve_assignment(&FieldKind::String, AssetAssignment::Clear)
            .unwrap_err()
            .code,
        "asset-field"
    );
    assert_eq!(
        catalog.resolve_assignment(&field, AssetAssignment::Clear),
        Ok("")
    );
    assert_eq!(
        catalog.reference_state(&field, "materials/glass"),
        AssetReference::Incompatible(catalog.get(GLASS).unwrap())
    );
    let persisted = "models/stage";
    let removed = catalog.remove(STAGE).unwrap();
    assert_eq!(
        catalog.reference_state(&field, persisted),
        AssetReference::Missing(persisted)
    );
    assert_eq!(
        catalog
            .validate_reference(&field, persisted)
            .unwrap_err()
            .code,
        "asset-missing"
    );
    let list = FieldKind::List(Box::new(FieldKind::Optional(Box::new(field.clone()))));
    let references = UiValue::from(vec![UiValue::Null, persisted.into()]);
    assert_eq!(
        catalog
            .validate_references(&list, &references)
            .unwrap_err()
            .code,
        "asset-missing"
    );
    catalog.insert(removed).unwrap();
    assert_eq!(
        catalog.reference_state(&field, persisted),
        AssetReference::Resolved(catalog.get(STAGE).unwrap())
    );
    assert_eq!(catalog.validate_references(&list, &references), Ok(()));
}

#[test]
fn independent_skin_quick_pick_preserves_missing_reference_and_rejected_draft() {
    let mut ui = Cabinet::new(inventory(), "archive/lost.mesh", false);
    let input = ui.node("phrase");
    assert_eq!(
        ui.tree.semantic_node(input).unwrap().role,
        SemanticsRole::ComboBox
    );
    assert_eq!(ui.model("status").as_str(), Some("missing"));
    assert_eq!(ui.model("reference").as_str(), Some("archive/lost.mesh"));
    assert_eq!(ui.model("label").as_str(), Some("archive/lost.mesh"));
    assert_eq!(ui.model("options").as_list().unwrap().len(), 2);
    let chair_option = ui
        .model("options")
        .as_list()
        .unwrap()
        .iter()
        .filter_map(UiValue::as_object)
        .find(|option| option["reference"].as_str() == Some("models/chair"))
        .unwrap();
    assert_eq!(
        chair_option["label"].as_str(),
        Some("Chair - Mesh - models/chair")
    );
    assert_eq!(ui.picker.result_count(), 3);
    ui.focus(input);
    ui.send(InputEvent::ImePreedit {
        text: "Sta".into(),
        selection_utf16: None,
    });
    assert_eq!(ui.picker.result_count(), 3);
    assert!(ui.tree.marked_range_utf16(input).is_some());
    ui.send(InputEvent::TextCommit("Stage".into()));
    ui.layout();
    assert!(ui.popup_open());
    assert_eq!(ui.picker.result_count(), 1);
    ui.key(KeyCode::Arrow(NavDirection::Down));
    let option = ui
        .tree
        .semantic_node(input)
        .unwrap()
        .active_descendant
        .unwrap();
    assert_eq!(
        ui.tree.semantic_node(option).unwrap().role,
        SemanticsRole::Option
    );
    assert_eq!(ui.tree.focused(), Some(input));
    ui.key(KeyCode::Enter);
    let (action, pick) = ui.action();
    assert!(
        matches!(action, UiAction::Trigger { action, .. } if ui.store.action_interner().resolve(action) == Some("cabinet.choose"))
    );
    assert_eq!(pick.assignment, AssetAssignment::Set(STAGE));
    assert!(pick.edit_key.is_some());
    let stage = ui.catalog.remove(STAGE).unwrap();
    let rejection = ui
        .catalog
        .resolve_assignment(&ui.field, pick.assignment)
        .unwrap_err();
    assert!(pick.acknowledge(&mut ui.tree, &mut ui.store, &mut ui.runtime, Err(rejection)));
    assert!(
        matches!(ui.runtime.state(ui.search()).unwrap().issue(), Some(WriteIssue::Rejected(issue)) if issue.code == "asset-missing")
    );
    assert!(ui.picker.request(&ui.tree, &ui.runtime, &action).is_none());
    assert!(ui.popup_open());
    assert_eq!(
        ui.runtime.collection(ui.search()).unwrap().filter_query(),
        "Stage"
    );
    assert_eq!(ui.tree.focused(), Some(input));
    assert_eq!(ui.model("reference").as_str(), Some("archive/lost.mesh"));

    ui.catalog.insert(stage).unwrap();
    ui.key(KeyCode::Enter);
    let (_, retry) = ui.action();
    ui.reference = ui
        .catalog
        .resolve_assignment(&ui.field, retry.assignment)
        .unwrap()
        .into();
    assert!(retry.acknowledge(&mut ui.tree, &mut ui.store, &mut ui.runtime, Ok(1)));
    ui.refresh();
    assert!(!ui.popup_open());
    assert_eq!(ui.model("status").as_str(), Some("resolved"));
    assert_eq!(ui.model("reference").as_str(), Some("models/stage"));
    assert_eq!(ui.tree.focused(), Some(input));
}

#[test]
fn independent_skin_browser_selects_ranges_toggles_and_marquee() {
    let mut ui = Cabinet::new(inventory(), "", true);
    let browser = ui.picker.parts().results;
    let semantics = ui.tree.semantic_node(browser).unwrap();
    assert_eq!(semantics.role, SemanticsRole::Tree);
    assert!(semantics.multiselectable);

    ui.click(CHAIR, Modifiers::default());
    assert_eq!(ui.selection(), [CHAIR]);
    ui.click(
        STAGE,
        Modifiers {
            shift: true,
            ..Default::default()
        },
    );
    assert_eq!(ui.selection(), [CHAIR, TABLE, STAGE]);
    assert!(
        ui.tree
            .semantic_flags(ui.row(TABLE))
            .contains(SemanticsFlags::SELECTED)
    );
    ui.click(
        TABLE,
        Modifiers {
            ctrl: true,
            ..Default::default()
        },
    );
    assert_eq!(ui.selection(), [CHAIR, STAGE]);
    ui.click(
        CHAIR,
        Modifiers {
            meta: true,
            ..Default::default()
        },
    );
    assert_eq!(ui.selection(), [STAGE]);
    assert!(ui.actions().is_empty());

    ui.tree.set_input_modifiers(Modifiers::default());
    let rect = ui.tree.visual_bounds(ui.node("viewport")).unwrap();
    let start = [rect.x + 10.0, rect.y + rect.height - 8.0];
    let end = ui.center(ui.row(TABLE));
    ui.down(start);
    assert!(ui.picker.marquee().is_some());
    ui.move_pointer(start, end);
    ui.send(InputEvent::PointerCancel {
        id: PointerId::Mouse,
    });
    assert!(ui.picker.marquee().is_none());
    assert_eq!(ui.selection(), [STAGE]);
    ui.down(start);
    ui.move_pointer(start, end);
    ui.up(end);
    assert!(ui.picker.marquee().is_none());
    assert_eq!(ui.selection(), [TABLE, STAGE]);
    assert!(ui.actions().is_empty());

    ui.focus(browser);
    ui.key(KeyCode::End);
    assert_eq!(
        ui.tree.semantic_node(browser).unwrap().active_descendant,
        Some(ui.row(STAGE))
    );
    for _ in 0..2 {
        ui.key(KeyCode::Enter);
        let (action, request) = ui.action();
        assert_eq!(request.assignment, AssetAssignment::Set(STAGE));
        assert!(
            matches!(action, UiAction::Trigger { action, .. } if ui.store.action_interner().resolve(action) == Some(ASSET_PICK_ACTION))
        );
    }
    assert!(ui.semantic_activate(ui.row(TABLE)));
    assert_eq!(ui.action().1.assignment, AssetAssignment::Set(TABLE));
    assert_eq!(ui.tree.focused(), Some(browser));
}

#[test]
fn asset_browser_highlight_tracks_tree_focus_without_changing_selection() {
    let mut ui = Cabinet::new(inventory(), "", true);
    let browser = ui.picker.parts().results;
    let row = ui.row(CHAIR);
    let search = ui.node("phrase");
    assert_eq!(ui.tree.style(row).unwrap().opacity, 1.0);

    ui.click(CHAIR, Modifiers::default());
    assert_eq!(ui.selection(), [CHAIR]);
    assert_eq!(ui.tree.focused(), Some(browser));
    assert_eq!(
        ui.tree.semantic_node(browser).unwrap().active_descendant,
        Some(row)
    );
    ui.runtime
        .flush(&mut ui.tree, &mut ui.store, &mut ui.mount)
        .unwrap();
    assert_eq!(ui.tree.style(row).unwrap().opacity, 0.9);
    assert_eq!(ui.tree.style(ui.row(TABLE)).unwrap().opacity, 0.9);

    let search_point = ui.center(search);
    ui.down(search_point);
    ui.up(search_point);
    assert_eq!(ui.tree.focused(), Some(search));
    assert_eq!(ui.selection(), [CHAIR]);
    ui.runtime
        .flush(&mut ui.tree, &mut ui.store, &mut ui.mount)
        .unwrap();
    assert_eq!(ui.tree.style(row).unwrap().opacity, 1.0);
    assert!(
        ui.tree
            .semantic_flags(row)
            .contains(SemanticsFlags::SELECTED)
    );
    assert!(ui.actions().is_empty());
}

#[test]
fn picker_reattaches_after_replacing_results_and_routes_gamepad_input() {
    let mut ui = Cabinet::new(inventory(), "", false);
    let prior = ui.picker.parts().results;
    let adapter = "asset_picker_rows";
    let initial = ui.mount.virtual_adapter_revision(adapter).unwrap();
    patch_blueprint(
        &mut ui.tree,
        &mut ui.store,
        &mut ui.mount,
        parse_blueprint(&SKIN.replace("&viewport", "&new_viewport")).unwrap(),
    )
    .unwrap();
    ui.runtime
        .attach(&mut ui.tree, &mut ui.store, &ui.mount)
        .unwrap();
    ui.mount.remove_virtual_adapter(adapter);
    assert_eq!(ui.mount.virtual_adapter_revision(adapter), Some(initial));
    let root = ui.node("cabinet");
    let mut config = AssetPickerConfig::default();
    config.pick_action = "cabinet.choose".into();
    config.clear_action = "cabinet.unlink".into();
    ui.picker = AssetPicker::attach(
        &mut ui.tree,
        &mut ui.store,
        &mut ui.runtime,
        &ui.mount,
        root,
        config,
    )
    .unwrap();
    ui.refresh();
    assert!(
        ui.mount
            .virtual_adapter_revision(adapter)
            .unwrap()
            .generation
            > initial.generation
    );
    let browser = ui.picker.parts().results;
    assert_ne!(browser, prior);
    ui.focus(browser);
    for asset in [CHAIR, TABLE] {
        let response = ui.send(InputEvent::Navigate {
            direction: NavDirection::Down,
            device: ActiveInputDevice::Gamepad,
            seat: SeatId::PRIMARY,
        });
        assert!(response.consumed);
        assert_eq!(ui.tree.focused(), Some(browser));
        assert_eq!(
            ui.tree.semantic_node(browser).unwrap().active_descendant,
            Some(ui.row(asset))
        );
    }
    assert!(
        ui.send(InputEvent::GamepadButton {
            seat: SeatId::PRIMARY,
            button: KeyCode::GamepadSouth,
            pressed: true,
            repeat: false,
        })
        .consumed
    );
    let (action, request) = ui.action();
    assert_eq!(request.assignment, AssetAssignment::Set(TABLE));
    assert!(matches!(
        action,
        UiAction::Trigger {
            source_kind: fret_core::ChangeSource::Gamepad,
            ..
        }
    ));
}

#[test]
fn fractional_scroll_realizes_partial_rows_and_both_overscan_edges() {
    let catalog = AssetCatalog::new((0..20).map(|index| {
        asset(
            AssetId(index),
            &format!("models/{index:02}"),
            &format!("Asset {index:02}"),
            "Mesh",
        )
    }))
    .unwrap();
    let mut ui = Cabinet::new(catalog, "", true);
    let viewport = ui.picker.parts().results;
    let _ = ui.tree.set_scroll_offset(viewport, [0.0, 47.5]);
    ui.layout();
    assert_eq!(ui.tree.scroll_offset(viewport)[1], 47.5);
    for index in 0..20 {
        assert_eq!(
            ui.picker.result_row(&ui.tree, AssetId(index)).is_some(),
            index < 8,
            "row {index}"
        );
    }
    ui.focus(viewport);
    ui.key(KeyCode::End);
    ui.key(KeyCode::Enter);
    assert_eq!(ui.action().1.assignment, AssetAssignment::Set(AssetId(19)));
}

#[test]
fn independent_skin_routes_only_compatible_drops_and_can_clear_missing_links() {
    let mut ui = Cabinet::new(inventory(), "archive/missing", false);
    ui.drag_asset(GLASS);
    assert!(ui.actions().is_empty());
    ui.drag_asset(AssetId(91));
    assert!(ui.actions().is_empty());
    ui.drag_asset(STAGE);
    let (action, pick) = ui.action();
    assert!(matches!(action, UiAction::DragDrop { .. }));
    assert_eq!(pick.assignment, AssetAssignment::Set(STAGE));
    assert_eq!(ui.model("reference").as_str(), Some("archive/missing"));

    let clear = ui.picker.parts().clear.unwrap();
    assert!(ui.semantic_activate(clear));
    let (action, request) = ui.action();
    assert!(
        matches!(action, UiAction::Trigger { action, .. } if ui.store.action_interner().resolve(action) == Some("cabinet.unlink"))
    );
    assert_eq!(request.assignment, AssetAssignment::Clear);
    ui.reference = ui
        .catalog
        .resolve_assignment(&ui.field, request.assignment)
        .unwrap()
        .into();
    ui.refresh();
    assert_eq!(ui.model("status").as_str(), Some("empty"));
    assert!(!ui.semantic_activate(clear));
}

#[test]
fn large_inventory_reuses_the_virtual_tree_and_bounds_quick_picks() {
    let catalog = AssetCatalog::new((1..=90).map(|id| {
        asset(
            AssetId(id),
            &format!("models/{id}"),
            &format!("Specimen {id}"),
            "Mesh",
        )
    }))
    .unwrap();
    let mut ui = Cabinet::new(catalog, "", false);
    assert_eq!(ui.model("options").as_list().unwrap().len(), 2);
    assert_eq!(ui.picker.result_count(), 90);
    assert_eq!(ui.picker.mounted_result_count(&ui.tree), 6);
    assert!(ui.picker.result_row(&ui.tree, AssetId(90)).is_none());
    let editor = ui
        .runtime
        .state(ui.search())
        .unwrap()
        .part(PartId("input"))
        .unwrap();
    assert_eq!(editor, ui.node("phrase"));
    ui.focus(ui.picker.parts().results);
    ui.key(KeyCode::End);
    assert!(ui.picker.result_row(&ui.tree, AssetId(90)).is_some());
    assert_eq!(ui.picker.mounted_result_count(&ui.tree), 6);
    ui.layout();
    ui.key(KeyCode::Enter);
    assert_eq!(ui.action().1.assignment, AssetAssignment::Set(AssetId(90)));
}
