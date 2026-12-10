use super::*;
use fret_base::{BaseRuntime, CONTROL_TAGS, PartId, WriteOutcome};
use fret_core::{
    PointerButton, PointerId, input::PointerPhase, layout::RootSizing, value::VectorChannel,
};
use fret_data::{
    asset::{AssetBytes, AssetUri, LoadOutcome, MemoryAssetProvider, load_blueprint},
    frame::PublishedAction,
};

pub(super) const SKIN: &str = r#"@fret(1)
extern readonly selection: InspectorModel = "selection"
action edit(InspectorEditRequest) = "edit"
template Main {
    reflection_inspector &panel {
        key: "panel"
        model: selection
        edit-request: edit
        box @part(sections) {
            for row in (&panel.rows) key (row.id) {
                text(row.label)
                for channel, idx in (row.channels) key (channel.id) @bounded(max: 4) {
                    text(f"{channel.label}: {match (channel.value) {
                        Same(n) => f"{n:.1}",
                        SameNull => "unset",
                        Mixed => "mixed",
                        Unavailable(reason) => reason,
                    }}")
                    if (channel.driven) {
                        text(f"{row.label}: driven")
                    }
                    if (channel.read_only_reason != null) {
                        text(channel.read_only_reason ?? "")
                    }
                    if (channel.editable) {
                        button("Edit") {
                            test-id: row.in_favorites == true ? f"Favorite {row.label}/{idx}" : f"{row.label}/{idx}"
                            on click => emit edit({ channel: channel.id, value: 12.0 })
                        }
                    }
                }
            }
        }
    }
}
"#;

struct StudioInspector {
    tree: UiTree,
    store: DataStore,
    mount: MountedBlueprint,
    parts: ModelInspectorParts,
    base: BaseRuntime,
    inspector: InspectorController,
    entries: Entries,
    history: EditHistory<DocumentEdit>,
    handle: NodeId,
    input: NodeId,
    start: [f32; 2],
}

impl StudioInspector {
    fn new() -> Self {
        Self::with_favorites(&[])
    }

