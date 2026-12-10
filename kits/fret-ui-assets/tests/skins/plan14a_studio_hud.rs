use std::{borrow::Cow, path::PathBuf, sync::Arc, time::Duration};

use accesskit_consumer::{NodeRef, Tree, TreeChangeHandler};
use fret_a11y::{Accessibility, GraftTarget, accesskit};
use fret_base::WriteOutcome;
use fret_core::{
    ActiveInputDevice, ChangeReason, ChangeSource, EditMode, EditPhase, InputEvent, KeyCode,
    KeyStroke, NavDirection, NodeId, PointerButton, PointerId, PseudoState, SeatId, TransactionId,
    TransactionSink, UiAction, UiValue,
    input::{DragKindId, DropZone, PointerPhase},
    semantics::SemanticsRole,
    text::TextLayoutCache,
};
use fret_data::{
    DataStore, FieldKind, UiBlueprint, UiReflect, UiSchema,
    asset::{
        AssetBytes, AssetProvider, AssetUri, CompositeAssetProvider, LoadOutcome,
        MemoryAssetProvider, load_blueprint,
    },
    fret_schema,
    patch::CustomTagSpec,
};
use fret_devtools::{DevTools, DevToolsAction, DevToolsSkin};
use fret_inspector::{
    DocumentEdit, DocumentId, EditReceipt, InspectorAction, InspectorController, InspectorParts,
    InspectorTargets, ModelInspectorParts, ReflectedSink, TargetId, TargetRef, WriteRejection,
    color::{ColorEditKind, ColorPicker, ColorPickerController, ColorPickerEvent},
};
use fret_render::Color;
use fret_test::{Finder, FretTester};
use fret_ui_assets::BuiltinAssetProvider;

use super::{common::node, cpu_preview};

#[path = "../fixtures/inspector_color.rs"]
mod inspector_color;

const HUD: &[(&str, &[u8], &[u8])] = &[
    (
        "index",
        include_bytes!("../../../../registries/recipes/hud/index.fret"),
        include_bytes!("../../assets/fret-ui-hud/index.fret"),
    ),
    (
        "hotbar",
        include_bytes!("../../../../registries/recipes/hud/hotbar.fret"),
        include_bytes!("../../assets/fret-ui-hud/hotbar.fret"),
    ),
    (
        "radial_wheel",
        include_bytes!("../../../../registries/recipes/hud/radial_wheel.fret"),
        include_bytes!("../../assets/fret-ui-hud/radial_wheel.fret"),
    ),
    (
        "dialog_box",
        include_bytes!("../../../../registries/recipes/hud/dialog_box.fret"),
        include_bytes!("../../assets/fret-ui-hud/dialog_box.fret"),
    ),
    (
        "quest_tracker",
        include_bytes!("../../../../registries/recipes/hud/quest_tracker.fret"),
        include_bytes!("../../assets/fret-ui-hud/quest_tracker.fret"),
    ),
    (
        "cue_profiles",
        include_bytes!("../../../../registries/recipes/hud/cue_profiles.fret"),
        include_bytes!("../../assets/fret-ui-hud/cue_profiles.fret"),
    ),
    (
        "typewriter_dialog",
        include_bytes!("../../../../registries/recipes/hud/typewriter_dialog.fret"),
        include_bytes!("../../assets/fret-ui-hud/typewriter_dialog.fret"),
    ),
    (
        "inventory_transfer",
        include_bytes!("../../../../registries/recipes/hud/inventory_transfer.fret"),
        include_bytes!("../../assets/fret-ui-hud/inventory_transfer.fret"),
    ),
    (
        "keybind_capture",
        include_bytes!("../../../../registries/recipes/hud/keybind_capture.fret"),
        include_bytes!("../../assets/fret-ui-hud/keybind_capture.fret"),
    ),
    (
        "hold_action",
        include_bytes!("../../../../registries/recipes/hud/hold_action.fret"),
        include_bytes!("../../assets/fret-ui-hud/hold_action.fret"),
    ),
];

fn load(source: &str) -> UiBlueprint {
    load_with_cues(source, None)
}

fn load_with_cues(source: &str, cue_profiles: Option<&[u8]>) -> UiBlueprint {
    let builtin = BuiltinAssetProvider::new();
    let roots = builtin.package_roots().clone();
    let mut provider = MemoryAssetProvider::new(roots);
    for &(name, source, embedded) in HUD {
        assert_eq!(source, embedded, "HUD mirror differs: {name}");
        let bytes = if name == "cue_profiles" {
            cue_profiles.map_or(AssetBytes::Static(embedded), |bytes| {
                AssetBytes::Shared(Arc::from(bytes))
            })
        } else {
            AssetBytes::Static(embedded)
        };
        provider
            .insert(&format!("@fret-ui/hud/{name}.fret"), bytes)
            .unwrap();
    }
    provider
        .insert(
            "plan.fret",
            AssetBytes::Shared(Arc::from(source.as_bytes())),
        )
        .unwrap();
    let mut assets = CompositeAssetProvider::new(provider, builtin).unwrap();
    match load_blueprint(&mut assets, &AssetUri::new("plan.fret").unwrap()).unwrap() {
        LoadOutcome::Ready(blueprint) => blueprint,
        LoadOutcome::Pending { .. } => panic!("fixture must resolve synchronously"),
    }
}

fn tags(inspector: CustomTagSpec) -> Vec<CustomTagSpec> {
    fret_base::CONTROL_TAGS
        .iter()
        .copied()
        .chain([
            inspector,
            fret_inspector::asset::ASSET_PICKER_TAG,
            fret_inspector::color::ColorPickerParts::tag("hdr_color_picker"),
        ])
        .chain(fret_devtools::DevToolsParts::TAGS.iter().copied())
        .chain(fret_game::mount::GAME_TAGS.iter().copied())
        .collect()
}

fn mount(imports: &str, body: &str, store: DataStore, size: (f32, f32)) -> FretTester {
    mount_with_cues(imports, body, store, size, None)
}

fn mount_with_cues(
    imports: &str,
    body: &str,
    store: DataStore,
    size: (f32, f32),
    cues: Option<&[u8]>,
) -> FretTester {
    let imports = imports.replacen("@fret(1)", "", 1);
    let options_type = if body.contains("hud::Hotbar(") {
        "hud::HotbarSlot"
    } else if body.contains("hud::DialogBox(") {
        "hud::DialogChoice"
    } else if body.contains("hud::QuestTracker(") {
        "hud::Quest"
    } else if body.contains("hud::RadialWheel(") {
        "hud::RadialItem"
    } else {
        "Value"
    };
    let items_type = if body.contains("Menu(") {
        "MenuItem"
    } else if body.contains("Stepper(") {
        "StepItem"
    } else {
        "Value"
    };
    let slides_type = if imports.contains("carousel.fret") {
        "CarouselSlide"
    } else {
        "Value"
    };
    let quests_type = if imports.contains("as hud") {
        "hud::Quest"
    } else {
        "Value"
    };
    let source = format!(
        r#"
        @fret(1)

        {imports}
        extern options: List<{options_type}> = "options"
        extern items: List<{items_type}> = "items"
        extern slides: List<{slides_type}> = "slides"
        extern carousel_page: Int? = "carousel_page"
        extern progress: Number = "progress"
        extern speaker: String = "speaker"
        extern quests: List<{quests_type}> = "quests"
        extern announcement: String = "announcement"
        action choose(Value) = "choose"
        action activate(Value) = "activate"
        action browse() = "browse"
        action track(Value) = "track"
        action aim(Value) = "aim"
        action request_step(Value) = "step"
        state page: Int = 1
        state open: Bool = false
        state query: String = ""
        template Main {{
            box {{
                width: 100%
                height: 100%
                flex-direction: "column"
                gap: 10px
                padding: 8px
                {body}
                button &other {{
                    key: "other"
                    value: "Other player"
                    width: 124px
                    height: 28px
                }}
            }}
        }}
        "#
    );
    let blueprint = load_with_cues(&source, cues);
    let inspector = if imports.contains("template MinimalInspector") {
        InspectorParts::TAG_SPEC
    } else {
        ModelInspectorParts::TAG_SPEC
    };
    let tags = tags(inspector);
    let analysis = blueprint.clone().compile(&tags).unwrap().analyze();
    assert!(analysis.errors.is_empty(), "{:?}", analysis.errors);
    assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);
    let mut ui = FretTester::mount_with_store(blueprint, "Main", size, &tags, store).unwrap();
    pump(&mut ui);
    ui
}

fn pump(ui: &mut FretTester) {
    ui.pump(Duration::from_millis(180)).unwrap();
    ui.pump(Duration::ZERO).unwrap();
}

fn labelled(ui: &FretTester, label: &str) -> NodeId {
    ui.mounted()
        .unwrap()
        .live_nodes()
        .filter(|&node| {
            ui.tree.eligibility(node).is_painted()
                && ui.tree.semantic_node(node).is_some_and(|semantic| {
                    !matches!(
                        semantic.role,
                        SemanticsRole::Text | SemanticsRole::Menu | SemanticsRole::Group
                    ) && semantic.label.as_deref() == Some(label)
                })
        })
        .min_by_key(|&node| (ui.tree.focus_mode(node) == fret_core::FocusMode::None, node))
        .unwrap_or_else(|| panic!("missing visible label {label}"))
}

fn point(ui: &FretTester, node: NodeId) -> [f32; 2] {
    let bounds = ui.tree.visual_bounds(node).unwrap();
    [
        bounds.x + bounds.width * 0.5,
        bounds.y + bounds.height * 0.5,
    ]
}

fn click(ui: &mut FretTester, target: NodeId) {
    let point = point(ui, target);
    for phase in [
        PointerPhase::Down(PointerButton::Primary),
        PointerPhase::Up(PointerButton::Primary),
    ] {
        ui.dispatch(phase.at(PointerId::Mouse, point));
    }
    pump(ui);
}

fn key(ui: &mut FretTester, code: KeyCode) {
    let stroke = KeyStroke::logical(code, Default::default());
    ui.dispatch(InputEvent::KeyDown {
        stroke: stroke.clone(),
        repeat: false,
    });
    ui.dispatch(InputEvent::KeyUp { stroke });
    pump(ui);
}

fn record(fields: &[(&str, UiValue)]) -> UiValue {
    UiValue::Object(Arc::new(
        fields
            .iter()
            .map(|(key, value)| ((*key).into(), value.clone()))
            .collect(),
    ))
}

fn rows(values: impl IntoIterator<Item = UiValue>) -> UiValue {
    UiValue::List(values.into_iter().collect())
}

fn store(values: impl IntoIterator<Item = (&'static str, UiValue)>) -> DataStore {
    let mut store = DataStore::new();
    for (name, value) in values {
        let path = store.path(name);
        if value != UiValue::Null {
            assert!(store.set(path, value));
        }
    }
    store
}

fn item(id: &str, label: &str) -> UiValue {
    record(&[("id", id.into()), ("label", label.into())])
}

fn triggers(ui: &mut FretTester) -> Vec<(String, Option<UiValue>, SeatId)> {
    ui.take_output()
        .actions
        .into_iter()
        .filter_map(|action| match action {
            UiAction::Trigger {
                action,
                payload,
                seat,
                ..
            } => Some((
                ui.store.action_interner().resolve(action).unwrap().into(),
                payload,
                seat,
            )),
            _ => None,
        })
        .collect()
}

struct A11y {
    bridge: Accessibility,
    consumer: Tree,
    text: TextLayoutCache,
}

struct Changes;

impl TreeChangeHandler for Changes {
    fn node_added(&mut self, _: &NodeRef) {}
    fn node_updated(&mut self, _: &NodeRef, _: &NodeRef) {}
    fn focus_moved(&mut self, _: Option<&NodeRef>, _: Option<&NodeRef>) {}
    fn node_removed(&mut self, _: &NodeRef) {}
}

#[derive(Default)]
struct LiveChanges(Vec<String>);

impl TreeChangeHandler for LiveChanges {
    fn node_added(&mut self, node: &NodeRef) {
        if node.live() != accesskit::Live::Off
            && let Some(label) = node.label()
        {
            self.0.push(label);
        }
    }
    fn node_updated(&mut self, previous: &NodeRef, node: &NodeRef) {
        if previous.label() != node.label() {
            self.node_added(node);
        }
    }
    fn focus_moved(&mut self, _: Option<&NodeRef>, _: Option<&NodeRef>) {}
    fn node_removed(&mut self, _: &NodeRef) {}
}

impl A11y {
    fn new(ui: &FretTester) -> Self {
        let mut bridge = Accessibility::default();
        bridge.set_active(true);
        let mut text = TextLayoutCache::new();
        let initial = bridge
            .update(&ui.tree, ui.root(), &mut text, graft())
            .pop()
            .unwrap();
        Self {
            bridge,
            consumer: Tree::new(initial, true),
            text,
        }
    }

    fn update(&mut self, ui: &FretTester) {
        self.update_with(ui, &mut Changes);
    }

    fn update_with(&mut self, ui: &FretTester, handler: &mut impl TreeChangeHandler) {
        for update in self
            .bridge
            .update(&ui.tree, ui.root(), &mut self.text, graft())
        {
            self.consumer.update_and_process_changes(update, handler);
        }
    }

    fn node(&self, node: NodeId) -> NodeRef<'_> {
        self.consumer
            .state()
            .node_by_tree_local_id(
                self.bridge.published_id(node).unwrap(),
                accesskit::TreeId::ROOT,
            )
            .unwrap()
    }
}

fn graft() -> GraftTarget {
    GraftTarget {
        tree_id: accesskit::TreeId::ROOT,
        scale: 1.0,
    }
}

