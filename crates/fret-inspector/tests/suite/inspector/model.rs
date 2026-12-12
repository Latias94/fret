use super::*;
use fret_base::{BaseRuntime, CONTROL_TAGS, PartId, WriteOutcome};
use fret_core::{
    PointerButton, PointerId, input::PointerPhase, layout::RootSizing, value::VectorChannel,
};
use fret_data::{UiBlueprint, frame::PublishedAction};
use fret_inspector::{
    FieldDraft,
    color::{ColorPicker, ColorPickerController, ColorPickerEvent, ColorPickerParts},
};
use std::{fs, path::Path};

const MODEL_TYPES: &str = include_str!("../../fixtures/inspector_model.fret");

pub(super) const SKIN: &str = r#"
extern readonly selection: InspectorModel
extern readonly rows: List<InspectorRow>
action edit(InspectorEditRequest) = "edit"

export component Main() {
    reflection_inspector &panel(model: selection, rows: rows, edit_request: "edit") {
        col(w: 600dp) as part sections {
            for row in rows key row.id {
                text(row.label)
                for channel, idx in row.channels key channel.id {
                    text(f"{channel.label}: {match channel.value {
                        .Same(n) => f"{n:.1}",
                        .SameNull => "unset",
                        .Mixed => "mixed",
                        .Unavailable(reason) => reason,
                    }}")
                    if channel.driven {
                        text(f"{row.label}: driven")
                    }
                    if let reason = channel.read_only_reason {
                        text(reason)
                    }
                    if channel.editable {
                        button(value: "Edit", test_id: row.in_favorites ? f"Favorite {row.label}/{idx}" : f"{row.label}/{idx}") {
                            on click => emit edit({ channel: channel.id, number: 12.0 })
                        }
                    }
                }
            }
        }
    }
}
"#;

pub(super) fn model_source(body: &str) -> String {
    format!("{MODEL_TYPES}\n{body}")
}

pub(super) fn initialize_rows(store: &mut DataStore) -> fret_data::PathId {
    let rows = store.path("rows");
    assert!(store.set(rows, UiValue::List([].into())));
    rows
}

const STUDIO_APP_MANIFEST: &str = r#"
[package]
name = "inspector_test"
version = "1.0.0"
role = "app"
entry = "src/main.fret"

[dependencies]
"@fret_ui/studio" = { path = "../registries/fret-ui-studio" }
"#;

const STUDIO_APP: &str = r#"
extern readonly selection: InspectorModel
extern readonly rows: List<InspectorRow>
extern readonly studio_model: StudioModel

action edit(StudioEditRequest) = "edit"
action revert(String) = "revert"
action color_preview(StudioColorEdit) = "color_preview"
action color_edit(StudioColorEdit) = "color_edit"

export component Main() {
    reflection_inspector &panel(model: selection, rows: rows, studio_model: studio_model, edit_request: "edit", revert_request: "revert", color_preview_request: "color_preview", color_edit_request: "color_edit") {
        PropertyInspector(model: studio_model, w: 1000dp, h: 1000dp) @theme(apply: [studio_dark, compact]) {
            on edit(request) => emit edit(request)
            on revert_override(path) => emit revert(path)
            on color_preview(request) => emit color_preview(request)
            on color_edit(request) => emit color_edit(request)
        }
    }
}
"#;