    fn with_favorites(favorites: &[&str]) -> Self {
        let mut assets = MemoryAssetProvider::default();
        for (path, bytes) in [
            ("test.fret", &br#"@fret(1)
                import "@fret-ui/studio/components/workbench_inspector.fret"
                import "@fret-ui/studio/themes/dark.fret"
                action edit(InspectorEditRequest)
                template Main {
                    PropertyInspector(model: { document: 5u64, targets: [1u64, 2u64] }, edit_request: edit) {
                        root { width: 1000px; height: 1000px }
                    }
                }
            "#[..]),
            ("@fret-ui/studio/components/workbench_inspector.fret", &include_bytes!("../../../../../registries/fret-ui-studio/components/workbench_inspector.fret")[..]),
            ("@fret-ui/studio/components/workbench_color_picker.fret", &include_bytes!("../../../../../registries/fret-ui-studio/components/workbench_color_picker.fret")[..]),
            ("@fret-ui/studio/components/color_picker_popover.fret", &include_bytes!("../../../../../registries/fret-ui-studio/components/color_picker_popover.fret")[..]),
            ("@fret-ui/studio/components/scrub_number.fret", &include_bytes!("../../../../../registries/fret-ui-studio/components/scrub_number.fret")[..]),
            ("@fret-ui/studio/components/property_row.fret", &include_bytes!("../../../../../registries/fret-ui-studio/components/property_row.fret")[..]),
            ("@fret-ui/studio/themes/dark.fret", &include_bytes!("../../../../../registries/fret-ui-studio/themes/dark.fret")[..]),
            ("@fret-ui/icons/index.fret", &include_bytes!("../../../../../registries/fret-ui-icons/index.fret")[..]),
        ] {
            assets.insert(path, AssetBytes::Static(bytes)).unwrap();
        }
        let LoadOutcome::Ready(blueprint) =
            load_blueprint(&mut assets, &AssetUri::new("test.fret").unwrap()).unwrap()
        else {
            panic!("expected the Studio registry to load");
        };
        let mut tags = CONTROL_TAGS.to_vec();
        tags.push(ModelInspectorParts::TAG_SPEC);
        let (mut tree, mut store) = (UiTree::new(), DataStore::new());
        let mount = blueprint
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
        let panel = tree
            .find_by_key(mount.root(), "property-inspector")
            .unwrap();
        let parts = ModelInspectorParts::attach(&tree, &store, &mount, panel).unwrap();
        let mut inspector = InspectorController::default();
        inspector.set_favorites(SchemaId("Entry".into()), favorites.iter().copied());
        let entries = Entries(BTreeMap::from([
            (target(A), Entry::new()),
            (target(B), Entry::new()),
        ]));
        let mut ui = Self {
            tree,
            store,
            mount,
            parts,
            base: BaseRuntime::default(),
            inspector,
            entries,
            history: EditHistory::default(),
            handle: NodeId::default(),
            input: NodeId::default(),
            start: [0.0; 2],
        };
        ui.set_positions([10.0, 30.0]);
        ui.refresh();
        ui.base
            .attach(&mut ui.tree, &mut ui.store, &ui.mount)
            .unwrap();
        ui.layout();
        ui.input = ui
            .mount
            .live_nodes()
            .filter(|&node| {
                ui.tree
                    .semantic_node(node)
                    .is_some_and(|sem| sem.label.as_deref() == Some("Position Y"))
            })
            .min_by(|&a, &b| {
                ui.tree
                    .bounds(a)
                    .unwrap()
                    .y
                    .total_cmp(&ui.tree.bounds(b).unwrap().y)
            })
            .unwrap();
        let owner = ui.base.part_owner(ui.input).unwrap();
        ui.handle = ui
            .base
            .state(owner.control)
            .unwrap()
            .part(PartId("handle"))
            .unwrap();
        let _ = ui.tree.scroll_into_view(ui.mount.root(), ui.handle);
        ui.layout();
        let rect = ui.tree.visual_bounds(ui.handle).unwrap();
        ui.start = [rect.x + rect.width / 2.0, rect.y + rect.height / 2.0];
        assert_eq!(
            ui.tree.hit_test(ui.mount.root(), ui.start),
            Some(ui.handle),
            "handle {rect:?}, root {:?}",
            ui.tree.visual_bounds(ui.mount.root())
        );
        ui
    }

    fn layout(&mut self) {
        self.tree.layout(
            LayoutPass::new(ViewportMetrics::new([1000.0, 1000.0]))
                .for_root(self.mount.root(), RootSizing::Surface),
        );
    }

    fn set_positions(&mut self, values: [f32; 2]) {
        for (id, [x, y, z]) in [A, B]
            .into_iter()
            .zip([[1.0, values[0], 3.0], [4.0, values[1], 9.0]])
        {
            self.entries
                .0
                .get_mut(&target(id))
                .unwrap()
                .values
                .insert("position", UiValue::Vec3([x, y, z]));
        }
    }

    fn refresh(&mut self) {
        self.parts
            .publish(
                &mut self.inspector,
                &self.entries,
                &mut self.tree,
                &mut self.store,
                &mut self.mount,
            )
            .unwrap();
    }

    fn positions(&self) -> [UiValue; 2] {
        [A, B].map(|id| self.entries.0[&target(id)].values["position"].clone())
    }

    fn dispatch(&mut self, event: InputEvent) -> Vec<PublishedAction> {
        self.base.dispatch(
            &mut self.tree,
            &mut self.store,
            self.mount.root(),
            event,
            Default::default(),
        );
        self.store
            .publish_frame(&mut self.tree, [&mut self.mount])
            .unwrap()
            .actions
    }

    fn drag(&mut self, phase: PointerPhase, dx: f32) -> Vec<PublishedAction> {
        self.dispatch(phase.at(PointerId::Mouse, [self.start[0] + dx, self.start[1]]))
    }

    fn deliver(&mut self, published: &PublishedAction) -> InspectorAction {
        self.parts.handle_action(
            &mut self.inspector,
            &self.tree,
            &self.store,
            &self.mount,
            published,
            &mut self
                .history
                .recording(&mut ReflectedSink(&mut self.entries)),
        )
    }

    fn scrub(&mut self, dx: f32, total: f32) -> Vec<PublishedAction> {
        let actions = self.drag(PointerPhase::Move([dx, 0.0]), total);
        for action in &actions {
            assert_eq!(self.deliver(action), InspectorAction::Handled);
        }
        actions
    }
}

#[test]
fn studio_favorite_scrub_uses_the_same_route_and_undo_as_the_canonical_field() {
    let mut ui = StudioInspector::with_favorites(&["position"]);
    let before = ui.positions();
    let assert_shared = |ui: &StudioInspector| {
        let view = ui.inspector.view();
        let canonical = view
            .sections
            .iter()
            .flat_map(|section| &section.fields)
            .find(|field| field.meta.path == "position")
            .unwrap();
        assert!(canonical.favorite);
        assert_eq!(&view.favorites()[0], canonical);
        canonical.channels[1].clone()
    };
    let projected_drafts = |ui: &StudioInspector| {
        let rows = ui
            .store
            .inspect_paths(usize::MAX)
            .find_map(|(_, name, value)| {
                name.ends_with(":&property_inspector.rows")
                    .then_some(value)?
                    .and_then(UiValue::as_list)
            })
            .unwrap();
        rows.iter()
            .filter_map(|row| {
                let row = row.as_object()?;
                (row["path"].as_str() == Some("position")).then(|| {
                    assert_eq!(row["favorite"], true.into());
                    row["channels"].as_list().unwrap()[1].as_object().unwrap()["draft"].clone()
                })
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(assert_shared(&ui).value, Consensus::Mixed);
    for terminal in [EditPhase::Cancel, EditPhase::Commit] {
        assert!(
            ui.drag(PointerPhase::Down(PointerButton::Primary), 0.0)
                .is_empty()
        );
        let actions = ui.scrub(200.0, 200.0);
        assert_eq!(actions.len(), 2);
        for published in &actions {
            let UiAction::Trigger {
                payload: Some(payload),
                ..
            } = &published.action
            else {
                panic!("expected a favorite row request");
            };
            assert!(
                payload.as_object().unwrap()["channel"]
                    .as_str()
                    .unwrap()
                    .contains("/favorite/")
            );
        }
        ui.scrub(300.0, 500.0);
        assert_eq!(
            assert_shared(&ui).draft.unwrap().mode,
            EditMode::RelativeDelta(5.0)
        );
        assert_eq!(ui.positions(), before);
        assert_eq!(ui.history.undo_len(), 0);
        ui.refresh();
        let drafts = projected_drafts(&ui);
        assert_eq!(drafts.len(), 2);
        assert_eq!(drafts[0], drafts[1]);
        let draft = drafts[0].as_object().unwrap();
        assert_eq!(draft["mode"].as_str(), Some("relative_delta"));
        assert_eq!(draft["value"].as_f64(), Some(5.0));
        let actions = if terminal == EditPhase::Cancel {
            ui.dispatch(InputEvent::PointerCancel {
                id: PointerId::Mouse,
            })
        } else {
            ui.drag(PointerPhase::Up(PointerButton::Primary), 500.0)
        };
        let [action]: [_; 1] = actions.try_into().unwrap();
        assert_eq!(action.edit_phase(), Some(terminal));
        let result = ui.deliver(&action);
        if terminal == EditPhase::Cancel {
            assert_eq!(result, InspectorAction::Handled);
            assert_eq!(ui.positions(), before);
        } else {
            assert!(
                matches!(result, InspectorAction::Applied(receipt) if receipt.applied.changes.len() == 2)
            );
            assert_eq!(
                ui.positions(),
                [
                    UiValue::Vec3([1.0, 15.0, 3.0]),
                    UiValue::Vec3([4.0, 35.0, 9.0])
                ]
            );
        }
        assert!(assert_shared(&ui).draft.is_none());
        ui.refresh();
        assert_eq!(projected_drafts(&ui), [UiValue::Null, UiValue::Null]);
    }
    assert_eq!(ui.history.undo_len(), 1);
    ui.refresh();
    assert!(
        ui.history
            .try_undo(|edits| ReflectedSink(&mut ui.entries)
                .apply(edits[0].reversed())
                .map(drop))
            .unwrap()
    );
    assert_eq!(ui.positions(), before);
    ui.refresh();
    assert_eq!(assert_shared(&ui).value, Consensus::Mixed);
}

#[test]
fn studio_scrub_applies_a_cumulative_delta_once_to_every_target() {
    let mut ui = StudioInspector::new();
    let before = ui.positions();
    assert!(
        ui.drag(PointerPhase::Down(PointerButton::Primary), 0.0)
            .is_empty()
    );
    let mut actions = ui.scrub(200.0, 200.0);
    actions.extend(ui.scrub(300.0, 500.0));
    assert_eq!(ui.positions(), before);
    assert_eq!(ui.history.undo_len(), 0);
    let [commit]: [_; 1] = ui
        .drag(PointerPhase::Up(PointerButton::Primary), 500.0)
        .try_into()
        .unwrap();
    let proposal = ui
        .base
        .proposal_for_action(&ui.tree, &commit.action)
        .unwrap();
    let key = ui.base.edit_key_for_action(&commit.action).unwrap();
    assert_eq!(
        ui.base.state(key.control).unwrap().edit_baseline(key),
        Some(&UiValue::Null)
    );
    assert_eq!(proposal.phase, EditPhase::Commit);
    assert_eq!(proposal.mode, EditMode::RelativeDelta(5.0));
    actions.push(commit.clone());
    let phases: Vec<_> = actions
        .iter()
        .map(|action| {
            let edit = action.edit.as_ref().unwrap();
            assert_eq!(edit.tx, proposal.tx);
            assert_eq!(edit.reason, proposal.reason);
            (edit.phase, edit.mode.clone())
        })
        .collect();
    assert_eq!(
        phases,
        [
            (EditPhase::Begin, EditMode::RelativeDelta(0.0)),
            (EditPhase::Live, EditMode::RelativeDelta(2.0)),
            (EditPhase::Live, EditMode::RelativeDelta(5.0)),
            (EditPhase::Commit, EditMode::RelativeDelta(5.0)),
        ]
    );
    let InspectorAction::Applied(receipt) = ui.deliver(&commit) else {
        panic!("expected a canonical edit receipt");
    };
    assert_eq!(receipt.applied.changes.len(), 2);
    let after = [
        UiValue::Vec3([1.0, 15.0, 3.0]),
        UiValue::Vec3([4.0, 35.0, 9.0]),
    ];
    assert_eq!(ui.positions(), after);
    assert_eq!(ui.history.undo_len(), 1);
    ui.refresh();
    let outcome = WriteOutcome::Accepted {
        canonical: UiValue::Null,
        revision: ui.base.state(key.control).unwrap().revision(),
    };
    assert!(
        ui.base
            .acknowledge_write(&mut ui.tree, &mut ui.store, key, outcome.clone())
    );
    assert!(
        !ui.base
            .acknowledge_write(&mut ui.tree, &mut ui.store, key, outcome)
    );
    for action in &actions {
        assert_eq!(ui.deliver(action), InspectorAction::Handled);
    }
    assert_eq!(ui.positions(), after);
    assert_eq!(ui.history.undo_len(), 1);
    assert!(
        ui.history
            .try_undo(|edits| ReflectedSink(&mut ui.entries)
                .apply(edits[0].reversed())
                .map(drop))
            .unwrap()
    );
    assert_eq!(ui.positions(), before);
}

#[test]
fn studio_scrub_conflicts_on_a_target_changed_after_begin() {
    for refresh in [false, true] {
        let mut ui = StudioInspector::new();
        assert!(
            ui.drag(PointerPhase::Down(PointerButton::Primary), 0.0)
                .is_empty()
        );
        let first_move = ui.scrub(200.0, 200.0);
        assert_eq!(first_move.len(), 2);
        ui.set_positions([10.0, 40.0]);
        if refresh {
            ui.refresh();
        }
        let next_move = ui.scrub(300.0, 500.0);
        assert_eq!(next_move.len(), 1);
        let [commit]: [_; 1] = ui
            .drag(PointerPhase::Up(PointerButton::Primary), 500.0)
            .try_into()
            .unwrap();
        let InspectorAction::Rejected(issue) = ui.deliver(&commit) else {
            panic!("expected a Begin-baseline conflict");
        };
        assert_eq!(issue.code, "edit.conflict");
        assert_eq!(
            ui.positions(),
            [
                UiValue::Vec3([1.0, 10.0, 3.0]),
                UiValue::Vec3([4.0, 40.0, 9.0])
            ]
        );
        assert_eq!(ui.history.undo_len(), 0);
    }
}

#[test]
fn studio_scrub_cancels_without_writing_and_typed_input_is_absolute() {
    let mut ui = StudioInspector::new();
    let before = ui.positions();
    ui.drag(PointerPhase::Down(PointerButton::Primary), 0.0);
    let first_move = ui.scrub(200.0, 200.0);
    assert!(
        ui.inspector
            .draft("position", Some(VectorChannel::Y))
            .is_some()
    );
    let [cancel]: [_; 1] = ui
        .dispatch(InputEvent::PointerCancel {
            id: PointerId::Mouse,
        })
        .try_into()
        .unwrap();
    let edit = cancel.edit.as_ref().unwrap();
    assert_eq!(edit.phase, EditPhase::Cancel);
    assert_eq!(edit.tx, first_move[0].edit.as_ref().unwrap().tx);
    assert_eq!(ui.deliver(&cancel), InspectorAction::Handled);
    assert!(
        ui.inspector
            .draft("position", Some(VectorChannel::Y))
            .is_none()
    );
    assert_eq!(ui.positions(), before);
    assert_eq!(ui.history.undo_len(), 0);
    assert!(ui.tree.set_focus_in(ui.mount.root(), ui.input));
    ui.tree.set_text_editing(ui.input, true);
    let text = UiValue::F64(12.0);
    let [begin, live]: [_; 2] = ui
        .dispatch(InputEvent::TextCommit("12".into()))
        .try_into()
        .unwrap();
    for (action, phase, mode) in [
        (&begin, EditPhase::Begin, EditMode::Absolute(UiValue::Null)),
        (&live, EditPhase::Live, EditMode::Absolute(text.clone())),
    ] {
        let edit = action.edit.as_ref().unwrap();
        assert_eq!((edit.phase, &edit.mode), (phase, &mode));
        assert_eq!(ui.deliver(action), InspectorAction::Handled);
    }
    let [commit]: [_; 1] = ui
        .dispatch(InputEvent::KeyDown {
            stroke: KeyStroke::logical(KeyCode::Enter, Default::default()),
            repeat: false,
        })
        .try_into()
        .unwrap();
    let edit = commit.edit.as_ref().unwrap();
    assert_eq!(edit.tx, begin.edit.unwrap().tx);
    assert_eq!(edit.tx, live.edit.unwrap().tx);
    assert_eq!(
        (edit.phase, &edit.mode),
        (EditPhase::Commit, &EditMode::Absolute(text))
    );
    assert!(matches!(ui.deliver(&commit), InspectorAction::Applied(_)));
    assert_eq!(
        ui.positions(),
        [
            UiValue::Vec3([1.0, 12.0, 3.0]),
            UiValue::Vec3([4.0, 12.0, 9.0])
        ]
    );
    assert_eq!(ui.history.undo_len(), 1);
}

#[test]
fn native_descriptor_owns_model_rows_and_edit_requests() {
    let tag = ModelInspectorParts::TAG_SPEC;
    let descriptor = tag.authoring_descriptor().unwrap();
    assert_eq!(
        descriptor.effective_property("model").unwrap().kind,
        "InspectorModel"
    );
    assert_eq!(
        descriptor.value_output("rows").unwrap().kind,
        "List<InspectorRow>"
    );
    assert_eq!(
        descriptor.effective_property("edit-request").unwrap().kind,
        "Action<InspectorEditRequest>"
    );
    let mut catalog = fret_data::schema::DescriptorCatalog::default();
    catalog.register(descriptor).unwrap();
    parse_blueprint(SKIN)
        .unwrap()
        .compile_with_descriptor_catalog(&catalog, &[("fret-inspector", tag)])
        .unwrap();
    for source in [
        SKIN.replace("model: selection", ""),
        SKIN.replace("model: selection", "model <=> selection")
            .replace("extern readonly selection", "extern selection"),
        SKIN.replace(
            "extern readonly selection: InspectorModel",
            "extern readonly selection: String",
        ),
        SKIN.replace("edit-request: edit", "edit-request: wrong")
            .replace(
                "action edit(",
                "action wrong(String) = \"wrong\"\naction edit(",
            ),
        SKIN.replace(
            "extern readonly selection: InspectorModel",
            "extern readonly selection: Consensus<Number?>",
        ),
    ] {
        assert!(parse_blueprint(&source).unwrap().compile(&[tag]).is_err());
    }
}

#[test]
fn native_channel_loops_and_requests_use_live_model_and_latest_accepted_value() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let selection = store.path("selection");
    let model = InspectorModel {
        document: DOCUMENT,
        targets: vec![A, B],
    };
    assert!(store.set(selection, model.to_value()));
    let mut entries = Entries(BTreeMap::from([
        (target(A), Entry::new()),
        (target(B), Entry::new()),
    ]));
    entries
        .0
        .get_mut(&target(B))
        .unwrap()
        .values
        .insert("position", UiValue::Vec3([1.0, 8.0, 3.0]));
    entries
        .0
        .get_mut(&target(B))
        .unwrap()
        .values
        .remove("offset");
    entries.0.get_mut(&target(B)).unwrap().tint_locked = true;
    let mut mount = parse_blueprint(SKIN)
        .unwrap()
        .compile(&[ModelInspectorParts::TAG_SPEC])
        .unwrap()
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    let panel = tree.find_by_key(mount.root(), "panel").unwrap();
    let mut parts = ModelInspectorParts::attach(&tree, &store, &mount, panel).unwrap();
    let mut controller = InspectorController::default();
    controller.set_favorites(SchemaId("Entry".into()), ["tint", "rotation", "position"]);
    parts
        .publish(&mut controller, &entries, &mut tree, &mut store, &mut mount)
        .unwrap();
    controller.set_field_driven("rotation", true);
    parts
        .publish(&mut controller, &entries, &mut tree, &mut store, &mut mount)
        .unwrap();
    assert!(mount.local_path(mount.root_instance(), "rows").is_none());

    let button = |tree: &UiTree, mount: &MountedBlueprint, id| {
        mount
            .live_nodes()
            .find(|&node| {
                tree.semantic_node(node)
                    .is_some_and(|semantics| semantics.test_id.as_deref() == Some(id))
            })
            .unwrap()
    };
    let x = button(&tree, &mount, "Position/0");
    let y = button(&tree, &mount, "Favorite Position/1");
    let labels: Vec<_> = mount
        .live_nodes()
        .filter_map(|node| mount.active_prop(&store, node, "value"))
        .collect();
    assert!(labels.contains(&"X: 1.0".into()));
    assert!(labels.contains(&"Y: mixed".into()));
    assert!(labels.contains(&"X: unset".into()));
    assert!(labels.contains(&"Y: unset".into()));
    assert!(labels.contains(&"X: field.unavailable".into()));
    assert!(labels.contains(&"W: 4.0".into()));
    assert!(labels.contains(&"Rotation: driven".into()));
    assert!(labels.contains(&"R: 2.0".into()));
    assert!(labels.contains(&"Locked by permissions".into()));
    assert!(!mount.live_nodes().any(|node| {
        tree.semantic_node(node).is_some_and(|semantics| {
            matches!(
                semantics.test_id.as_deref(),
                Some(
                    "Optional UV/0"
                        | "UV/0"
                        | "Rotation/0"
                        | "Tint/0"
                        | "Favorite Rotation/0"
                        | "Favorite Tint/0"
                )
            )
        })
    }));
    assert!(!mount.publish_typed_controller_output(&mut store, panel, "rows", &UiValue::Null));
    for node in [x, y] {
        assert!(tree.trigger(node, &EventKind::Click, ChangeSource::Keyboard));
    }
    let requests = store
        .publish_frame(&mut tree, [&mut mount])
        .unwrap()
        .actions;
    assert_eq!(requests.len(), 2);
    for request in &requests {
        let result = parts.handle_action(
            &mut controller,
            &tree,
            &store,
            &mount,
            request,
            &mut ReflectedSink(&mut entries),
        );
        assert!(matches!(result, InspectorAction::Applied(_)), "{result:?}");
    }
    for target in [target(A), target(B)] {
        assert_eq!(
            entries.0[&target].values["position"],
            UiValue::Vec3([12.0, 12.0, 3.0])
        );
    }

    let model = InspectorModel {
        document: DOCUMENT,
        targets: vec![B],
    };
    assert!(store.set(selection, model.to_value()));
    assert_eq!(
        parts.handle_action(
            &mut controller,
            &tree,
            &store,
            &mount,
            &requests[0],
            &mut ReflectedSink(&mut entries),
        ),
        InspectorAction::Handled,
    );
    mount.flush(&mut tree, &mut store).unwrap();
    parts
        .publish(&mut controller, &entries, &mut tree, &mut store, &mut mount)
        .unwrap();
    let result = parts.handle_action(
        &mut controller,
        &tree,
        &store,
        &mount,
        &requests[0],
        &mut ReflectedSink(&mut entries),
    );
    assert!(!matches!(result, InspectorAction::Applied(_)));
}

#[test]
fn typed_property_inspector_color_and_revert_override_apply_to_every_target() {
    let skin = r#"@fret(1)
        extern readonly selection: InspectorModel = "selection"
        action edit(InspectorEditRequest) = "edit"
        template PropertyInspector {
            reflection_inspector &panel {
                key: "panel"
                model: selection
                edit-request: edit
                box @part(sections) {
                    for row in (&panel.rows) key (row.id) {
                        if (row.path == "tint" && row.scalar.kind == "color" && row.scalar.editable) {
                            button("Set tint") {
                                key: "set-tint"
                                on click => emit edit({ channel: row.scalar.id, color: #ff0000 })
                            }
                        }
                        if (row.path == "weight") {
                            text(row.override_state) { key: "override-state" }
                            if (row.override_state == "overridden") {
                                button("Revert weight") {
                                    key: "revert-weight"
                                    on click => emit edit({ op: "revert_override", path: row.path })
                                }
                            }
                        }
                    }
                }
            }
        }
    "#;
    let (mut tree, mut store) = (UiTree::new(), DataStore::new());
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
    let mut mount = parse_blueprint(skin)
        .unwrap()
        .compile(&[ModelInspectorParts::TAG_SPEC])
        .unwrap()
        .mount(
            &mut tree,
            &mut store,
            "PropertyInspector",
            Default::default(),
        )
        .unwrap();
    let panel = tree.find_by_key(mount.root(), "panel").unwrap();
    let mut parts = ModelInspectorParts::attach(&tree, &store, &mount, panel).unwrap();
    let mut controller = InspectorController::default();
    parts
        .publish(&mut controller, &entries, &mut tree, &mut store, &mut mount)
        .unwrap();
    let state = tree.find_by_key(mount.root(), "override-state").unwrap();
    assert_eq!(
        mount.active_prop(&store, state, "value"),
        Some("overridden".into())
    );
    for key in ["set-tint", "revert-weight"] {
        let button = tree.find_by_key(mount.root(), key).unwrap();
        assert!(tree.trigger(button, &EventKind::Click, ChangeSource::Keyboard));
        let [request]: [_; 1] = store
            .publish_frame(&mut tree, [&mut mount])
            .unwrap()
            .actions
            .try_into()
            .unwrap();
        let result = parts.handle_action(
            &mut controller,
            &tree,
            &store,
            &mount,
            &request,
            &mut ReflectedSink(&mut entries),
        );
        let InspectorAction::Applied(receipt) = result else {
            panic!("expected {key} to apply, got {result:?}");
        };
        assert_eq!(receipt.applied.changes.len(), 2);
    }
    for entry in entries.0.values() {
        assert_eq!(
            entry.values["tint"],
            Color::from_linear(1.0, 0.0, 0.0, 1.0).into()
        );
        assert_eq!(entry.local, None);
        assert_eq!(entry.get_field("weight"), Some(17.0.into()));
    }
    parts
        .publish(&mut controller, &entries, &mut tree, &mut store, &mut mount)
        .unwrap();
    assert_eq!(
        mount.active_prop(&store, state, "value"),
        Some("inherited".into())
    );
    assert!(tree.find_by_key(mount.root(), "revert-weight").is_none());
}

#[test]
fn inspector_attachment_publishes_flat_rows_for_an_authored_skin() {
    let source = parse_blueprint(
        r#"@fret(1)
        template Main {
            state query: String = ""
            state rows: List<InspectorFieldRow>? = null
            reflection_inspector &panel {
                text_input &filter @part(filter) { value <=> query using change }
                box @part(sections) {}
            }
        }"#,
    )
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = source
        .compile(&[InspectorParts::TAG_SPEC])
        .unwrap()
        .mount(&mut tree, &mut store, "Main", Default::default())
        .unwrap();
    let panel = mount
        .live_nodes()
        .find(|&node| mount.tag(node) == Some("reflection_inspector"))
        .unwrap();
    let mut parts = InspectorParts::attach(&tree, &store, &mount, panel).unwrap();
    let mut controller = InspectorController::default();
    controller.set_selection(DOCUMENT, [A]);
    controller.refresh(&Entries(BTreeMap::from([(target(A), Entry::new())])));
    parts
        .publish(&mut controller, &mut tree, &mut store, &mut mount)
        .unwrap();
    let rows = store.get(parts.rows).and_then(UiValue::as_list).unwrap();
    assert!(rows.iter().any(|row| {
        let row = row.as_object().unwrap();
        row["role"].as_str() == Some("channel") && row["path"].as_str() == Some("position")
    }));
    assert!(rows.iter().any(|row| {
        let row = row.as_object().unwrap();
        row.get("path").and_then(UiValue::as_str) == Some("tint")
            && row.get("color_value") == Some(&Color::from_linear(2.0, 0.5, 0.25, 0.4).into())
    }));
}