const HUD_IMPORTS: &str = r#"

import "@fret-ui/hud/index.fret" as hud
"#;

#[test]
fn dialog_reveal_uses_supplied_progress_and_respects_reduced_motion() {
    let mut ui = mount(
        HUD_IMPORTS,
        r#"hud::DialogBox(speaker: speaker, line: "Take the stairs.", reveal_progress: progress)"#,
        store([("progress", 0.25.into()), ("speaker", "Guide".into())]),
        (360.0, 240.0),
    );
    let line = node(&ui, "dialog_line");
    let status = node(&ui, "dialog_announcement");
    let reveal = |ui: &FretTester| ui.tree.text_style(line).unwrap().visible_ratio;
    let mut a11y = A11y::new(&ui);
    assert_eq!(reveal(&ui), Some(0.25));
    assert_eq!(a11y.node(status).role(), accesskit::Role::Status);
    assert_eq!(
        a11y.node(status).label().as_deref(),
        Some("Guide: Take the stairs.")
    );
    let mut changes = LiveChanges::default();
    let progress = ui.store.path("progress");
    assert!(ui.store.set(progress, 0.5.into()));
    pump(&mut ui);
    assert_eq!(reveal(&ui), Some(0.5));
    a11y.update_with(&ui, &mut changes);
    assert!(changes.0.is_empty());
    let speaker = ui.store.path("speaker");
    assert!(ui.store.set(speaker, "Scout".into()));
    pump(&mut ui);
    a11y.update_with(&ui, &mut changes);
    assert_eq!(changes.0, ["Scout: Take the stairs."]);
    assert_eq!(node(&ui, "dialog_announcement"), status);
    ui.tree.set_reduced_motion(true);
    pump(&mut ui);
    assert_eq!(reveal(&ui), Some(1.0));
}

#[test]
fn collapsed_quest_completion_announces_once_and_progress_is_silent() {
    let quest = |collapsed, completed, progress: f64| {
        rows([record(&[
            ("id", "quest".into()),
            ("label", "Explore".into()),
            ("collapsed", UiValue::Bool(collapsed)),
            (
                "objectives",
                rows([record(&[
                    ("id", "map".into()),
                    ("label", "Find the map".into()),
                    ("completed", UiValue::Bool(completed)),
                    ("progress", progress.into()),
                ])]),
            ),
        ])])
    };
    let mut ui = mount(
        HUD_IMPORTS,
        r#"hud::QuestTracker(quests: quests, completion_announcement: announcement)"#,
        store([
            ("quests", quest(false, false, 0.1)),
            ("announcement", "".into()),
        ]),
        (360.0, 240.0),
    );
    let mut a11y = A11y::new(&ui);
    let mut changes = LiveChanges::default();
    let quests = ui.store.path("quests");
    let announcement = ui.store.path("announcement");
    let status = node(&ui, "quest_announcement");
    assert!(ui.store.set(quests, quest(false, false, 0.8)));
    pump(&mut ui);
    a11y.update_with(&ui, &mut changes);
    assert!(changes.0.is_empty());
    assert!(ui.store.set(quests, quest(true, false, 0.8)));
    pump(&mut ui);
    assert!(ui.tree.find_by_key(ui.root(), "quest_objective").is_none());
    assert!(ui.store.set(quests, quest(true, true, 1.0)));
    assert!(ui.store.set(announcement, "Find the map complete".into()));
    pump(&mut ui);
    a11y.update_with(&ui, &mut changes);
    assert_eq!(changes.0, ["Find the map complete"]);
    changes.0.clear();
    assert!(ui.store.set(quests, quest(false, true, 1.0)));
    pump(&mut ui);
    a11y.update_with(&ui, &mut changes);
    assert!(changes.0.is_empty());
    assert_eq!(node(&ui, "quest_announcement"), status);
    assert!(ui.tree.find_by_key(ui.root(), "quest_objective").is_some());
}