fn studio_blueprint() -> UiBlueprint {
    fn collect(workspace: &Path, dir: &str, extension: &str, files: &mut Vec<(String, Vec<u8>)>) {
        let entries = fs::read_dir(workspace.join(dir)).unwrap();
        for entry in entries {
            let entry = entry.unwrap();
            let path = entry.path();
            let name = format!("{dir}/{}", entry.file_name().to_str().unwrap());
            if entry.file_type().unwrap().is_dir() {
                collect(workspace, &name, extension, files);
            } else if path.extension().is_some_and(|ext| ext == extension) {
                files.push((name, fs::read(path).unwrap()));
            }
        }
    }

    let types = MODEL_TYPES.strip_prefix("@fret(1)").unwrap();
    let source = format!(
        "@fret(1)\nimport {{ PropertyInspector, InspectorModel as StudioModel, InspectorEditRequest as StudioEditRequest, InspectorColorEdit as StudioColorEdit, studio_dark, compact }} from \"@fret_ui/studio\"\n{types}\n{STUDIO_APP}"
    );
    let mut files = vec![
        (
            "app/fret.toml".into(),
            STUDIO_APP_MANIFEST.as_bytes().to_vec(),
        ),
        ("app/src/main.fret".into(), source.into_bytes()),
    ];
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    for package in ["registries/fret-ui-studio", "registries/fret-ui-icons"] {
        let manifest = format!("{package}/fret.toml");
        files.push((
            manifest.clone(),
            fs::read(workspace.join(manifest)).unwrap(),
        ));
        collect(&workspace, &format!("{package}/src"), "fret", &mut files);
    }
    collect(
        &workspace,
        "registries/fret-ui-studio/locales",
        "ftl",
        &mut files,
    );
    collect(
        &workspace,
        "registries/fret-ui-icons/assets/icons",
        "svg",
        &mut files,
    );
    files.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    UiBlueprint::from_package_files("app", files).unwrap()
}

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
        let blueprint = studio_blueprint();
        let mut tags = CONTROL_TAGS.to_vec();
        tags.extend([ModelInspectorParts::TAG_SPEC, ColorPickerParts::STUDIO_TAG]);
        let (mut tree, mut store) = (UiTree::new(), DataStore::new());
        initialize_rows(&mut store);
        let selection = store.path("selection");
        let model = InspectorModel {
            document: DOCUMENT,
            targets: vec![A, B],
        };
        assert!(store.set(selection, model.to_value()));
        let studio = store.path("studio_model");
        let mut initial_model = model.to_value().as_object().unwrap().clone();
        initial_model.insert("groups".into(), UiValue::List([].into()));
        assert!(store.set(studio, UiValue::from(initial_model)));
        let mount = blueprint
            .compile(&tags)
            .unwrap()
            .mount(&mut tree, &mut store, "Main", tracked_mount())
            .unwrap();
        let panel = mount.named_node("panel").unwrap();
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
fn studio_color_tracks_preview_cancel_and_commit_one_multi_target_undo() {
    let mut ui = StudioInspector::new();
    let before = [
        Color::from_linear(0.8, 0.2, 0.1, 0.4),
        Color::from_linear(0.2, 0.6, 0.3, 0.7),
    ];
    for (id, color) in [A, B].into_iter().zip(before) {
        ui.entries
            .0
            .get_mut(&target(id))
            .unwrap()
            .values
            .insert("tint", color.into());
    }
    ui.refresh();
    let published_colors = |ui: &StudioInspector| {
        [A, B].map(|id| ui.entries.0[&target(id)].values["tint"].as_color().unwrap())
    };
    let (control, trigger, content) = ui
        .mount
        .live_nodes()
        .find_map(|node| {
            if ui.mount.tag(node) != Some("popover") {
                return None;
            }
            let control = ui.base.control(node)?;
            let state = ui.base.state(control)?;
            let trigger = state.part(PartId("trigger"))?;
            (ui.tree.semantic_node(trigger)?.label.as_deref() == Some("Tint")).then_some((
                control,
                trigger,
                state.part(PartId("content"))?,
            ))
        })
        .unwrap();
    let root = ui
        .mount
        .live_nodes()
        .find(|&node| {
            ui.mount.tag(node) == Some(ColorPickerParts::STUDIO_TAG.tag)
                && std::iter::successors(ui.tree.parent(node), |&node| ui.tree.parent(node))
                    .any(|node| node == content)
        })
        .unwrap();
    let studio_model = ui
        .store
        .public_value(ui.store.find_path("studio_model").unwrap())
        .unwrap()
        .as_object()
        .unwrap();
    let tint_row = studio_model["groups"]
        .as_list()
        .unwrap()
        .iter()
        .flat_map(|group| group.as_object().unwrap()["fields"].as_list().unwrap())
        .map(|field| field.as_object().unwrap())
        .find(|field| field["path"].as_str() == Some("tint"))
        .unwrap();
    assert_eq!(
        ui.mount.authored_row_key(&ui.store, root),
        tint_row["id"].as_u64()
    );
    let center = |tree: &UiTree, node| {
        let rect = tree.visual_bounds(node).unwrap();
        [rect.x + rect.width * 0.5, rect.y + rect.height * 0.5]
    };
    let _ = ui.tree.scroll_into_view(ui.mount.root(), trigger);
    ui.layout();
    let surface = ui.mount.root();
    let point = center(&ui.tree, trigger);
    assert!(ui.tree.overlay_anchor_bounds(surface, trigger).is_some());
    for phase in [
        PointerPhase::Down(PointerButton::Primary),
        PointerPhase::Up(PointerButton::Primary),
    ] {
        ui.base.dispatch(
            &mut ui.tree,
            &mut ui.store,
            surface,
            phase.at(PointerId::Mouse, point),
            Default::default(),
        );
    }
    ui.base
        .flush(&mut ui.tree, &mut ui.store, &mut ui.mount)
        .unwrap();
    ui.layout();
    assert_eq!(
        ui.base.state(control).unwrap().accepted_value(),
        &true.into()
    );
    assert_eq!(ui.tree.layer_surface(content), Some(surface));
    let mut picker = ColorPickerController::attach(
        &mut ui.tree,
        &mut ui.store,
        &ui.mount,
        root,
        ColorPicker::new(before[0]).unwrap(),
    )
    .unwrap();
    ui.base
        .flush(&mut ui.tree, &mut ui.store, &mut ui.mount)
        .unwrap();
    ui.layout();
    let plane = ui
        .mount
        .live_nodes()
        .find(|&node| {
            ui.mount.part(node) == Some("plane")
                && std::iter::successors(ui.tree.parent(node), |&node| ui.tree.parent(node))
                    .any(|node| node == root)
        })
        .unwrap();
    let start = center(&ui.tree, plane);
    let end = [start[0] + 12.0, start[1] + 10.0];
    assert_eq!(ui.tree.hit_test(ui.mount.root(), start), Some(plane));
    let mut dispatch = |ui: &mut StudioInspector, event: InputEvent| {
        let surface = ui.mount.root();
        let mut response = ui.base.dispatch(
            &mut ui.tree,
            &mut ui.store,
            surface,
            event.clone(),
            Default::default(),
        );
        picker
            .handle_input(&mut ui.tree, &mut ui.store, surface, &event, &mut response)
            .unwrap();
        let edits: Vec<_> = picker
            .drain_events()
            .filter_map(|event| match event {
                ColorPickerEvent::Edit(edit) => Some(edit),
                _ => None,
            })
            .collect();
        assert!(
            !edits.is_empty(),
            "no picker edit for {event:?}, target {:?}",
            response.target
        );
        for edit in edits {
            assert!(picker.dispatch_authored_edit(
                &mut ui.tree,
                &ui.mount,
                edit,
                ChangeSource::Mouse,
                response.seat
            ));
        }
        let actions = ui
            .store
            .publish_frame(&mut ui.tree, [&mut ui.mount])
            .unwrap()
            .actions;
        assert!(
            actions.iter().all(|published| {
                let expected = if published.edit_phase() == Some(EditPhase::Commit) {
                    "color_edit"
                } else {
                    "color_preview"
                };
                matches!(&published.action, UiAction::Trigger { action, .. }
                if ui.store.action_interner().resolve(*action) == Some(expected))
            }),
            "{actions:?}"
        );
        actions
    };
    for terminal in [EditPhase::Cancel, EditPhase::Commit] {
        let preview = dispatch(
            &mut ui,
            PointerPhase::Down(PointerButton::Primary).at(PointerId::Mouse, start),
        );
        assert_eq!(
            preview
                .iter()
                .map(PublishedAction::edit_phase)
                .collect::<Vec<_>>(),
            [Some(EditPhase::Begin), Some(EditPhase::Live)]
        );
        for action in &preview {
            assert_eq!(ui.deliver(action), InspectorAction::Handled);
        }
        let move_event = PointerPhase::Move([12.0, 10.0]).at(PointerId::Mouse, end);
        let preview = dispatch(&mut ui, move_event);
        for action in &preview {
            assert_eq!(ui.deliver(action), InspectorAction::Handled);
        }
        let view = ui.inspector.view();
        let tint = view
            .sections
            .iter()
            .flat_map(|section| &section.fields)
            .find(|field| field.meta.path == "tint")
            .unwrap();
        assert_eq!(tint.value, Consensus::Mixed);
        let Some(FieldDraft {
            mode: EditMode::Absolute(UiValue::Color(draft)),
            ..
        }) = &tint.draft
        else {
            panic!("expected a color preview draft")
        };
        let draft = *draft;
        assert_eq!(published_colors(&ui), before);
        assert_eq!(ui.history.undo_len(), 0);
        let event = if terminal == EditPhase::Cancel {
            InputEvent::PointerCancel {
                id: PointerId::Mouse,
            }
        } else {
            PointerPhase::Up(PointerButton::Primary).at(PointerId::Mouse, end)
        };
        let [action]: [_; 1] = dispatch(&mut ui, event).try_into().unwrap();
        assert_eq!(action.edit_phase(), Some(terminal));
        let outcome = ui.deliver(&action);
        if terminal == EditPhase::Cancel {
            assert_eq!(outcome, InspectorAction::Handled);
            assert_eq!(published_colors(&ui), before);
            assert_eq!(ui.history.undo_len(), 0);
        } else {
            assert!(
                matches!(outcome, InspectorAction::Applied(receipt) if receipt.applied.changes.len() == 2)
            );
            assert_eq!(published_colors(&ui), [draft; 2]);
        }
        assert!(
            ui.inspector
                .view()
                .sections
                .iter()
                .flat_map(|section| &section.fields)
                .find(|field| field.meta.path == "tint")
                .unwrap()
                .draft
                .is_none()
        );
    }
    assert_eq!(ui.history.undo_len(), 1);
    assert!(
        ui.history
            .try_undo(|edits| ReflectedSink(&mut ui.entries)
                .apply(edits[0].reversed())
                .map(drop))
            .unwrap()
    );
    assert_eq!(published_colors(&ui), before);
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
            .public_value(ui.parts.rows())
            .unwrap()
            .as_list()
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
            let studio = ui
                .store
                .public_value(ui.store.find_path("studio_model").unwrap())
                .unwrap()
                .as_object()
                .unwrap();
            let favorite = studio["groups"]
                .as_list()
                .unwrap()
                .iter()
                .find_map(|group| {
                    let group = group.as_object()?;
                    (group["label"].as_str() == Some("Favorites")).then_some(group)
                })
                .unwrap();
            let field = favorite["fields"].as_list().unwrap()[0]
                .as_object()
                .unwrap();
            let channel = field["channels"].as_list().unwrap()[1].as_object().unwrap();
            let payload = payload.as_object().unwrap();
            assert_eq!(payload["field"], field["id"]);
            assert_eq!(payload["channel"], channel["id"]);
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
        assert_eq!(draft["number"].as_f64(), Some(5.0));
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
        descriptor.effective_property("rows").unwrap().kind,
        "List<InspectorRow>"
    );
    assert_eq!(
        descriptor.effective_property("edit_request").unwrap().kind,
        "String"
    );
    let mut catalog = fret_data::schema::DescriptorCatalog::default();
    catalog.register(descriptor).unwrap();
    parse_blueprint(&model_source(SKIN))
        .unwrap()
        .compile_with_descriptor_catalog(&catalog, &[("fret-inspector", tag)])
        .unwrap();
    for source in [
        SKIN.replace("number: 12.0", "number: \"wrong\""),
        SKIN.replace("number: 12.0", "channel: true"),
        SKIN.replace("selection: InspectorModel", "selection: Consensus<Number?>")
            .replace(
                "model: selection",
                "model: { document: selection, targets: [] }",
            ),
    ] {
        assert!(parse_blueprint(&model_source(&source)).is_err());
    }
    for source in [
        SKIN.replace("model: selection, ", ""),
        SKIN.replace("model: selection", "model: \"wrong\""),
        SKIN.replace("edit_request: \"edit\"", "edit_request: 1"),
    ] {
        let mut store = DataStore::new();
        let selection = store.path("selection");
        let model = InspectorModel {
            document: DOCUMENT,
            targets: vec![A],
        };
        assert!(store.set(selection, model.to_value()));
        initialize_rows(&mut store);
        let blueprint = parse_blueprint(&model_source(&source)).unwrap();
        assert!(
            blueprint
                .compile(&[tag])
                .unwrap()
                .mount(&mut UiTree::new(), &mut store, "Main", tracked_mount())
                .is_err(),
            "{source}"
        );
    }
}

#[test]
fn native_channel_loops_and_requests_use_live_model_and_latest_accepted_value() {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let selection = store.path("selection");
    initialize_rows(&mut store);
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
    let mut mount = parse_blueprint(&model_source(SKIN))
        .unwrap()
        .compile(&[ModelInspectorParts::TAG_SPEC])
        .unwrap()
        .mount(&mut tree, &mut store, "Main", tracked_mount())
        .unwrap();
    let panel = mount.named_node("panel").unwrap();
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
    assert!(mount.state_path(None, "rows").is_none());

    let button = |id| node_with_test_id(&mount, &store, id).unwrap();
    let x = button("Position/0");
    let y = button("Favorite Position/1");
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
        mount
            .active_prop(&store, node, "test_id")
            .is_some_and(|test_id| {
                matches!(
                    test_id.as_str(),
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
    assert!(!store.set(parts.rows(), UiValue::Null));
    assert!(mount.host_action("edit").is_some());
    for node in [x, y] {
        assert!(
            mount
                .request_route(&tree, &store, node, &EventKind::Click)
                .is_some()
        );
        assert!(tree.trigger(node, &EventKind::Click, ChangeSource::Keyboard));
    }
    assert_eq!(tree.queued_authored_input().0.len(), 2);
    assert!(
        tree.queued_authored_input()
            .0
            .iter()
            .all(|(_, event)| event.input_is_current(&tree))
    );
    let requests = store
        .publish_frame(&mut tree, [&mut mount])
        .unwrap()
        .actions;
    assert_eq!(requests.len(), 2, "{requests:?}");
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
    let skin = r#"
        extern readonly selection: InspectorModel
        extern readonly rows: List<InspectorRow>
        action edit(InspectorEditRequest) = "edit"
        export component PropertyInspector() {
            reflection_inspector &panel(model: selection, rows: rows, edit_request: "edit") {
                col as part sections {
                    for row in rows key row.id {
                        if row.path == "tint" && row.scalar.kind == "color" && row.scalar.editable {
                            button(value: "Set tint", test_id: "set_tint") {
                                on click => emit edit({ channel: row.scalar.id, color: #ff0000 })
                            }
                        }
                        if row.path == "weight" {
                            text(row.override_state, test_id: "override_state")
                            if row.override_state == "overridden" {
                                button(value: "Revert weight", test_id: "revert_weight") {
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
    initialize_rows(&mut store);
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
    let mut mount = parse_blueprint(&model_source(skin))
        .unwrap()
        .compile(&[ModelInspectorParts::TAG_SPEC])
        .unwrap()
        .mount(&mut tree, &mut store, "PropertyInspector", tracked_mount())
        .unwrap();
    let panel = mount.named_node("panel").unwrap();
    let mut parts = ModelInspectorParts::attach(&tree, &store, &mount, panel).unwrap();
    let mut controller = InspectorController::default();
    parts
        .publish(&mut controller, &entries, &mut tree, &mut store, &mut mount)
        .unwrap();
    let state = node_with_test_id(&mount, &store, "override_state").unwrap();
    assert_eq!(
        mount.active_prop(&store, state, "value"),
        Some("overridden".into())
    );
    for key in ["set_tint", "revert_weight"] {
        let button = node_with_test_id(&mount, &store, key).unwrap();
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
    assert!(node_with_test_id(&mount, &store, "revert_weight").is_none());
}

#[test]
fn inspector_attachment_publishes_flat_rows_for_an_authored_skin() {
    let source = compile_skin(
        r#"@fret(1)
        extern ledger_rows: List<InspectorFieldRow>
        export component Main() {
            state query: String = ""
            reflection_inspector &panel(rows: ledger_rows) {
                col {
                    text_input &filter(value <=> query using .change) as part filter
                    col as part sections
                }
            }
        }"#,
    );
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let rows = store.path("ledger_rows");
    assert!(store.set(rows, UiValue::List([].into())));
    let mut mount = source
        .mount(&mut tree, &mut store, "Main", tracked_mount())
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