#[test]
fn color_picker_skins_keep_hdr_swatches_and_reject_stale_samples() {
    let studio = r#"
    @fret(1)

    import "@fret-ui/studio/components/color_picker_popover.fret" as studio
    import "@fret-ui/studio/components/workbench_color_picker.fret" as workbench
    import "@fret-ui/studio/themes/dark.fret"
    "#;
    let minimal = r#"
    @fret(1)

    import "@fret-ui/studio/components/color_picker_popover.fret"
    import "@fret-ui/studio/themes/dark.fret"

    action cancel() = "cancel"
    action sample() = "sample"
    action save() = "save"
    action saved(Color) = "saved"
    template MinimalPicker {
        state picker_view: ColorPickerView? = null
        state picker_swatches: ColorPickerSwatches? = null
        hdr_color_picker &color_picker_panel {
            key: "color-picker-panel"
            flex-direction: "column"
            picker-view: picker_view
            picker-swatches: picker_swatches
            box @part(plane) {
                width: 96px
                height: 24px
            }
            box @part(hue-track) {
                width: 96px
                height: 12px
            }
            box @part(alpha-track) {
                width: 96px
                height: 12px
            }
            button &save_swatch @part(save-swatch) {
                value: "Save swatch"
                height: 24px
                on click => emit save()
            }
            button &eyedropper @part(eyedropper) {
                value: "Eyedropper"
                height: 24px
                on click => emit sample()
            }
            if (picker_view.sampling == true) @key("sampling") {
                button &cancel_eyedropper @part(cancel-eyedropper) {
                    value: "Cancel eyedropper"
                    height: 24px
                    on click => emit cancel()
                }
            }
            for swatch in (picker_swatches.saved) key (swatch.id) @key("saved-swatches") {
                button &saved_swatch @part(saved-swatch) {
                    key: "saved-swatch"
                    width: 32px
                    height: 24px
                    aria-label: swatch.label
                    on click => emit saved(swatch.color)
                }
            }
        }
    }
    "#;
    for (imports, body, root_key, trigger_key) in [
        (
            studio,
            r#"studio::ColorPickerPopover(open <=> open, sample_scope: "Sample this window")"#,
            "color-picker-controls",
            Some("color_picker_trigger"),
        ),
        (
            studio,
            r#"workbench::WorkbenchColorPicker(color: #ccc, label: "Tint", material: null, sample_scope: "Sample this window")"#,
            "color-picker-panel",
            None,
        ),
        (minimal, r#"MinimalPicker()"#, "color-picker-panel", None),
    ] {
        let mut ui = mount(imports, body, DataStore::new(), (540.0, 620.0));
        let root = node(&ui, root_key);
        let hdr = Color {
            r: 4.0,
            g: 0.5,
            b: 0.25,
            a: 0.4,
        };
        let mut picker = ui
            .with_mount(|tree, store, _, mount| {
                let mut picker = ColorPickerController::attach(
                    tree,
                    store,
                    mount,
                    root,
                    ColorPicker::new(hdr).unwrap(),
                )
                .unwrap_or_else(|error| panic!("{body}: {error:?}"));
                picker.open(tree, store).unwrap();
                if body.contains("WorkbenchColorPicker") {
                    let instance = mount.instance(root).unwrap();
                    let open = mount.local_path(instance, "popup_open").unwrap();
                    assert!(store.set(open, true.into()));
                }
                picker
            })
            .unwrap();
        if let Some(trigger_key) = trigger_key {
            let trigger = node(&ui, trigger_key);
            click(&mut ui, trigger);
        }
        pump(&mut ui);
        let _ = ui.take_output();
        if imports == studio {
            let axes = ["plane-saturation", "plane-tone"].map(|part| {
                let mount = ui.mounted().unwrap();
                mount
                    .live_nodes()
                    .find(|&node| mount.part(node) == Some(part) && ui.tree.is_available(node))
                    .unwrap_or_else(|| panic!("missing {part} in {body}"))
            });
            let surface = ui.root();
            let mut a11y = A11y::new(&ui);
            for ((axis, label), value) in axes
                .into_iter()
                .zip(["Saturation", "Value"])
                .zip([0.4, 0.6])
            {
                let published = a11y.node(axis);
                assert_eq!(published.role(), accesskit::Role::SpinButton);
                assert_eq!(published.label().as_deref(), Some(label));
                assert!(published.data().numeric_value().is_some());
                let (target_node, target_tree) = published.locate();
                let request = accesskit::ActionRequest {
                    action: accesskit::Action::SetValue,
                    target_tree,
                    target_node,
                    data: Some(accesskit::ActionData::NumericValue(value)),
                };
                let fret_a11y::ActionResult::Widget(request) =
                    a11y.bridge.action(&mut ui.tree, request)
                else {
                    panic!("{body}: {label} did not accept a numeric action");
                };
                let before = picker.picker().linear();
                assert!(
                    picker
                        .dispatch_semantic(&mut ui.tree, &mut ui.store, surface, request)
                        .unwrap()
                );
                let events: Vec<_> = picker.drain_events().collect();
                assert!(matches!(events.as_slice(), [ColorPickerEvent::Edit(edit)]
                    if edit.phase == EditPhase::Commit && edit.before == before && edit.after == picker.picker().linear()));
                pump(&mut ui);
                a11y.update(&ui);
                let numeric = a11y.node(axis).data().numeric_value().unwrap();
                assert!((numeric - value).abs() < 1e-6);
            }
            picker
                .replace_color(&mut ui.tree, &mut ui.store, hdr)
                .unwrap();
            pump(&mut ui);
        }
        let press = |ui: &mut FretTester, picker: &mut ColorPickerController, target| {
            let button = ui
                .mounted()
                .unwrap()
                .live_nodes()
                .find(|&node| {
                    ui.mounted().unwrap().part(node) == Some(target) && ui.tree.is_available(node)
                })
                .unwrap_or_else(|| panic!("missing {target} in {body}"));
            let bounds = ui.tree.visual_bounds(button).unwrap();
            let hit = ui.tree.hit_test(ui.root(), point(ui, button));
            assert_eq!(hit, Some(button), "{body}: {target} at {bounds:?}");
            click(ui, button);
            let actions = ui.take_output().actions;
            assert!(
                actions.iter().any(|action| ui
                    .with_mount(|tree, store, _, mount| {
                        picker.handle_action(tree, store, mount, action).unwrap()
                    })
                    .unwrap()),
                "{body}: no picker action for {target}: {actions:?}"
            );
            pump(ui);
        };
        press(&mut ui, &mut picker, "save-swatch");
        assert_eq!(picker.picker().saved_swatches(), &[hdr]);
        let replacement = Color {
            r: 0.2,
            g: 0.3,
            b: 0.4,
            a: 0.8,
        };
        picker
            .replace_color(&mut ui.tree, &mut ui.store, replacement)
            .unwrap();
        press(&mut ui, &mut picker, "saved-swatch");
        assert_eq!(picker.picker().linear(), hdr);
        assert!(picker.drain_events().any(|event| matches!(event,
            ColorPickerEvent::Edit(edit) if edit.kind == ColorEditKind::OneShot && edit.after == hdr
        )));
        press(&mut ui, &mut picker, "eyedropper");
        let request = picker
            .drain_events()
            .find_map(|event| match event {
                ColorPickerEvent::EyedropperRequested(request) => Some(request),
                _ => None,
            })
            .unwrap();
        press(&mut ui, &mut picker, "cancel-eyedropper");
        assert!(
            !picker
                .resolve_eyedropper(&ui.tree, &mut ui.store, request, Some(replacement))
                .unwrap()
        );
        press(&mut ui, &mut picker, "eyedropper");
        let current = picker
            .drain_events()
            .find_map(|event| match event {
                ColorPickerEvent::EyedropperRequested(request) => Some(request),
                _ => None,
            })
            .unwrap();
        assert!(
            picker
                .resolve_eyedropper(&ui.tree, &mut ui.store, current, Some(replacement))
                .unwrap()
        );
        assert_eq!(
            picker.picker().linear(),
            Color {
                a: hdr.a,
                ..replacement
            }
        );
    }
}

#[test]
fn short_color_popover_scrolls_to_the_final_saved_swatch() {
    let imports = r#"
    @fret(1)

    import "@fret-ui/studio/components/color_picker_popover.fret" as studio
    import "@fret-ui/studio/themes/dark.fret"
    "#;
    let mut ui = mount(
        imports,
        r#"studio::ColorPickerPopover(open <=> open)"#,
        DataStore::new(),
        (360.0, 235.0),
    );
    let root = node(&ui, "color-picker-controls");
    let colors: Vec<_> = (0..24)
        .map(|index| Color::from_linear(index as f32 / 24.0, 0.5, 0.25, 1.0))
        .collect();
    let mut picker = ui
        .with_mount(|tree, store, _, mount| {
            let mut picker = ColorPickerController::attach(
                tree,
                store,
                mount,
                root,
                ColorPicker::new(Color::WHITE).unwrap(),
            )
            .unwrap();
            picker.open(tree, store).unwrap();
            picker
                .set_saved_swatches(tree, store, colors.iter().copied())
                .unwrap();
            picker
        })
        .unwrap();
    let trigger = node(&ui, "color_picker_trigger");
    click(&mut ui, trigger);
    pump(&mut ui);
    let panel = node(&ui, "color-picker-panel");
    let final_color = *colors.last().unwrap();
    let swatch = ui
        .mounted()
        .unwrap()
        .live_nodes()
        .filter(|&node| ui.mounted().unwrap().part(node) == Some("saved-swatch"))
        .max_by(|left, right| {
            let bounds = |node| ui.tree.bounds(node).unwrap();
            let (left, right) = (bounds(*left), bounds(*right));
            left.y.total_cmp(&right.y).then(left.x.total_cmp(&right.x))
        })
        .unwrap();
    let bounds = ui.tree.visual_bounds(panel).unwrap();
    let [center_x, center_y] = point(&ui, swatch);
    assert!(!bounds.contains(center_x, center_y));
    assert!(
        ui.tree
            .navigate_focus_for_seat(ui.root(), SeatId::PRIMARY, swatch)
    );
    pump(&mut ui);
    let [center_x, center_y] = point(&ui, swatch);
    assert!(
        ui.tree
            .visual_bounds(panel)
            .unwrap()
            .contains(center_x, center_y)
    );
    assert_ne!(ui.tree.scroll_offset(panel), [0.0; 2]);
    let _ = ui.take_output();
    click(&mut ui, swatch);
    let actions = ui.take_output().actions;
    assert!(actions.iter().any(|action| {
        ui.with_mount(|tree, store, _, mount| {
            picker.handle_action(tree, store, mount, action).unwrap()
        })
        .unwrap()
    }));
    assert_eq!(picker.picker().linear(), final_color);
}

#[test]
fn outliner_skins_expose_the_same_visible_indent_guide_slots() {
    let studio = r#"
    @fret(1)

    import "@fret-ui/studio/components/tree_outliner.fret" as studio
    import "@fret-ui/studio/components/workbench_outliner.fret" as workbench
    import "@fret-ui/studio/themes/dark.fret"
    "#;
    let minimal = r#"
    tree_view &outline {
        key: "outline"
        aria-label: "Outliner"
        row-height: 24
        indentation: 12
        height: 150px
        scroll_view &rows {
            key: "rows"
            height: 100%
            flex-direction: "column"
            host_slot &outline_content @part(content) {
                key: "outline_content"
                flex-direction: "column"
            }
        }
    }
    "#;
    for (imports, body, row) in [
        (
            studio,
            r#"studio::TreeOutliner(view_height: 150)"#,
            "studio::TreeOutlinerRow",
        ),
        (
            studio,
            r#"workbench::WorkbenchOutliner(query <=> query) { root { height: 150px } }"#,
            "workbench::WorkbenchOutlinerRow",
        ),
        (
            r#"
            @fret(1)

            template MinimalRow {
                state row_key: String = ""
                state label: String = ""
                box @part(item) {
                    height: 24px
                    box @part(indent) {
                        host_slot &indent_guides @part(guides) { key: "indent-guides" }
                    }
                    box @part(trigger) {
                        width: 16px
                        height: 24px
                    }
                    text {
                        value: label
                    }
                }
            }
            "#,
            minimal,
            "MinimalRow",
        ),
    ] {
        let mut ui = mount(imports, body, DataStore::new(), (360.0, 260.0));
        let outline = ui.base.control(node(&ui, "outline")).unwrap();
        ui.with_mount(|tree, store, base, mount| {
            let mut root = fret_base::TreeRow::new("root", "Root");
            root.expanded = true;
            let child = |key: String, parent: &str| {
                let mut row = fret_base::TreeRow::new(key.clone(), key);
                row.parent = Some(parent.into());
                row
            };
            let mut tail = fret_base::TreeRow::new("tail", "Tail");
            tail.expanded = true;
            let mut entries = vec![root];
            entries.extend((0..32).map(|index| child(format!("row-{index}"), "root")));
            entries.extend([
                tail,
                child("first".into(), "tail"),
                child("last".into(), "tail"),
            ]);
            base.set_tree_view_rows(tree, store, outline, entries)
                .unwrap();
            base.set_tree_view_skin(
                tree,
                store,
                mount,
                outline,
                fret_base::TreeViewSkin::new(Arc::clone(mount.module()), row, 16)
                    .with_drag_kind(DragKindId(7)),
            )
            .unwrap();
        })
        .unwrap();
        pump(&mut ui);
        let viewport = node(&ui, "rows");
        let view = ui.base.tree_view(outline).unwrap();
        assert!(view.row_node("last").is_none());
        let early: Vec<_> = (0..32)
            .filter_map(|index| view.row_node(&format!("row-{index}")))
            .collect();
        assert!(!early.is_empty());
        assert!(ui.tree.set_scroll_offset(viewport, [0.0, 10_000.0]));
        pump(&mut ui);
        let view = ui.base.tree_view(outline).unwrap();
        assert!(view.row_node("row-0").is_none());
        assert!(
            ["tail", "first", "last"]
                .into_iter()
                .filter_map(|key| view.row_node(key))
                .any(|node| early.contains(&node))
        );
        assert!(ui.tree.set_scroll_offset(viewport, [0.0; 2]));
        pump(&mut ui);
        let branch = ui
            .base
            .tree_view(outline)
            .unwrap()
            .row_node("root")
            .unwrap();
        let request = fret_core::semantics::SemanticActionRequest::new(
            &ui.tree,
            branch,
            fret_core::semantics::SemanticsActions::COLLAPSE,
            None,
        );
        let surface = ui.root();
        assert!(
            ui.base
                .dispatch_semantic(
                    &mut ui.tree,
                    &mut ui.store,
                    surface,
                    SeatId::PRIMARY,
                    request
                )
                .is_some()
        );
        pump(&mut ui);
        let view = ui.base.tree_view(outline).unwrap();
        assert!(view.row_info("row-0").is_none());
        for (key, end) in [("first", 1.0), ("last", 0.5)] {
            let row = view.row_node(key).unwrap();
            let guide = ui.tree.find_by_key(row, "indent-guides").unwrap();
            assert!(ui.tree.is_available(guide));
            let guides = view.indent_guides(key).unwrap();
            assert_eq!(guides.spans[0].span, 0.0..end);
            assert_eq!(guides.spans[0].ancestor.as_str(), "tail");
            let guide_bounds = ui.tree.visual_bounds(guide).unwrap();
            let row_bounds = ui.tree.visual_bounds(row).unwrap();
            if imports == studio {
                assert!(guide_bounds.width > 0.0);
                assert_eq!(guide_bounds.height, row_bounds.height);
                assert!(guide_bounds.x >= row_bounds.x);
                assert!(guide_bounds.x + guide_bounds.width <= row_bounds.x + row_bounds.width);
            }
            assert_eq!(A11y::new(&ui).node(row).role(), accesskit::Role::TreeItem);
        }
        if imports == studio {
            let source = view.row_node("root").unwrap();
            let target = view.row_node("first").unwrap();
            let id = PointerId::Mouse;
            ui.dispatch(InputEvent::PointerDown {
                id,
                button: PointerButton::Primary,
                point: point(&ui, source),
            });
            for (name, zone, fraction) in [
                ("before", DropZone::Before, 0.1),
                ("inside", DropZone::Inside, 0.5),
                ("after", DropZone::After, 0.9),
            ] {
                let bounds = ui.tree.visual_bounds(target).unwrap();
                ui.dispatch(InputEvent::PointerMove {
                    id,
                    point: [bounds.x + 120.0, bounds.y + bounds.height * fraction],
                    delta: [0.0, 20.0],
                });
                pump(&mut ui);
                assert_eq!(ui.tree.drag_over(), Some((target, zone)));
                assert_eq!(ui.tree.state_attr(target, "data-drop-zone"), Some(name));
                let style = ui.tree.style(target).unwrap();
                match zone {
                    DropZone::Before | DropZone::After => {
                        let offset = if zone == DropZone::Before { 1.0 } else { -1.0 };
                        assert!(
                            style
                                .decoration
                                .unwrap()
                                .shadows
                                .iter()
                                .any(|shadow| shadow.inset && shadow.offset == [0.0, offset])
                        );
                    }
                    DropZone::Inside => assert!(
                        style
                            .decoration
                            .unwrap()
                            .shadows
                            .iter()
                            .any(|shadow| shadow.inset && shadow.spread == 2.0)
                    ),
                }
            }
        }
    }
}

#[test]
fn devtools_skins_pick_from_the_surface_and_publish_accessibility() {
    let official = r#"
    @fret(1)

    import "@fret-ui/studio/components/devtools.fret" as studio
    import "@fret-ui/studio/themes/dark.fret"
    template Main {
        studio::DevTools()
    }
    "#;
    let minimal = r#"
    @fret(1)

    action fret_devtools_pick() = "fret.devtools.pick"
    template Panel {
        state view: String = "elements"
        state elements: Value = null
        state element_query: String = ""
        state cascade: Value = null
        state store_model: Value = null
        state store_query: String = ""
        state store_draft: String = ""
        state events: Value = null
        state perf: Value = null
        devtools_panel {
            flex-direction: "column"
            button &pick {
                key: "pick"
                value: "Pick an element"
                height: 24px
                on click => emit fret_devtools_pick()
            }
            box @part(elements) {
                flex-direction: "column"
                host_slot &nodes @part(element-rows) {
                    key: "nodes"
                    scroll-axis: "vertical"
                    width: 180px
                    height: 64px
                }
                text @part(accessibility-details) {
                    value: f"Role: {elements.accessibility.role}"
                }
            }
            box @part(cascade)
            box @part(store)
            box @part(events)
            box @part(perf) {
                box @part(perf-plot)
            }
        }
    }
    template Row {
        state label: String = ""
        state depth: Int = 0
        state branch: Bool = false
        state expanded: Bool = false
        state selected: Bool = false
        devtools_element {
            height: 20px
            text @part(item) {
                value: label
            }
        }
    }
    "#;
    for (source, panel, row, pick) in [
        (
            official,
            "studio::DevTools",
            "studio::DevToolsElement",
            "devtools_pick",
        ),
        (minimal, "Panel", "Row", "pick"),
    ] {
        let program = load(source)
            .compile(&tags(ModelInspectorParts::TAG_SPEC))
            .unwrap();
        let analysis = program.analyze();
        assert!(analysis.errors.is_empty(), "{:?}", analysis.errors);
        assert!(analysis.warnings.is_empty(), "{:?}", analysis.warnings);
        let skin = DevToolsSkin::new(program, panel, row, 20.0, 8);
        let mut ui = mount(
            "",
            r#"
            host_slot &tools_host {
                key: "tools_host"
                width: 380px
                height: 385px
            }
            "#,
            DataStore::new(),
            (560.0, 540.0),
        );
        let root = ui.root();
        let parent = node(&ui, "tools_host");
        let subject = node(&ui, "other");
        let mut tools = DevTools::default();
        tools
            .open(&mut ui.tree, &mut ui.store, root, parent, &skin)
            .unwrap();
        tools.sync(&mut ui.tree, &mut ui.store, &mut []).unwrap();
        pump(&mut ui);
        let button = ui.tree.find_by_key(tools.root().unwrap(), pick).unwrap();
        click(&mut ui, button);
        let output = ui.take_output();
        assert!(output.actions.iter().any(|action| {
            tools
                .handle_action(&mut ui.tree, &mut ui.store, &mut [], action)
                .unwrap()
                == DevToolsAction::Handled
        }));
        assert!(tools.is_picking());
        let location = point(&ui, subject);
        for phase in [
            PointerPhase::Down(PointerButton::Primary),
            PointerPhase::Up(PointerButton::Primary),
        ] {
            assert!(
                tools
                    .pick_input(
                        &mut ui.tree,
                        &mut ui.store,
                        &mut [],
                        root,
                        &phase.at(PointerId::Mouse, location)
                    )
                    .unwrap()
            );
        }
        assert_eq!(tools.selected(), Some(subject));
        assert!(!tools.is_picking());
        pump(&mut ui);
        tools.sync(&mut ui.tree, &mut ui.store, &mut []).unwrap();
        let elements = ui
            .store
            .inspect_paths(usize::MAX)
            .find(|(_, name, _)| name.ends_with(".elements"))
            .and_then(|(path, _, _)| ui.store.public_value(path))
            .unwrap();
        let accessibility = elements.as_object().unwrap()["accessibility"]
            .as_object()
            .unwrap();
        assert_eq!(accessibility["role"].as_str(), Some("Button"));
        assert_eq!(accessibility["label"].as_str(), Some("Other player"));
    }
}

#[test]
fn devtools_commands_are_outside_the_five_tab_tablist() {
    let ui = mount(
        r#"
        @fret(1)

        import "@fret-ui/studio/components/devtools.fret" as studio
        import "@fret-ui/studio/themes/dark.fret"
        "#,
        "studio::DevTools",
        DataStore::new(),
        (560.0, 400.0),
    );
    let a11y = A11y::new(&ui);
    let tablist = a11y.node(node(&ui, "devtools_tabs"));
    assert_eq!(tablist.role(), accesskit::Role::TabList);
    assert_eq!(
        tablist
            .children()
            .map(|child| child.role())
            .collect::<Vec<_>>(),
        [accesskit::Role::Tab; 5]
    );
    for key in ["devtools_pick", "devtools-close"] {
        let command = a11y.node(node(&ui, key));
        assert_eq!(command.role(), accesskit::Role::Button);
        assert!(
            std::iter::successors(command.parent(), |parent| parent.parent())
                .all(|parent| parent.id() != tablist.id())
        );
    }
}

#[test]
fn hud_pointer_and_gamepad_agree_without_stealing_the_other_seat() {
    for (official, minimal, target, action, payload) in [
        (
            r#"hud::Hotbar(slots: options, current: "first") { on activate(id) => emit activate(id) }"#,
            r#"
            box {
                role: "group"
                button {
                    value: "First"
                    width: 64px
                    height: 40px
                    selected: true
                    on click => emit activate("first")
                }
            }
            "#,
            "First",
            "activate",
            Some("first"),
        ),
        (
            r#"hud::DialogBox(speaker: "Guide", line: "Keep going.", choices: options) { on choose(id) => emit choose(id) }"#,
            r#"
            box {
                role: "group"
                button {
                    value: "First"
                    width: 64px
                    height: 40px
                    on click => emit choose("first")
                }
            }
            "#,
            "First",
            "choose",
            Some("first"),
        ),
        (
            r#"hud::QuestTracker(quests: options, show_track: true) { on track(id) => emit track(id) }"#,
            r#"
            box {
                role: "group"
                button {
                    value: "Track: First"
                    width: 100px
                    height: 40px
                    on click => emit track("first")
                }
            }
            "#,
            "Track: First",
            "track",
            Some("first"),
        ),
        (
            r#"hud::RadialWheel(items: options) { on select(id) => emit aim(id) }"#,
            r#"
            radial_menu &wheel {
                key: "wheel"
                aria-label: "Action wheel"
                width: 264px
                height: 264px
                value: null
                on change(value) => emit aim(value)
                box @part(item) {
                    aria-label: "First"
                    item-key: "first"
                    width: 64px
                    height: 40px
                }
            }
            "#,
            "Action wheel",
            "aim",
            Some("first"),
        ),
    ] {
        for (imports, body) in [(HUD_IMPORTS, official), ("", minimal)] {
            let make_ui = || {
                mount(
                    imports,
                    body,
                    store([("options", rows([item("first", "First")]))]),
                    (400.0, 460.0),
                )
            };
            let mut ui = make_ui();
            let binding = if target == "Action wheel" {
                node(&ui, "wheel")
            } else {
                labelled(&ui, target)
            };
            let other = node(&ui, "other");
            let second_seat = SeatId(3);
            assert!(ui.tree.set_focus_for_seat(ui.root(), second_seat, other));
            let a11y = A11y::new(&ui);
            if target == "Action wheel" {
                let [x, y] = point(&ui, binding);
                for phase in [
                    PointerPhase::Down(PointerButton::Primary),
                    PointerPhase::Up(PointerButton::Primary),
                ] {
                    ui.dispatch(phase.at(PointerId::Mouse, [x + 65.0, y]));
                }
                pump(&mut ui);
            } else {
                assert_eq!(a11y.node(binding).role(), accesskit::Role::Button);
                click(&mut ui, binding);
            }
            let pointer = triggers(&mut ui);
            assert_eq!(ui.tree.focused_for_seat(second_seat), Some(other));
            let mut ui = make_ui();
            let binding = if target == "Action wheel" {
                node(&ui, "wheel")
            } else {
                labelled(&ui, target)
            };
            let other = node(&ui, "other");
            assert!(ui.tree.set_focus_for_seat(ui.root(), second_seat, other));
            assert!(
                ui.tree
                    .set_focus_for_seat(ui.root(), SeatId::PRIMARY, binding)
            );
            if target == "Action wheel" {
                let control = ui.base.control(binding).unwrap();
                let root = ui.root();
                assert!(
                    ui.base
                        .aim_radial_menu(
                            &mut ui.tree,
                            root,
                            SeatId::PRIMARY,
                            control,
                            [1.0, 0.0],
                            0.0
                        )
                        .is_some()
                );
            }
            ui.dispatch(InputEvent::Confirm {
                device: ActiveInputDevice::Gamepad,
                seat: SeatId::PRIMARY,
            });
            pump(&mut ui);
            let gamepad = triggers(&mut ui);
            assert_eq!(
                pointer,
                [(action.into(), payload.map(UiValue::from), SeatId::PRIMARY)],
                "{target}"
            );
            assert_eq!(pointer, gamepad, "{target}");
            assert_eq!(ui.tree.focused_for_seat(second_seat), Some(other));
        }
    }
}

fn radial_options() -> UiValue {
    rows([
        item("east", "East"),
        item("south", "South"),
        item("west", "West"),
        item("north", "North"),
    ])
}

fn radial_click(ui: &mut FretTester, wheel: NodeId, offset: [f32; 2]) {
    let [center_x, center_y] = point(ui, wheel);
    for phase in [
        PointerPhase::Down(PointerButton::Primary),
        PointerPhase::Up(PointerButton::Primary),
    ] {
        let location = [center_x + offset[0], center_y + offset[1]];
        let reply = ui.dispatch(phase.at(PointerId::Mouse, location));
        assert!(reply.consumed, "{phase:?} at {location:?}: {reply:?}");
    }
    pump(ui);
}

fn radial_confirm(ui: &mut FretTester, wheel: NodeId, seat: SeatId, direction: [f32; 2]) {
    let root = ui.root();
    assert!(ui.tree.set_focus_for_seat(root, seat, wheel));
    let control = ui.base.control(wheel).unwrap();
    assert!(
        ui.base
            .aim_radial_menu(&mut ui.tree, root, seat, control, direction, 0.0)
            .is_some()
    );
    ui.dispatch(InputEvent::Confirm {
        device: ActiveInputDevice::Gamepad,
        seat,
    });
    pump(ui);
}

#[test]
fn radial_pointer_uses_deadzone_and_angle_even_over_labels() {
    let mut ui = mount(
        HUD_IMPORTS,
        r#"hud::RadialWheel(items: options, value: selection, size: 180, deadzone: 22) { on select(id) => emit choose(id) }"#,
        store([("options", radial_options()), ("selection", "west".into())]),
        (360.0, 270.0),
    );
    let wheel = node(&ui, "wheel");
    let east = labelled(&ui, "East");
    let [center_x, center_y] = point(&ui, wheel);
    let east_bounds = ui.tree.visual_bounds(east).unwrap();
    assert!(east_bounds.contains(center_x + 15.0, center_y));
    radial_click(&mut ui, wheel, [15.0, 0.0]);
    assert!(triggers(&mut ui).is_empty());
    assert!(east_bounds.contains(center_x + 11.0, center_y + 13.0));
    radial_click(&mut ui, wheel, [11.0, 13.0]);
    assert!(triggers(&mut ui).is_empty());
    radial_click(&mut ui, wheel, [37.0, 38.0]);
    assert_eq!(
        triggers(&mut ui),
        [("choose".into(), Some("south".into()), SeatId::PRIMARY)]
    );
    let mut ui = mount(
        HUD_IMPORTS,
        r#"hud::RadialWheel(items: options, value: selection, size: 180, deadzone: 22) { on select(id) => emit choose(id) }"#,
        store([("options", radial_options()), ("selection", "west".into())]),
        (360.0, 270.0),
    );
    let wheel = node(&ui, "wheel");
    radial_confirm(&mut ui, wheel, SeatId::PRIMARY, [0.37, 0.38]);
    assert_eq!(
        triggers(&mut ui),
        [("choose".into(), Some("south".into()), SeatId::PRIMARY)]
    );
}

#[test]
fn two_radial_instances_in_one_mount_confirm_while_the_first_receipt_is_pending() {
    let imports = format!("{HUD_IMPORTS}\nextern seat0: String\nextern seat1: String");
    let mut ui = mount(
        &imports,
        r#"
        box {
            gap: 16px
            box &player_zero {
                key: "player_zero"
                hud::RadialWheel(items: options, value: seat0, size: 180) { on select(id) => emit choose(id) }
            }
            box &player_one {
                key: "player_one"
                hud::RadialWheel(items: options, value: seat1, size: 180) { on select(id) => emit choose(id) }
            }
        }
        "#,
        store([
            ("options", radial_options()),
            ("seat0", "east".into()),
            ("seat1", "east".into()),
        ]),
        (480.0, 270.0),
    );
    let wheels = ["player_zero", "player_one"]
        .map(|key| ui.tree.find_by_key(node(&ui, key), "wheel").unwrap());
    let paths = ["seat0", "seat1"].map(|name| ui.store.path(name));
    let capture = |ui: &mut FretTester, seat, wheel, selection| {
        let [write] = ui.take_output().actions.try_into().unwrap();
        assert!(
            matches!(&write, UiAction::Trigger { payload: Some(value), source, seat: actual_seat, .. }
            if *source == wheel && *actual_seat == seat && value.as_str() == Some(selection))
        );
        write
    };
    radial_confirm(&mut ui, wheels[0], SeatId(0), [0.0, 1.0]);
    let first = capture(&mut ui, SeatId(0), wheels[0], "south");
    assert!(ui.base.edit_key_for_action(&first).is_some());
    radial_confirm(&mut ui, wheels[1], SeatId(1), [-1.0, 0.0]);
    let second = capture(&mut ui, SeatId(1), wheels[1], "west");
    assert!(ui.base.edit_key_for_action(&first).is_some());
    for (write, path, selection) in [(second, paths[1], "west"), (first, paths[0], "south")] {
        let canonical = UiValue::from(selection);
        assert!(ui.store.set(path, canonical.clone()));
        let revision = ui.store.revision(path).unwrap();
        assert!(ui.acknowledge_base_write(
            &write,
            fret_base::WriteOutcome::Accepted {
                canonical,
                revision
            }
        ));
    }
    assert_eq!(
        ui.store.get(paths[0]).and_then(UiValue::as_str),
        Some("south")
    );
    assert_eq!(
        ui.store.get(paths[1]).and_then(UiValue::as_str),
        Some("west")
    );
}

#[test]
fn hud_cue_profiles_keep_haptics_and_seat_on_activation() {
    const CUE: &str = "@fret-ui/app/cues/menu-select";
    let imports = format!("{HUD_IMPORTS}\nextern selection: String");
    let profile = format!(
        r#"
        @fret(1)
        export style (.hud-cue-click) {{
            @cue(click, "{CUE}", haptic: "light")
        }}
        export style (.hud-cue-radial) {{
            @cue(value-change, "{CUE}", haptic: "light")
        }}
        "#
    );
    for (call, event, label) in [
        ("hud::Hotbar(slots: options", "activate", "East"),
        ("hud::DialogBox(choices: options", "choose", "East"),
        (
            "hud::QuestTracker(quests: options, show_track: true",
            "track",
            "Track: East",
        ),
        (
            "hud::RadialWheel(items: options, value: selection, size: 180",
            "select",
            "Action wheel",
        ),
    ] {
        for configured in [false, true] {
            for gamepad in [false, true] {
                let radial = label == "Action wheel";
                let config = match (configured, radial) {
                    (true, true) => ", cue: \"hud-cue-radial\"",
                    (true, false) => ", cue: \"hud-cue-click\"",
                    _ => "",
                };
                let mut ui = mount_with_cues(
                    &imports,
                    &format!("{call}{config}) {{ on {event}(id) => emit choose(id) }}"),
                    store([
                        ("options", rows([item("east", "East")])),
                        ("selection", "old".into()),
                    ]),
                    (400.0, 420.0),
                    configured.then_some(profile.as_bytes()),
                );
                let target = if radial {
                    node(&ui, "wheel")
                } else {
                    labelled(&ui, label)
                };
                let seat = if gamepad { SeatId(1) } else { SeatId::PRIMARY };
                if gamepad && radial {
                    radial_confirm(&mut ui, target, seat, [1.0, 0.0]);
                } else if gamepad {
                    assert!(ui.tree.set_focus_for_seat(ui.root(), seat, target));
                    ui.dispatch(InputEvent::Confirm {
                        device: ActiveInputDevice::Gamepad,
                        seat,
                    });
                } else if radial {
                    radial_click(&mut ui, target, [45.0, 0.0]);
                } else {
                    click(&mut ui, target);
                }
                let mut output = ui.take_output();
                if radial {
                    let write = output
                        .actions
                        .iter()
                        .find(|action| matches!(action, UiAction::Trigger { .. }))
                        .unwrap();
                    let canonical = "east".into();
                    let path = ui.store.path("selection");
                    assert!(ui.store.set(path, UiValue::clone(&canonical)));
                    let revision = ui.store.revision(path).unwrap();
                    assert!(ui.acknowledge_base_write(
                        write,
                        fret_base::WriteOutcome::Accepted {
                            canonical,
                            revision
                        }
                    ));
                    output.cues.extend(ui.take_output().cues);
                }
                if configured {
                    let [cue] = output.cues.as_slice() else {
                        panic!("{label} gamepad={gamepad}: {:?}", output.cues);
                    };
                    assert_eq!(cue.cue.0, CUE);
                    assert_eq!(cue.haptic, fret_core::input::HapticKind::Light);
                    assert_eq!(cue.seat, seat);
                    assert_eq!(
                        cue.trigger,
                        if radial {
                            fret_core::CueTrigger::ValueChange
                        } else {
                            fret_core::CueTrigger::Click
                        }
                    );
                } else {
                    assert!(output.cues.is_empty());
                }
            }
        }
    }
}

const APP_IMPORTS: &str = r#"

import "@fret-ui/app/components/file_dropzone.fret"
import "@fret-ui/app/components/stepper.fret"
import "@fret-ui/app/components/carousel.fret"
import "@fret-ui/app/themes/light.fret"
"#;

fn active_carousel_slide(ui: &FretTester) -> NodeId {
    let mount = ui.mounted().unwrap();
    mount
        .live_nodes()
        .find(|&node| {
            mount.part(node) == Some("slide")
                && ui.tree.state_attr(node, "data-active") == Some("true")
        })
        .unwrap_or_else(|| node(ui, "slide"))
}

#[test]
fn app_requests_remain_host_owned_and_carousel_is_bounded() {
    let official = r#"
    FileDropzone(show_browse: true) { on browse => emit browse() }
    Stepper(steps: items, current: current) { on request_step(id) => emit request_step(id) }
    Carousel(slides: slides, page <=> page)
    "#;
    let minimal = r##"
    box &file_dropzone {
        key: "file_dropzone"
        drop-kinds: "external-files"
        role: "group"
        aria-label: "Drop files here"
        height: 50px
        button &browse_files {
            key: "browse_files"
            value: "Browse files"
            on click => emit browse()
            width: 100px
            height: 28px
        }
    }
    box &stepper {
        key: "stepper"
        role: "navigation"
        aria-label: "Steps"
        for step in (items) key (step.id) {
            button &step {
                aria-label: step.label
                height: 28px
                on click => emit request_step(step.id)
                disabled: step.disabled == true
                selected: step.id == current
                aria-current: step.id == current ? "step" : "false"
                described-by: step.completed == true ? "#done" : null
                text {
                    value: step.label
                }
                if (step.completed == true) {
                    text &done {
                        value: "Completed"
                    }
                }
            }
        }
    }
    box {
        role: "group"
        aria-label: "Carousel"
        flex-direction: "column"
        for slide, index in (items) key (slide.id) {
            if (index + 1 == page) {
                box &slide {
                    key: "slide"
                    role: "group"
                    aria-label: slide.label
                    text {
                        value: slide.label
                    }
                }
            }
        }
        text &pagination_page {
            key: "pagination_page"
            value: f"{page} / 3"
            role: "status"
            aria-live: "polite"
        }
        button &pagination_previous {
            value: "Previous slide"
            disabled: page == 1
            height: 28px
            on click => {
                set page = page - 1
            }
        }
        button &pagination_next {
            value: "Next slide"
            disabled: page == 3
            height: 28px
            on click => {
                set page = page + 1
            }
        }
    }
    "##;
    for (imports, body) in [(APP_IMPORTS, official), ("", minimal)] {
        let items = rows([
            record(&[
                ("id", "first".into()),
                ("label", "First".into()),
                ("completed", true.into()),
            ]),
            item("second", "Second"),
            record(&[
                ("id", "blocked".into()),
                ("label", "Blocked".into()),
                ("disabled", true.into()),
            ]),
        ]);
        let mut ui = mount(
            &format!(
                r#"
            {imports}
            extern current: String = "current"
            "#
            ),
            body,
            store([
                ("items", items),
                (
                    "slides",
                    rows([
                        item("first", "First"),
                        item("second", "Second"),
                        item("blocked", "Blocked"),
                    ]),
                ),
                ("current", "first".into()),
            ]),
            (440.0, 520.0),
        );
        let zone = node(&ui, "file_dropzone");
        let browse = labelled(&ui, "Browse files");
        let step = labelled(&ui, "Second");
        let blocked = labelled(&ui, "Blocked");
        let next = labelled(&ui, "Next slide");
        let previous = labelled(&ui, "Previous slide");
        let mut a11y = A11y::new(&ui);
        let first_step = ui.tree.children(node(&ui, "stepper"))[0];
        assert_eq!(
            a11y.node(first_step).data().aria_current(),
            Some(accesskit::AriaCurrent::Step)
        );
        let done = ui
            .tree
            .semantic_node(first_step)
            .unwrap()
            .described_by
            .unwrap();
        assert_eq!(
            ui.tree.semantic_node(done).unwrap().label.as_deref(),
            Some("Completed")
        );
        assert_eq!(a11y.node(browse).role(), accesskit::Role::Button);
        assert!(a11y.node(blocked).is_disabled());
        assert!(a11y.node(previous).is_disabled());
        let paths = vec![PathBuf::from("image.png")];
        let location = point(&ui, zone);
        ui.dispatch(InputEvent::ExternalFileHover {
            paths: paths.clone(),
            point: location,
        });
        assert!(ui.tree.pseudo_state(zone).contains(PseudoState::DRAG_OVER));
        ui.dispatch(InputEvent::ExternalFileDrop {
            paths: paths.clone(),
            point: location,
        });
        assert!(ui.take_output().actions.into_iter().any(|action| matches!(action,
            UiAction::ExternalFileDrop { target, paths: dropped, .. } if target == zone && dropped == paths
        )));
        click(&mut ui, browse);
        let output = triggers(&mut ui);
        let [(action, payload, seat)] = output.as_slice() else {
            panic!("expected one browse action, got {output:?}");
        };
        assert_eq!(action, "browse");
        assert_eq!(*payload, None);
        assert_eq!(*seat, SeatId::PRIMARY);
        click(&mut ui, blocked);
        assert!(triggers(&mut ui).is_empty());
        click(&mut ui, step);
        assert_eq!(
            triggers(&mut ui),
            [("step".into(), Some("second".into()), SeatId::PRIMARY)]
        );
        assert!(
            ui.tree
                .pseudo_state(first_step)
                .contains(PseudoState::SELECTED)
        );
        assert!(!ui.tree.pseudo_state(step).contains(PseudoState::SELECTED));
        let current = ui.store.path("current");
        assert!(ui.store.set(current, "second".into()));
        pump(&mut ui);
        assert!(ui.tree.pseudo_state(step).contains(PseudoState::SELECTED));
        assert!(
            !ui.tree
                .pseudo_state(first_step)
                .contains(PseudoState::SELECTED)
        );

        let mut slide = active_carousel_slide(&ui);
        for label in ["Second", "Blocked"] {
            click(&mut ui, next);
            assert!(!ui.tree.is_available(slide));
            slide = active_carousel_slide(&ui);
            assert_eq!(
                ui.tree.semantic_node(slide).unwrap().label.as_deref(),
                Some(label)
            );
        }
        click(&mut ui, next);
        assert_eq!(active_carousel_slide(&ui), slide);
        a11y.update(&ui);
        assert!(a11y.node(next).is_disabled());
        assert!(!a11y.node(previous).is_disabled());
        let status = node(&ui, "pagination_page");
        assert_eq!(a11y.node(status).role(), accesskit::Role::Status);
        assert_eq!(
            a11y.node(status).data().live(),
            Some(accesskit::Live::Polite)
        );
        assert_eq!(
            ui.tree.kind(status),
            Some(&fret_core::NodeKind::Text("3 / 3".into()))
        );
    }
}

#[test]
fn drag_only_dropzone_has_no_browse_button_and_still_accepts_files() {
    let mut ui = mount(
        APP_IMPORTS,
        r#"FileDropzone()"#,
        DataStore::new(),
        (360.0, 200.0),
    );
    let zone = node(&ui, "file_dropzone");
    assert!(ui.tree.find_by_key(zone, "browse_files").is_none());
    let paths = vec![PathBuf::from("image.png")];
    let point = point(&ui, zone);
    ui.dispatch(InputEvent::ExternalFileHover {
        paths: paths.clone(),
        point,
    });
    assert!(ui.tree.pseudo_state(zone).contains(PseudoState::DRAG_OVER));
    ui.dispatch(InputEvent::ExternalFileDrop {
        paths: paths.clone(),
        point,
    });
    assert!(ui.take_output().actions.into_iter().any(|action| matches!(action,
        UiAction::ExternalFileDrop { target, paths: dropped, .. } if target == zone && dropped == paths
    )));
}

#[test]
fn carousel_defaults_null_then_clamps_async_shrinks_without_rewriting_the_page() {
    let mut ui = mount(
        APP_IMPORTS,
        r#"Carousel(slides: slides, page <=> carousel_page)"#,
        store([
            ("slides", radial_options()),
            ("carousel_page", UiValue::Null),
        ]),
        (360.0, 220.0),
    );
    let page = ui.store.path("carousel_page");
    let slides = ui.store.path("slides");
    let assert_page = |ui: &FretTester, label, status: &str| {
        assert_eq!(
            ui.tree
                .semantic_node(active_carousel_slide(ui))
                .unwrap()
                .label
                .as_deref(),
            Some(label)
        );
        assert_eq!(
            ui.tree.kind(node(ui, "pagination_page")),
            Some(&fret_core::NodeKind::Text(status.into()))
        );
    };
    assert_page(&ui, "East", "1 / 4");
    let east = ui.tree.occupant_id(active_carousel_slide(&ui)).unwrap();
    let all_slides: Vec<_> = ui
        .mounted()
        .unwrap()
        .live_nodes()
        .filter(|&node| ui.mounted().unwrap().part(node) == Some("slide"))
        .map(|node| (node, ui.tree.occupant_id(node).unwrap()))
        .collect();
    assert_eq!(all_slides.len(), 4);
    let next = labelled(&ui, "Next slide");
    click(&mut ui, next);
    let actions = ui.take_output().actions;
    let commits: Vec<_> = actions
        .iter()
        .filter(|action| {
            matches!(
                action,
                UiAction::SetPath {
                    phase: EditPhase::Commit,
                    ..
                }
            )
        })
        .collect();
    let [write] = commits.as_slice() else {
        panic!("expected one carousel commit action, got {actions:?}");
    };
    assert!(
        matches!(write, UiAction::SetPath { path, mode: EditMode::Absolute(value), .. } if *path == page && (value.as_i64() == Some(2) || value.as_f64() == Some(2.0)))
    );
    let revision = ui.store.revision(page).unwrap() + 1;
    assert!(ui.acknowledge_base_write(
        write,
        fret_base::WriteOutcome::Accepted {
            canonical: 2.into(),
            revision,
        }
    ));
    pump(&mut ui);
    assert_eq!(ui.store.get(page), Some(&UiValue::Null));
    assert_page(&ui, "South", "2 / 4");
    for (slide, occupant) in all_slides {
        assert_eq!(ui.tree.occupant_id(slide), Some(occupant));
    }
    assert!(ui.store.set(page, 2.into()));
    pump(&mut ui);
    assert_page(&ui, "South", "2 / 4");
    assert!(ui.store.set(slides, rows([item("east", "East")])));
    pump(&mut ui);
    assert_page(&ui, "East", "1 / 1");
    assert_eq!(ui.tree.occupant_id(active_carousel_slide(&ui)), Some(east));
    assert_eq!(ui.store.get(page), Some(&UiValue::I64(2)));
    assert!(A11y::new(&ui).node(next).is_disabled());
}

#[test]
fn two_submenu_levels_route_keyboard_and_restore_focus() {
    let imports = r#"
    @fret(1)

    import "@fret-ui/app/components/menu.fret"
    import "@fret-ui/app/themes/light.fret"
    "#;
    let official =
        r#"Menu(trigger_label: "Commands", items: items) { on select(id) => emit choose(id) }"#;
    let minimal = r#"
    menu {
        button @part(trigger) {
            value: "Commands"
            width: 94px
            height: 32px
        }
        box @part(content) {
            width: 162px
            flex-direction: "column"
            aria-label: "Commands"
            menu @part(entry) {
                box @part(trigger) {
                    aria-label: "More"
                    width: 162px
                    height: 28px
                }
                box @part(content) {
                    width: 155px
                    flex-direction: "column"
                    aria-label: "More"
                    menu @part(entry) {
                        box @part(trigger) {
                            aria-label: "Tools"
                            width: 155px
                            height: 28px
                        }
                        box @part(content) {
                            width: 140px
                            flex-direction: "column"
                            aria-label: "Tools"
                            menu_item @part(entry) {
                                aria-label: "Blocked"
                                width: 140px
                                height: 28px
                                disabled: true
                            }
                            menu_item_checkbox @part(entry) {
                                aria-label: "Snap"
                                width: 140px
                                height: 28px
                                on click => emit choose("snap")
                                box @part(indicator) {
                                    width: 12px
                                    height: 12px
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    "#;
    let branch = |id: &str, label: &str, items: UiValue| {
        record(&[("id", id.into()), ("label", label.into()), ("items", items)])
    };
    let items = rows([branch(
        "more",
        "More",
        rows([branch(
            "tools",
            "Tools",
            rows([
                record(&[
                    ("id", "blocked".into()),
                    ("label", "Blocked".into()),
                    ("disabled", true.into()),
                ]),
                record(&[
                    ("id", "snap".into()),
                    ("label", "Snap".into()),
                    ("kind", "checkbox".into()),
                    ("default_checked", false.into()),
                ]),
            ]),
        )]),
    )]);
    for (imports, body) in [(imports, official), ("", minimal)] {
        let near_edge = format!(
            r#"
        box {{
            width: 430px
            padding-start: 235px
            {body}
        }}
        "#
        );
        let mut ui = mount(
            imports,
            &near_edge,
            store([("items", items.clone())]),
            (450.0, 350.0),
        );
        let launcher = labelled(&ui, "Commands");
        assert!(ui.tree.set_focus_in(ui.root(), launcher));
        key(&mut ui, KeyCode::Enter);
        key(&mut ui, KeyCode::Arrow(NavDirection::Right));
        key(&mut ui, KeyCode::Arrow(NavDirection::Right));
        let snap = labelled(&ui, "Snap");
        let blocked = labelled(&ui, "Blocked");
        let mut a11y = A11y::new(&ui);
        assert!(
            ui.tree
                .pseudo_state(blocked)
                .contains(PseudoState::DISABLED)
        );
        assert_eq!(a11y.node(snap).role(), accesskit::Role::MenuItemCheckBox);
        let nested: Vec<_> = ui
            .tree
            .layers()
            .paint_order()
            .filter(|layer| layer.parent_layer.is_some())
            .collect();
        assert_eq!(nested.len(), 2);
        let deepest_anchor = nested.last().unwrap().anchor.unwrap();
        let first_anchor = nested.first().unwrap().anchor.unwrap();
        assert!(
            nested.iter().any(|layer| {
                let anchor = layer.anchor.unwrap();
                let panel = ui.tree.visual_bounds(layer.root).unwrap();
                ui.tree.state_attr(layer.root, "data-side") == Some("left")
                    && panel.x < ui.tree.visual_bounds(anchor).unwrap().x
            }),
            "a submenu should flip at the right edge"
        );
        key(&mut ui, KeyCode::Arrow(NavDirection::Left));
        assert!(!ui.tree.is_available(snap));
        assert_eq!(ui.tree.focused(), Some(deepest_anchor));
        key(&mut ui, KeyCode::Arrow(NavDirection::Right));
        if ui.tree.focused() == Some(blocked) {
            key(&mut ui, KeyCode::Enter);
            assert!(triggers(&mut ui).is_empty());
            key(&mut ui, KeyCode::Arrow(NavDirection::Down));
        }
        assert_eq!(ui.tree.focused(), Some(snap));
        let layer_count = |ui: &FretTester| ui.tree.layers().paint_order().count();
        assert_eq!(layer_count(&ui), 3);
        for (remaining, focus) in [(2, deepest_anchor), (1, first_anchor), (0, launcher)] {
            key(&mut ui, KeyCode::Escape);
            assert_eq!(layer_count(&ui), remaining);
            assert_eq!(ui.tree.focused(), Some(focus));
        }
        assert!(triggers(&mut ui).is_empty());
        key(&mut ui, KeyCode::Enter);
        key(&mut ui, KeyCode::Arrow(NavDirection::Right));
        key(&mut ui, KeyCode::Arrow(NavDirection::Right));
        assert_eq!(layer_count(&ui), 3);
        if ui.tree.focused() == Some(blocked) {
            key(&mut ui, KeyCode::Arrow(NavDirection::Down));
        }
        assert_eq!(ui.tree.focused(), Some(snap));
        key(&mut ui, KeyCode::Space);
        let checkbox = ui.base.control(snap).unwrap();
        assert_eq!(
            ui.base.state(checkbox).unwrap().accepted_value(),
            &UiValue::Bool(true)
        );
        assert_eq!(
            triggers(&mut ui),
            [("choose".into(), Some("snap".into()), SeatId::PRIMARY)]
        );
        assert_eq!(layer_count(&ui), 3);
        key(&mut ui, KeyCode::Enter);
        assert_eq!(
            ui.base.state(checkbox).unwrap().accepted_value(),
            &UiValue::Bool(false)
        );
        assert_eq!(
            triggers(&mut ui),
            [("choose".into(), Some("snap".into()), SeatId::PRIMARY)]
        );
        assert_eq!(layer_count(&ui), 0);
        assert_eq!(ui.tree.focused(), Some(launcher));
        a11y.update(&ui);
        assert_eq!(a11y.node(launcher).label().as_deref(), Some("Commands"));
    }
}

#[test]
fn tall_submenu_scrolls_to_last_enabled_item_and_rejects_unsupported_branches() {
    let imports = r#"
    @fret(1)

    import "@fret-ui/app/components/menu.fret"
    import "@fret-ui/app/themes/light.fret"
    "#;
    let branch = |id: &str, label: &str, items: UiValue| {
        record(&[("id", id.into()), ("label", label.into()), ("items", items)])
    };
    let last = item("last", "Last command");
    let mut leaves = vec![branch(
        "unsupported",
        "Unsupported branch",
        rows([item("hidden", "Hidden command")]),
    )];
    leaves.extend((0..20).map(|index| item(&format!("item-{index}"), &format!("Command {index}"))));
    leaves.push(last);
    let items = rows([branch(
        "more",
        "More",
        rows([branch(
            "tools",
            "Tools",
            rows([branch("deep", "Deep", rows(leaves))]),
        )]),
    )]);
    let mut ui = mount(
        imports,
        r#"Menu(trigger_label: "Commands", items: items) { on select(id) => emit choose(id) }"#,
        store([("items", items)]),
        (700.0, 210.0),
    );
    let launcher = labelled(&ui, "Commands");
    assert!(ui.tree.set_focus_in(ui.root(), launcher));
    key(&mut ui, KeyCode::Enter);
    key(&mut ui, KeyCode::Arrow(NavDirection::Right));
    key(&mut ui, KeyCode::Arrow(NavDirection::Right));
    key(&mut ui, KeyCode::Arrow(NavDirection::Right));
    let panel = ui.tree.layers().paint_order().last().unwrap().root;
    let blocked = labelled(&ui, "Unsupported branch");
    assert!(A11y::new(&ui).node(blocked).is_disabled());
    click(&mut ui, blocked);
    assert!(triggers(&mut ui).is_empty());
    let last = labelled(&ui, "Last command");
    assert!(ui.tree.scroll_limit(panel)[1] > 0.0);
    key(&mut ui, KeyCode::End);
    assert_eq!(ui.tree.focused(), Some(last));
    assert!(ui.tree.scroll_offset(panel)[1] > 0.0);
    let [x, y] = point(&ui, last);
    assert!(ui.tree.visual_bounds(panel).unwrap().contains(x, y));
    key(&mut ui, KeyCode::Enter);
    assert_eq!(
        triggers(&mut ui),
        [("choose".into(), Some("last".into()), SeatId::PRIMARY)]
    );
}

struct EnumTarget {
    value: UiValue,
    locked: bool,
    choices: Vec<fret_data::reflect::SmolStr>,
}

impl UiReflect for EnumTarget {
    fn schema(&self) -> Cow<'static, UiSchema> {
        Cow::Owned(fret_schema!("Material";
            "blend" => "Blend mode", FieldKind::Enum(self.choices.clone());
        ))
    }

    fn get_field(&self, path: &str) -> Option<UiValue> {
        (path == "blend").then(|| self.value.clone())
    }

    fn set_field(&mut self, path: &str, value: UiValue) -> bool {
        if path != "blend" {
            return false;
        }
        self.value = value;
        true
    }

    fn read_only_reason(&self, _: &str) -> Option<fret_data::reflect::SmolStr> {
        self.locked.then(|| "Locked by the material".into())
    }
}

struct EnumTargets([EnumTarget; 2]);

impl EnumTargets {
    fn blend_modes(choices: Vec<fret_data::reflect::SmolStr>) -> Self {
        Self(["Opaque", "Additive"].map(|value| EnumTarget {
            value: value.into(),
            locked: false,
            choices: choices.clone(),
        }))
    }
}

impl InspectorTargets for EnumTargets {
    fn resolve(&self, target: TargetRef) -> Option<&dyn UiReflect> {
        Some(self.0.get(usize::try_from(target.target.0).ok()?)?)
    }

    fn resolve_mut(&mut self, target: TargetRef) -> Option<&mut dyn UiReflect> {
        Some(self.0.get_mut(usize::try_from(target.target.0).ok()?)?)
    }
}

struct RejectBlendEdit;

impl TransactionSink<DocumentEdit> for RejectBlendEdit {
    type Receipt = EditReceipt;
    type Rejection = WriteRejection;

    fn apply(&mut self, edit: DocumentEdit) -> Result<EditReceipt, WriteRejection> {
        assert_eq!(edit.path.as_str(), "blend");
        Err(WriteRejection {
            code: "host-veto".into(),
            message: "The material is in use".into(),
        })
    }
}

#[test]
fn official_inspector_enum_paints_selection_separately_from_navigation_and_host_writeback() {
    let mut ui = mount(
        r#"
        import "@fret-ui/studio/components/workbench_inspector.fret"
        import "@fret-ui/studio/themes/dark.fret"
        action edit(InspectorEditRequest)
        "#,
        r#"PropertyInspector(model: { document: 1u64, targets: [0u64] }, edit_request: edit) {
            root { width: 370px; height: 390px; flex-shrink: 0 }
        }"#,
        DataStore::new(),
        (390.0, 480.0),
    );
    let mut targets = EnumTargets::blend_modes(vec!["Opaque".into(), "Additive".into()]);
    let mut controller = InspectorController::default();
    let root = node(&ui, "property-inspector");
    let mut parts = ui
        .with_mount(|tree, store, _, mount| {
            let mut parts = ModelInspectorParts::attach(tree, store, mount, root).unwrap();
            parts
                .publish(&mut controller, &targets, tree, store, mount)
                .unwrap();
            parts
        })
        .unwrap();
    pump(&mut ui);
    let trigger = labelled(&ui, "Blend mode");
    assert!(ui.tree.set_focus_in(ui.root(), trigger));
    key(&mut ui, KeyCode::Enter);
    let panel = ui.tree.layers().paint_order().next().unwrap().root;
    let [opaque, additive] = ["Opaque", "Additive"].map(|label| labelled(&ui, label));
    let assert_selection = |ui: &FretTester, selected, active| {
        let access = A11y::new(ui);
        assert_eq!(ui.tree.focused(), Some(trigger));
        assert_eq!(
            access.node(trigger).data().active_descendant(),
            Some(access.node(active).locate().0)
        );
        for option in [opaque, additive] {
            assert_eq!(
                access.node(option).data().is_selected(),
                Some(option == selected)
            );
            assert_eq!(
                ui.tree.state_attr(option, "data-active"),
                (option == active).then_some("true")
            );
            let inset = ui
                .tree
                .style(option)
                .unwrap()
                .decoration
                .is_some_and(|paint| {
                    paint
                        .shadows
                        .iter()
                        .any(|mark| mark.inset && mark.spread == 2.0 && mark.color.a > 0.0)
                });
            assert_eq!(inset, option == selected);
        }
    };
    assert_selection(&ui, opaque, opaque);
    let opaque_active = ui.tree.style(opaque).unwrap().background;
    key(&mut ui, KeyCode::Arrow(NavDirection::Down));
    assert_selection(&ui, opaque, additive);
    assert_eq!(ui.tree.style(additive).unwrap().background, opaque_active);
    assert_ne!(ui.tree.style(opaque).unwrap().background, opaque_active);
    assert!(ui.take_output().actions.is_empty());
    cpu_preview::write(&ui, "studio-inspector-enum-selection-and-active");

    let request = |ui: &mut FretTester| {
        let stroke = KeyStroke::logical(KeyCode::Enter, Default::default());
        assert!(
            ui.dispatch_raw(InputEvent::KeyDown {
                stroke: stroke.clone(),
                repeat: false
            })
            .consumed
        );
        ui.dispatch_raw(InputEvent::KeyUp { stroke });
        let [request]: [_; 1] = ui
            .with_mount(|tree, store, _, mount| store.publish_frame(tree, [mount]).unwrap().actions)
            .unwrap()
            .try_into()
            .unwrap();
        assert!(matches!(&request.action, UiAction::Trigger {
            action, payload: Some(UiValue::Object(fields)), seat: SeatId::PRIMARY, ..
        } if ui.store.action_interner().resolve(*action) == Some("edit")
            && fields["value"].as_str() == Some("Additive")));
        request
    };
    let vetoed = request(&mut ui);
    let result = ui
        .with_mount(|tree, store, _, mount| {
            parts.handle_action(
                &mut controller,
                tree,
                store,
                mount,
                &vetoed,
                &mut RejectBlendEdit,
            )
        })
        .unwrap();
    let InspectorAction::Rejected(issue) = result else {
        panic!("expected a veto, got {result:?}")
    };
    assert_eq!(issue.code.as_str(), "host-veto");
    assert!(ui.acknowledge_base_write(&vetoed.action, WriteOutcome::Rejected(issue)));
    ui.with_mount(|tree, store, _, mount| {
        parts.publish(&mut controller, &targets, tree, store, mount)
    })
    .unwrap()
    .unwrap();
    pump(&mut ui);
    assert_eq!(targets.0[0].value.as_str(), Some("Opaque"));
    assert_selection(&ui, opaque, additive);

    let retry = request(&mut ui);
    let result = ui
        .with_mount(|tree, store, _, mount| {
            parts.handle_action(
                &mut controller,
                tree,
                store,
                mount,
                &retry,
                &mut ReflectedSink(&mut targets),
            )
        })
        .unwrap();
    assert!(matches!(result, InspectorAction::Applied(_)), "{result:?}");
    assert_eq!(targets.0[0].value.as_str(), Some("Additive"));
    ui.with_mount(|tree, store, _, mount| {
        parts.publish(&mut controller, &targets, tree, store, mount)
    })
    .unwrap()
    .unwrap();
    let revision = ui.store.value_revision();
    assert!(ui.acknowledge_base_write(
        &retry.action,
        WriteOutcome::Accepted {
            canonical: "Additive".into(),
            revision
        }
    ));
    ui.pump_until_settled().unwrap();
    assert!(!ui.tree.layers().contains(panel));
    assert_eq!(ui.tree.focused(), Some(trigger));
    key(&mut ui, KeyCode::Enter);
    assert_selection(&ui, additive, additive);
    key(&mut ui, KeyCode::Arrow(NavDirection::Up));
    assert_selection(&ui, additive, opaque);
    assert!(ui.take_output().actions.is_empty());
}

#[test]
fn inspector_enum_projects_mixed_values_and_rejects_invalid_or_stale_keys() {
    let minimal_inspector = r##"
    @fret(1)

    template MinimalInspector {
        state query: String = ""
        state rows: Value = null
        reflection_inspector &property_inspector {
            key: "property-inspector"
            flex-direction: "column"
            text_input &filter @part(filter) {
                value <=> query
                aria-label: "Filter"
                height: 30px
            }
            box @part(sections) {
                flex-direction: "column"
                for row in (rows) key (row.id) {
                    if (row.kind == "enum") @key("field") {
                        col &property {
                          key: "property"
                          select &select {
                            key: "select"
                            value <=> row.value
                            button &select_trigger @part(trigger) {
                                key: "select_trigger"
                                width: 140px
                                height: 32px
                                aria-label: row.label
                                disabled: row.read_only
                                described-by: "#reason"
                                text &select_placeholder {
                                    key: "select_placeholder"
                                    value: row.value ?? "Mixed"
                                }
                            }
                            box @part(content) {
                                width: 140px
                                flex-direction: "column"
                                for option in (row.options) key (option.self) {
                                    box @part(option) {
                                        item-key: option
                                        aria-label: option
                                        height: 26px
                                    }
                                }
                            }
                        }
                          text &reason {
                              key: "reason"
                              value: row.read_only_reason
                          }
                        }
                    }
                }
            }
        }
    }
    "##;
    let mut ui = mount(
        minimal_inspector,
        "MinimalInspector()",
        DataStore::new(),
        (390.0, 480.0),
    );
    let mut controller = InspectorController::default();
    let mut targets = EnumTargets::blend_modes(vec!["Opaque".into(), "Additive".into()]);
    controller.set_selection(DocumentId(1), [TargetId(0), TargetId(1)]);
    controller.refresh(&targets);
    let inspector = node(&ui, "property-inspector");
    let mut parts = ui
        .with_mount(|tree, store, _, mount| InspectorParts::attach(tree, store, mount, inspector))
        .unwrap()
        .unwrap();
    ui.with_mount(|tree, store, _, mount| {
        assert!(store.register_transactional_row_source(mount, parts.rows));
        parts.publish(&mut controller, tree, store, mount)
    })
    .unwrap()
    .unwrap();
    pump(&mut ui);
    let select = node(&ui, "select");
    let trigger = node(&ui, "select_trigger");
    let write_path = ui
        .mounted()
        .unwrap()
        .write_binding(select, "value")
        .unwrap()
        .path;
    assert_eq!(ui.store.get(write_path), Some(&UiValue::Null));
    assert_eq!(
        ui.tree.kind(node(&ui, "select_placeholder")),
        Some(&fret_core::NodeKind::Text("Mixed".into()))
    );
    let row = ui.tree.visual_bounds(node(&ui, "property")).unwrap();
    let trigger_bounds = ui.tree.visual_bounds(trigger).unwrap();
    assert!(trigger_bounds.y >= row.y);
    assert!(trigger_bounds.y + trigger_bounds.height <= row.y + row.height);
    let mut a11y = A11y::new(&ui);
    assert!(!a11y.node(trigger).is_disabled());
    let write = |value: &str, ui: &FretTester| UiAction::SetPath {
        source: trigger,
        path: write_path,
        mode: EditMode::Absolute(value.into()),
        phase: EditPhase::Commit,
        source_kind: ChangeSource::Keyboard,
        reason: ChangeReason::StepKey,
        seat: SeatId::PRIMARY,
        surface: ui.tree.surface_origin(ui.root()),
        tx: TransactionId::allocate(),
        channel: None,
    };
    let invalid = write("Unknown", &ui);
    assert!(ui.tree.set_focus_in(ui.root(), trigger));
    key(&mut ui, KeyCode::Enter);
    let opaque = labelled(&ui, "Opaque");
    assert_eq!(
        ui.tree.semantic_node(trigger).unwrap().active_descendant,
        Some(opaque)
    );
    assert!(ui.tree.layers().paint_order().next().is_some());
    key(&mut ui, KeyCode::Enter);
    let actions = ui.take_output().actions;
    let valid = actions.iter().find(|action| matches!(action,
        UiAction::SetPath { path, mode: EditMode::Absolute(value), phase: EditPhase::Commit, .. }
            if *path == write_path && value.as_str() == Some("Opaque")
    )).unwrap_or_else(|| panic!("expected committed row write {write_path:?}, received {actions:?}"));
    for (action, accepted) in [(&invalid, false), (valid, true)] {
        let result = ui
            .with_mount(|tree, store, _, mount| {
                parts.handle_action(
                    &mut controller,
                    tree,
                    store,
                    mount,
                    action,
                    &mut ReflectedSink(&mut targets),
                )
            })
            .unwrap();
        assert_eq!(
            matches!(result, InspectorAction::Applied(_)),
            accepted,
            "{result:?}"
        );
        if !accepted {
            assert!(matches!(result, InspectorAction::Rejected(_)));
            ui.with_mount(|tree, store, _, mount| {
                parts.publish(&mut controller, tree, store, mount)
            })
            .unwrap()
            .unwrap();
            pump(&mut ui);
            let rows = ui.store.get(parts.rows).unwrap().as_list().unwrap();
            let row = rows
                .iter()
                .filter_map(UiValue::as_object)
                .find(|row| row.get("kind").and_then(UiValue::as_str) == Some("enum"))
                .unwrap();
            assert_eq!(row.get("value"), Some(&UiValue::Null));
            for field in ["error", "error_code"] {
                assert!(
                    row.get(field)
                        .and_then(UiValue::as_str)
                        .is_some_and(|value| !value.is_empty())
                );
            }
        }
    }
    assert_eq!(targets.0[1].value.as_str(), Some("Opaque"));
    let stale = write("Additive", &ui);
    controller.set_selection(DocumentId(1), [TargetId(1)]);
    controller.refresh(&targets);
    let result = ui
        .with_mount(|tree, store, _, mount| {
            parts.handle_action(
                &mut controller,
                tree,
                store,
                mount,
                &stale,
                &mut ReflectedSink(&mut targets),
            )
        })
        .unwrap();
    assert_eq!(result, InspectorAction::Handled);
    assert_eq!(targets.0[1].value.as_str(), Some("Opaque"));
    targets.0[1].locked = true;
    controller.refresh(&targets);
    ui.with_mount(|tree, store, _, mount| parts.publish(&mut controller, tree, store, mount))
        .unwrap()
        .unwrap();
    pump(&mut ui);
    let trigger = node(&ui, "select_trigger");
    a11y.update(&ui);
    assert!(a11y.node(trigger).is_disabled());
    let reason = ui
        .tree
        .semantic_node(trigger)
        .unwrap()
        .described_by
        .unwrap();
    assert_eq!(
        a11y.node(trigger).data().described_by(),
        &[a11y.node(reason).locate().0]
    );
    assert_eq!(
        ui.tree.semantic_node(reason).unwrap().label.as_deref(),
        Some("Locked by the material")
    );
    click(&mut ui, trigger);
    assert!(ui.tree.layers().paint_order().next().is_none());
}

#[test]
fn official_inspector_enum_popup_keeps_the_tail_option_visible_and_clickable() {
    let mut ui = mount(
        r#"
        import "@fret-ui/studio/components/workbench_inspector.fret"
        import "@fret-ui/studio/themes/dark.fret"
        action edit(InspectorEditRequest)
        "#,
        r#"PropertyInspector(model: { document: 1u64, targets: [0u64, 1u64] }, edit_request: edit) {
            root { width: 370px; height: 390px; flex-shrink: 0 }
        }"#,
        DataStore::new(),
        (390.0, 480.0),
    );
    let mut choices = vec!["Opaque".into(), "Additive".into()];
    choices.extend((1..=24).map(|index| format!("Blend mode {index:02}").into()));
    let targets = EnumTargets::blend_modes(choices);
    let root = node(&ui, "property-inspector");
    let mut controller = InspectorController::default();
    ui.with_mount(|tree, store, _, mount| {
        ModelInspectorParts::attach(tree, store, mount, root)
            .unwrap()
            .publish(&mut controller, &targets, tree, store, mount)
            .unwrap();
    })
    .unwrap();
    pump(&mut ui);
    let field = node(&ui, "property");
    let mut texts = Vec::new();
    let mut pending = vec![field];
    while let Some(node) = pending.pop() {
        pending.extend_from_slice(ui.tree.children(node));
        if let Some(fret_core::NodeKind::Text(text)) = ui.tree.kind(node) {
            texts.push(text.as_str());
        }
    }
    assert!(texts.contains(&"Blend mode"));
    assert!(texts.contains(&"Mixed"));
    assert!(ui.tree.find_by_key(field, "input").is_none());

    let finder = Finder::Role(SemanticsRole::ComboBox).and(Finder::Label("Blend mode"));
    let [trigger] = finder.find(&ui.snapshot()).try_into().unwrap();
    ui.click(&finder, true).unwrap();
    pump(&mut ui);
    let panel = ui
        .tree
        .layers()
        .paint_order()
        .next()
        .unwrap_or_else(|| panic!("enum did not open for {:?}", ui.tree.semantic_node(trigger)))
        .root;
    let last_label = "Blend mode 24";
    let last = labelled(&ui, last_label);
    let [x, y] = point(&ui, last);
    let bounds = ui.tree.visual_bounds(panel).unwrap();
    assert!(bounds.height <= 220.0);
    assert!(!bounds.contains(x, y));
    let limit = ui.tree.scroll_limit(panel)[1];
    assert!(limit > 0.0);

    key(&mut ui, KeyCode::End);
    assert_eq!(
        ui.tree.semantic_node(trigger).unwrap().active_descendant,
        Some(last)
    );
    assert!(ui.tree.scroll_offset(panel)[1] > 0.0);
    let [x, y] = point(&ui, last);
    assert!(ui.tree.visual_bounds(panel).unwrap().contains(x, y));
    cpu_preview::write(&ui, "studio-property-inspector-enum-end");

    key(&mut ui, KeyCode::Home);
    let [x, y] = point(&ui, last);
    assert!(!ui.tree.visual_bounds(panel).unwrap().contains(x, y));
    assert!(
        ui.dispatch(InputEvent::Wheel {
            id: PointerId::Mouse,
            point: point(&ui, panel),
            delta: [0.0, limit + 1.0],
            modifiers: Default::default(),
        })
        .consumed
    );
    pump(&mut ui);
    assert_eq!(ui.tree.scroll_offset(panel)[1], limit);
    let [x, y] = point(&ui, last);
    assert!(ui.tree.visual_bounds(panel).unwrap().contains(x, y));
    let last_option = Finder::Role(SemanticsRole::Option).and(Finder::Label(last_label));
    ui.click(&last_option, true).unwrap();
    pump(&mut ui);
    let edits = triggers(&mut ui);
    let [(name, Some(payload), SeatId::PRIMARY)] = edits.as_slice() else {
        panic!("expected one inspector edit, got {edits:?}");
    };
    assert_eq!(name, "edit");
    assert_eq!(
        payload.as_object().unwrap()["value"].as_str(),
        Some(last_label)
    );
}

#[test]
fn property_inspector_emits_color_updates_and_reverts_model_overrides() {
    let mut ui = FretTester::mount(
        load_with_cues(inspector_color::SCENE, None),
        "Scene",
        (540.0, 620.0),
        &tags(ModelInspectorParts::TAG_SPEC),
    )
    .unwrap();
    let mut targets = inspector_color::TintTargets::new();
    let mut controller = InspectorController::default();
    let mut parts = inspector_color::publish(&mut ui, &mut controller, &targets);
    pump(&mut ui);
    let swatch = labelled(&ui, "Choose color for mixed selection");
    let row = std::iter::successors(Some(swatch), |&node| ui.tree.parent(node))
        .find(|&node| ui.tree.key(node) == Some("property"))
        .unwrap();
    assert!(ui.tree.find_by_key(row, "mixed").is_some());
    assert!(ui.tree.find_by_key(row, "inspector-text").is_none());
    let [rim] = Finder::Label("Rim")
        .and(Finder::Role(SemanticsRole::Button))
        .find(&ui.snapshot())
        .try_into()
        .unwrap();
    assert_eq!(ui.tree.key(rim), Some("tint-swatch"));
    let reset = ui.tree.find_by_key(row, "reset").unwrap();

    ui.click(&Finder::Label("Choose color for mixed selection"), true)
        .unwrap();
    let opened = triggers(&mut ui);
    assert!(
        matches!(opened.as_slice(), [(name, Some(row_key), SeatId::PRIMARY)]
        if name == "editor.inspector_color_show" && row_key.as_str().is_some()),
        "expected the picker open request, got {opened:?}"
    );
    let picker_root = ui.tree.find_by_key(row, "color-picker-panel").unwrap();
    let mut picker = ui
        .with_mount(|tree, store, _, mount| {
            let mut picker = ColorPickerController::attach(
                tree,
                store,
                mount,
                picker_root,
                ColorPicker::new(inspector_color::INHERITED).unwrap(),
            )
            .unwrap();
            picker.open(tree, store).unwrap();
            assert!(mount.set_local(
                store,
                mount.instance(picker_root).unwrap(),
                "popup_open",
                true.into()
            ));
            picker
        })
        .unwrap();
    pump(&mut ui);
    let plane = ui.tree.find_by_key(picker_root, "color-picker-sv").unwrap();
    let surface = ui.root();
    let plane_point = point(&ui, plane);
    for phase in [
        PointerPhase::Down(PointerButton::Primary),
        PointerPhase::Up(PointerButton::Primary),
    ] {
        let event = phase.at(PointerId::Mouse, plane_point);
        let mut response = ui.dispatch(event.clone());
        picker
            .handle_input(&mut ui.tree, &mut ui.store, surface, &event, &mut response)
            .unwrap();
    }
    pump(&mut ui);
    let chosen = picker.picker().linear();
    assert_ne!(chosen, inspector_color::INHERITED);
    assert!(
        picker
            .drain_events()
            .any(|event| matches!(event, ColorPickerEvent::Edit(edit)
        if edit.phase == EditPhase::Commit && edit.after == chosen))
    );

    let apply = ui.tree.find_by_key(picker_root, "apply-color").unwrap();
    assert_eq!(ui.tree.hit_test(surface, point(&ui, apply)), Some(apply));
    click(&mut ui, apply);
    let edits = triggers(&mut ui);
    let [(name, Some(payload), SeatId::PRIMARY)] = edits.as_slice() else {
        panic!("expected one typed color edit, got {edits:?}");
    };
    assert_eq!(name, "edit_color");
    let payload = payload.as_object().unwrap();
    let path = payload["path"].as_str().unwrap();
    assert_eq!(path, "tint");
    assert_eq!(payload["value"].as_color(), Some(chosen));
    controller
        .write_field(
            path,
            None,
            payload["value"].clone(),
            &mut ReflectedSink(&mut targets),
        )
        .unwrap();
    assert!(
        targets
            .0
            .iter()
            .all(|tint| tint.override_color == Some(chosen))
    );

    picker.close(&mut ui.tree, &mut ui.store).unwrap();
    ui.with_mount(|tree, store, _, mount| {
        assert!(mount.set_local(
            store,
            mount.instance(picker_root).unwrap(),
            "popup_open",
            false.into()
        ));
        parts
            .publish(&mut controller, &targets, tree, store, mount)
            .unwrap();
    })
    .unwrap();
    pump(&mut ui);
    assert_eq!(ui.tree.occupant_id(reset).unwrap().node, reset);
    assert!(ui.tree.set_focus_in(surface, reset));
    key(&mut ui, KeyCode::Enter);
    let [(name, Some(path), SeatId::PRIMARY)] = &triggers(&mut ui)[..] else {
        panic!("expected a reset request");
    };
    assert_eq!(name, "reset_override");
    assert_eq!(path.as_str(), Some("tint"));
    controller
        .revert_override(path.as_str().unwrap(), &mut ReflectedSink(&mut targets))
        .unwrap();
    assert!(targets.0.iter().all(|tint| tint.override_color.is_none()));
    ui.with_mount(|tree, store, _, mount| {
        parts.publish(&mut controller, &targets, tree, store, mount)
    })
    .unwrap()
    .unwrap();
    pump(&mut ui);
    assert!(ui.tree.find_by_key(row, "reset").is_none());
    let [tint] = Finder::Label("Tint")
        .and(Finder::Role(SemanticsRole::Button))
        .find(&ui.snapshot())
        .try_into()
        .unwrap();
    assert_eq!(ui.tree.key(tint), Some("tint-swatch"));
}

#[test]
fn open_workbench_color_picker_locks_all_editors_when_props_change() {
    use fret_core::behaviors::Interaction;

    let mut ui = mount(
        r#"import "@fret-ui/studio/components/workbench_color_picker.fret"
        import "@fret-ui/studio/themes/dark.fret"
        extern readonly locked: Bool
        extern readonly disabled: Bool"#,
        r#"WorkbenchColorPicker(color: #6dc9e0, label: "Tint", material: null, read_only: locked, disabled: disabled)"#,
        store([("locked", false.into()), ("disabled", false.into())]),
        (540.0, 620.0),
    );
    let root = node(&ui, "color-picker-panel");
    let mut picker = ui
        .with_mount(|tree, store, _, mount| {
            let mut picker = ColorPickerController::attach(
                tree,
                store,
                mount,
                root,
                ColorPicker::new(Color::from_srgb8(109, 201, 224, 255)).unwrap(),
            )
            .unwrap();
            picker.open(tree, store).unwrap();
            assert!(mount.set_local(
                store,
                mount.instance(root).unwrap(),
                "popup_open",
                true.into()
            ));
            picker
        })
        .unwrap();
    pump(&mut ui);
    let parts = [
        "plane",
        "hue-track",
        "alpha-track",
        "exposure-track",
        "red-number",
        "green-number",
        "blue-number",
        "alpha-number",
        "exposure-number",
        "hex",
    ]
    .map(|part| {
        let mount = ui.mounted().unwrap();
        mount
            .live_nodes()
            .find(|&node| mount.part(node) == Some(part))
            .unwrap()
    });
    let surface = ui.root();
    let drive = |ui: &mut FretTester, picker: &mut ColorPickerController, event: InputEvent| {
        let mut response = ui.dispatch(event.clone());
        picker
            .handle_input(&mut ui.tree, &mut ui.store, surface, &event, &mut response)
            .unwrap();
    };
    let initial = picker.picker().linear();
    let plane = point(&ui, parts[0]);
    drive(
        &mut ui,
        &mut picker,
        PointerPhase::Down(PointerButton::Primary).at(PointerId::Mouse, plane),
    );
    assert!(ui.tree.pointer_capture(PointerId::Mouse).is_some());
    for path in ["locked", "disabled"] {
        let path = ui.store.path(path);
        assert!(ui.store.set(path, true.into()));
        pump(&mut ui);
        assert!(ui.tree.layers().contains(root));
        drive(
            &mut ui,
            &mut picker,
            PointerPhase::Up(PointerButton::Primary).at(PointerId::Mouse, plane),
        );
        assert!(ui.tree.pointer_capture(PointerId::Mouse).is_none());
        assert_eq!(picker.picker().linear(), initial);
        assert!(!picker.drain_events().any(
            |event| matches!(event, ColorPickerEvent::Edit(edit) if edit.phase == EditPhase::Commit)
        ));
        for part in parts {
            assert!(!ui.tree.can_interact_in(surface, part, Interaction::Edit));
        }
        for part in &parts[..4] {
            let point = point(&ui, *part);
            for phase in [
                PointerPhase::Down(PointerButton::Primary),
                PointerPhase::Up(PointerButton::Primary),
            ] {
                drive(&mut ui, &mut picker, phase.at(PointerId::Mouse, point));
            }
        }
        assert_eq!(picker.picker().linear(), initial);
        assert!(picker.drain_events().next().is_none());
        assert!(ui.tree.can_interact_in(
            surface,
            node(&ui, "color-picker-close"),
            Interaction::Activate
        ));
        assert!(ui.store.set(path, false.into()));
        pump(&mut ui);
        for part in &parts[..9] {
            assert!(ui.tree.can_interact_in(surface, *part, Interaction::Edit));
        }
    }
}

#[test]
fn builtin_provider_loads_hud_index_directly() {
    let mut builtin = BuiltinAssetProvider::new();
    let uri = builtin
        .package_roots()
        .resolve("@fret-ui/hud/index.fret")
        .unwrap();
    let blueprint = match load_blueprint(&mut builtin, &uri).unwrap() {
        LoadOutcome::Ready(blueprint) => blueprint,
        LoadOutcome::Pending { uris, .. } => panic!("unexpected pending HUD assets: {uris:?}"),
    };
    let manifest = blueprint
        .extract_manifest_with_tags(&tags(ModelInspectorParts::TAG_SPEC))
        .unwrap();
    let exported: Vec<&str> = manifest
        .templates
        .iter()
        .map(|entry| entry.name.as_str())
        .collect();
    for expected in ["Hotbar", "RadialWheel", "DialogBox", "QuestTracker"] {
        assert!(
            exported.contains(&expected),
            "missing built-in HUD template {expected}; got {exported:?}"
        );
    }
}

#[test]
fn mounted_hdr_picker_routes_per_target_channels_and_retires_stale_gestures() {
    use fret_inspector::{DocumentEdit, EditHistory};

    let originals = [
        Color::from_linear(2.0, 0.5, 0.25, 0.4),
        Color::from_linear(3.0, 0.25, 0.5, 0.6),
    ];
    let mut targets = inspector_color::TintTargets::new();
    for (target, color) in targets.0.iter_mut().zip(originals) {
        target.override_color = Some(color);
    }
    let mut inspector = InspectorController::default();
    inspector.set_selection(DocumentId(1), [TargetId(0), TargetId(1)]);
    inspector.refresh(&targets);
    let mut ui = mount(
        r#"import "@fret-ui/studio/components/workbench_color_picker.fret"
        import "@fret-ui/studio/themes/dark.fret""#,
        r#"WorkbenchColorPicker(color: #6dc9e0, label: "Tint", material: null, mixed: true)"#,
        DataStore::new(),
        (540.0, 620.0),
    );
    let surface = ui.root();
    let root = node(&ui, "color-picker-panel");
    let mut picker = ui
        .with_mount(|tree, store, _, mount| {
            let mut picker = ColorPickerController::attach(
                tree,
                store,
                mount,
                root,
                ColorPicker::new(originals[0]).unwrap(),
            )
            .unwrap();
            picker.open(tree, store).unwrap();
            assert!(mount.set_local(
                store,
                mount.instance(root).unwrap(),
                "popup_open",
                true.into()
            ));
            picker
        })
        .unwrap();
    pump(&mut ui);
    let target = inspector
        .capture_color_target("tint", &ui.tree, ui.mounted().unwrap(), root)
        .unwrap();
    let mut history = EditHistory::<DocumentEdit>::default();
    let track = |ui: &FretTester, part| {
        let mount = ui.mounted().unwrap();
        mount
            .live_nodes()
            .find(|&node| mount.part(node) == Some(part))
            .unwrap()
    };
    let drive =
        |ui: &mut FretTester, picker: &mut ColorPickerController, phase: PointerPhase, point| {
            let event = phase.at(PointerId::Mouse, point);
            let mut response = ui.dispatch(event.clone());
            picker
                .handle_input(&mut ui.tree, &mut ui.store, surface, &event, &mut response)
                .unwrap();
        };
    let down = PointerPhase::Down(PointerButton::Primary);
    let up = PointerPhase::Up(PointerButton::Primary);
    let mut expected = originals;
    for (index, part) in ["exposure-track", "alpha-track"].into_iter().enumerate() {
        let rect = ui.tree.visual_bounds(track(&ui, part)).unwrap();
        let point = [rect.x + rect.width * 0.35, rect.y + rect.height * 0.5];
        for phase in [down, up] {
            drive(&mut ui, &mut picker, phase, point);
        }
        let mut commits = 0;
        for event in picker.drain_events() {
            let ColorPickerEvent::Edit(edit) = event else {
                continue;
            };
            let result = inspector
                .route_color_edit(
                    &target,
                    &ui.tree,
                    ui.mounted().unwrap(),
                    edit,
                    &mut history.recording(&mut ReflectedSink(&mut targets)),
                )
                .unwrap();
            assert_eq!(result.is_some(), edit.phase == EditPhase::Commit);
            if edit.phase == EditPhase::Commit {
                commits += 1;
                for color in &mut expected {
                    match edit.kind {
                        ColorEditKind::Exposure {
                            stops,
                            session: true,
                        } if index == 0 => {
                            let scale = stops.exp2() as f32;
                            *color = Color::from_linear(
                                color.r * scale,
                                color.g * scale,
                                color.b * scale,
                                color.a,
                            );
                        }
                        ColorEditKind::Alpha { session: true } if index == 1 => {
                            color.a = edit.after.a
                        }
                        kind => panic!("unexpected edit on {part}: {kind:?}"),
                    }
                }
            }
        }
        assert_eq!(commits, 1);
        assert_eq!(
            targets
                .0
                .each_ref()
                .map(|target| target.override_color.unwrap()),
            expected
        );
        assert_eq!(history.undo_len(), index + 1);
        inspector.refresh(&targets);
        pump(&mut ui);
    }

    let hex_tab = track(&ui, "hex-tab");
    click(&mut ui, hex_tab);
    let mut opened_hex = false;
    for action in ui.take_output().actions {
        opened_hex |= ui
            .with_mount(|tree, store, _, mount| {
                picker.handle_action(tree, store, mount, &action).unwrap()
            })
            .unwrap();
    }
    assert!(opened_hex);
    pump(&mut ui);
    let hex = track(&ui, "hex");
    assert!(ui.tree.set_focus_in(surface, hex));
    let preview = picker.picker().hex_preview();
    let before_hex = picker.picker().linear();
    for (draft, invalid) in [("#12", true), ("#12345Z", true), (preview.as_str(), false)] {
        let length = ui
            .tree
            .text_edit(hex)
            .unwrap()
            .draft()
            .encode_utf16()
            .count();
        assert!(ui.tree.set_text_selection_utf16(hex, [0, length]));
        assert!(ui.dispatch(InputEvent::TextCommit(draft.into())).consumed);
        assert_eq!(ui.tree.text_edit(hex).unwrap().draft(), draft);
        assert_eq!(picker.picker().linear(), before_hex);
        ui.dispatch_raw(InputEvent::KeyDown {
            stroke: KeyStroke::logical(KeyCode::Enter, Default::default()),
            repeat: false,
        });
        picker.capture_text_commits(&ui.tree, &ui.store);
        pump(&mut ui);
        assert!(
            ui.with_mount(|tree, store, _, mount| picker.settle_text_commits(tree, store, mount))
                .unwrap()
                .unwrap()
        );
        pump(&mut ui);
        assert_eq!(ui.tree.focused(), Some(hex));
        let access = A11y::new(&ui);
        let field = access.node(hex);
        assert_eq!(field.data().error_message().is_some(), invalid);
        assert_eq!(picker.picker().linear(), before_hex);
        assert!(picker.drain_events().next().is_none());
    }
    assert_eq!(history.undo_len(), 2);

    let alpha = track(&ui, "alpha-track");
    let alpha_point = point(&ui, alpha);
    drive(&mut ui, &mut picker, down, alpha_point);
    assert_eq!(
        ui.tree.pointer_capture(PointerId::Mouse).unwrap().target,
        alpha
    );
    inspector.set_selection(DocumentId(1), [TargetId(1)]);
    inspector.refresh(&targets);
    picker
        .replace_color(&mut ui.tree, &mut ui.store, expected[1])
        .unwrap();
    drive(&mut ui, &mut picker, up, alpha_point);
    assert!(ui.tree.pointer_capture(PointerId::Mouse).is_none());
    assert!(!inspector.color_target_is_current(&target, &ui.tree, ui.mounted().unwrap()));
    for event in picker.drain_events() {
        if let ColorPickerEvent::Edit(edit) = event {
            assert_ne!(edit.phase, EditPhase::Commit);
            assert!(
                inspector
                    .route_color_edit(
                        &target,
                        &ui.tree,
                        ui.mounted().unwrap(),
                        edit,
                        &mut history.recording(&mut ReflectedSink(&mut targets)),
                    )
                    .unwrap()
                    .is_none()
            );
        }
    }
    assert_eq!(history.undo_len(), 2);
    assert_eq!(
        targets
            .0
            .each_ref()
            .map(|target| target.override_color.unwrap()),
        expected
    );
}
