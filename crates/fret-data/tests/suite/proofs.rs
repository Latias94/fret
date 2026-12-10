use std::sync::Arc;

use fret_core::{
    ChangeSource, CommitPolicy, EditMode, EditPhase, EventKind, NodeId, NodeKind, PseudoState,
    SeatId, UiTree,
    input::{CueTrigger, HapticKind, ValueEdit},
    layout::{Length, ViewportMetrics},
};
use fret_data::{
    DataStore, InstanceId, SourceStore, SurfaceEnvironment, UiAction, UiBlueprint, UiValue,
    ValueKey, ValueKind,
    asset::{AssetBytes, AssetLoader, AssetUri, LoadOutcome, MemoryAssetProvider, PackageRoots},
    parse_blueprint,
    patch::{
        CompiledModule, CustomPropSpec, CustomTagSpec, EnvironmentScope, MountOptions,
        MountedBlueprint, VirtualAdapterSnapshot, VirtualRowSize, patch_blueprint,
    },
    schema::{
        AdapterDescriptor, AdapterTopology, ControlPortSpec, PartSpec, PortDomainSpec, PortKind,
        PortPhase, PropSpec, PropType, PropertyCoercion, PropertyCoercionSpec, TagDescriptor,
        VirtualSourcePolicy,
    },
};
use fret_render::Color;

const APP: &str = "@fret-ui/app";
const STUDIO: &str = "@fret-ui/studio";
const BUTTON: &str = "@fret-ui/app/components/button.fret";
const CONFIRM: &str = "@fret-ui/app/components/confirm_dialog.fret";
const TOOLTIP: &str = "@fret-ui/app/components/tooltip.fret";
const PALETTE: &str = "@fret-ui/app/components/command_palette.fret";
const TABLE: &str = "@fret-ui/app/components/data_table.fret";
const INSPECTOR: &str = "@fret-ui/studio/components/workbench_inspector.fret";
const INSPECTOR_PREVIEW: &str = "@fret-ui/studio/components/workbench_preview.fret";
const DOCK: &str = "@fret-ui/studio/components/dock_tab_bar.fret";
const COEXISTENCE: &str = "catalog/stories/coexistence.fret";
const HUD: &str = "examples/phantom_hud.fret";

const OPEN_PORT: ControlPortSpec = ControlPortSpec {
    phase: PortPhase::Presence,
    name: "open",
    default_prop: Some("default-open"),
    request_action: Some("open_change"),
    kind: PortKind::Bool,
};
const NUMBER_PORT: ControlPortSpec = ControlPortSpec::value(PortKind::Number);
const TAB_PORT: ControlPortSpec = ControlPortSpec::value(PortKind::Value);
const PRESS_EVENT: ControlPortSpec = ControlPortSpec {
    name: "press",
    kind: PortKind::Action,
    phase: PortPhase::Value,
    default_prop: None,
    request_action: None,
};
const OVERLAY_PROPERTIES: &[PropSpec] = &[
    OPEN_PORT.value_properties()[0],
    OPEN_PORT.value_properties()[1],
    PropSpec::new("allow-alert-backdrop", PropType::Bool),
    PropSpec::new("delegate-open", PropType::Bool),
    PropSpec::new("delegate-close", PropType::Bool),
    PropSpec::new("trigger-wrapper", PropType::Bool),
    PropSpec::new("delay-ms", PropType::Scalar),
    PropSpec::new("scrim-blur", PropType::Scalar),
];
const DATA_TABLE_TAG: CustomTagSpec = CustomTagSpec::new(
    "data_table",
    &[CustomPropSpec {
        name: "row-height",
        kind: ValueKind::Length,
        required: false,
    }],
)
.with_virtual_source_policy(VirtualSourcePolicy::SlotThenRows {
    slot: "row",
    rows: "rows",
});

fn data_table_descriptor() -> TagDescriptor {
    let mut descriptor = DATA_TABLE_TAG.descriptor(APP, 1, "data-table");
    descriptor.adapters.push(AdapterDescriptor {
        id: "data-table".into(),
        viewport: "root".into(),
        topology: AdapterTopology::Fixed,
        capacity: 4,
        dimensions: 1,
        row_type: Some("Any".into()),
        cell_type: None,
        writable_fields: Default::default(),
        reset: "row-reset".into(),
        lease: "row-lease".into(),
    });
    descriptor
}

const TAGS: &[CustomTagSpec] = &[
    CustomTagSpec::new("base_button", &[]).with_control_metadata(&[PRESS_EVENT], &[]),
    CustomTagSpec::new("hold_button", &[])
        .with_control_metadata(&[PRESS_EVENT], &[])
        .with_parts(&[PartSpec::required("trigger")])
        .with_properties(&[
            PropSpec::new("hold-ms", PropType::Scalar),
            PropSpec::new("cancel-threshold", PropType::Scalar),
        ])
        .with_property_coercions(&[
            PropertyCoercionSpec::new("hold-duration", "hold-ms", PropertyCoercion::DurationToMs),
            PropertyCoercionSpec::new(
                "cancel-threshold",
                "cancel-threshold",
                PropertyCoercion::LengthPxToF64,
            ),
        ]),
    CustomTagSpec::new("alert_dialog", &[])
        .with_parts(&[
            PartSpec::required("trigger"),
            PartSpec::required("content"),
            PartSpec::required("safe-action"),
        ])
        .with_properties(OVERLAY_PROPERTIES)
        .with_control_metadata(&[OPEN_PORT], &[])
        .with_value_events(&[("open_change", "Bool")]),
    CustomTagSpec::new("tooltip", &[])
        .with_parts(&[PartSpec::required("trigger"), PartSpec::required("content")])
        .with_properties(OVERLAY_PROPERTIES)
        .with_property_coercions(&[PropertyCoercionSpec::new(
            "delay",
            "delay-ms",
            PropertyCoercion::DurationToMs,
        )]),
    CustomTagSpec::new("hover_card", &[])
        .with_parts(&[PartSpec::required("trigger"), PartSpec::required("content")])
        .with_properties(OVERLAY_PROPERTIES)
        .with_property_coercions(&[PropertyCoercionSpec::new(
            "delay",
            "delay-ms",
            PropertyCoercion::DurationToMs,
        )]),
    CustomTagSpec::new("command_palette", &[])
        .with_parts(&[
            PartSpec::required("content"),
            PartSpec::required("input"),
            PartSpec::required("results"),
            PartSpec::at_least("option", 0),
            PartSpec::at_least("option-label", 0),
            PartSpec::at_least("shortcut", 0),
        ])
        .with_properties(&[
            OPEN_PORT.value_properties()[0],
            OPEN_PORT.value_properties()[1],
            PropSpec::new("query", PropType::Text),
            PropSpec::new("presentation", PropType::Text),
            PropSpec::new("authored-results", PropType::Bool),
        ])
        .with_control_metadata(&[OPEN_PORT], &[]),
    DATA_TABLE_TAG.with_authoring_descriptor(data_table_descriptor),
    CustomTagSpec::new("reflection_inspector", &[])
        .with_parts(&[PartSpec::required("filter"), PartSpec::required("sections")]),
    CustomTagSpec::new("drag_number", &[])
        .with_parts(&[PartSpec::optional("handle"), PartSpec::required("input")])
        .with_properties(&[
            NUMBER_PORT.value_properties()[0],
            NUMBER_PORT.value_properties()[1],
            PropSpec::new("min", PropType::Scalar),
            PropSpec::new("max", PropType::Scalar),
            PropSpec::new("step", PropType::Scalar),
            PropSpec::new("drag-speed", PropType::Scalar),
            PropSpec::new("integer", PropType::Bool),
            PropSpec::new("soft-min", PropType::Scalar),
            PropSpec::new("soft-max", PropType::Scalar),
            PropSpec::new("precision", PropType::Value(ValueKind::I64)),
        ])
        .with_control_metadata(&[NUMBER_PORT], &[])
        .with_port_domains(&[PortDomainSpec::new("value").with_integer_prop("integer")]),
    CustomTagSpec::new("checkbox", &[]).with_parts(&[PartSpec::required("trigger")]),
    CustomTagSpec::new("tabs", &[])
        .with_parts(&[
            PartSpec::required("bar"),
            PartSpec::required("strip"),
            PartSpec::at_least("tab", 0),
            PartSpec::at_least("label", 0),
            PartSpec::at_least("close", 0),
            PartSpec::at_least("dirty-indicator", 0),
        ])
        .with_properties(&[
            TAB_PORT.value_properties()[0],
            TAB_PORT.value_properties()[1],
            PropSpec::new(
                "selection-fallback",
                PropType::Enum(&["adjacent", "recent"]),
            ),
            PropSpec::new("dirty", PropType::Bool),
        ])
        .with_control_metadata(&[TAB_PORT], &[])
        .with_port_domains(&[PortDomainSpec::new("value").with_row_key()])
        .with_value_events(&[("close", "TabCloseRequest")])
        .with_record_types(tab_event_types),
    CustomTagSpec::new("radial_menu", &[])
        .with_parts(&[PartSpec::at_least("item", 0)])
        .with_properties(&[PropSpec::new("deadzone", PropType::Length)]),
];

fn tab_event_types() -> Vec<fret_data::schema::TypeDescriptor> {
    vec![fret_data::schema::TypeDescriptor {
        id: "TabCloseRequest".into(),
        codec: "record".into(),
        fields: vec![fret_data::schema::FieldDescriptor {
            key: "key".into(),
            kind: "RowKey".into(),
            required: true,
            nullable: false,
            writable: false,
        }],
    }]
}

const PALETTE_TOKENS: &str = r##"
    export accent.active: Color = #884444
    export accent.hover: Color = #b66655
    export accent.primary: Color = #9b483c
    export accent.subtle: Color = #c28275
    export axis.x.base: Color = #b43a36
    export axis.x.ink: Color = #ffb6a6
    export axis.y.base: Color = #34735b
    export axis.y.ink: Color = #8addbc
    export axis.z.base: Color = #54629a
    export axis.z.ink: Color = #c6d2ff
    export axis.w.base: Color = #897733
    export axis.w.ink: Color = #eadd8d
    export border.control: Color = #674842
    export border.default: Color = #87645f
    export border.focus: Color = #efb294
    export border.strong: Color = #a97569
    export border.subtle: Color = #49312f
    export control.disabled-fill-mix: Number = 0.4
    export control.height: Length = 32px
    export control.height-xs: Length = 20px
    export control.height-sm: Length = 26px
    export control.height-lg: Length = 38px
    export control.height-xl: Length = 44px
    export control.row-height: Length = 30px
    export density.chrome: Length = 32px
    export density.input: Length = 22px
    export density.section: Length = 28px
    export dirty.indicator: Color = #fab860
    export font.ui: String = "Noto Sans"
    export font.mono: String = "Noto Mono"
    export font.size-xs: Length = 10px
    export font.size-sm: Length = 12px
    export font.size-md: Length = 14px
    export font.size-lg: Length = 16px
    export overlay.blur: Length = 8px
    export radius.xs: Length = 2px
    export radius.sm: Length = 4px
    export radius.md: Length = 6px
    export radius.lg: Length = 9px
    export radius.pill: Length = 32px
    export scrim.modal: Color = #220c16a0
    export scrub.fill: Color = #38272b
    export shadow.control: String = "none"
    export shadow.pressed: String = "none"
    export shadow.solid: String = "none"
    export space.xs: Length = 4px
    export space.sm: Length = 8px
    export space.md: Length = 12px
    export space.lg: Length = 16px
    export space.xl: Length = 24px
    export status.danger: Color = #fd7770
    export status.danger-solid: Color = #a22922
    export status.danger-on-solid: Color = #ffeeee
    export surface.clip: String = "padding-box"
    export surface.control: Color = #472c2b
    export surface.elevated: Color = #583734
    export surface.frame: Color = #2a171e
    export surface.hover: Color = #67403a
    export surface.input: Color = #38262a
    export surface.panel: Color = #291b20
    export surface.pressed: Color = #4b2d36
    export surface.raised: Color = #37242b
    export surface.section: Color = #38242c
    export text.disabled: Color = #856b67
    export text.muted: Color = #ab9690
    export text.on-accent: Color = #fff9ed
    export text.primary: Color = #f4e2cf
    export text.secondary: Color = #bfaba1
"##;

const ICONS: &str = r#"@fret(1)
@tokens {
    export icon.info: String = "M12 3a9 9 0 1 0 0 18a9 9 0 1 0 0-18M12 11v5m0-8v1"
    export icon.search: String = "M10 3a7 7 0 1 0 0 14a7 7 0 0 0 0-14m5 12l6 6"
}
export template Icon {
    param path: String
    param size: Length
    forward root: Props<Layout, Paint, A11y>
    icon(path) ...root { width: size; height: size; }
}
"#;

const DIALOG_DEPENDENCY: &str = r#"@fret(1)
export template Dialog {
    param inout open: Bool
    param title: String
    param trigger_label: String
    param on_open: Action
    param on_close: Action
    param on_confirm: Action
    alert_dialog &dialog { key: "dialog"; open <=>? open;
        button &open_dialog(trigger_label) @part(trigger) { key: "open_dialog"; on click => emit on_open(); }
        box @part(content) {
            text(title)
            slot body
            button &dismiss_dialog("Cancel") @part(safe-action) { key: "dismiss_dialog"; on click => emit on_close(); }
            button &save_dialog("Save") { key: "save_dialog"; on click => emit on_confirm(); }
        }
    }
}
"#;

const FIELD_DEPENDENCY: &str = r#"@fret(1)
export style (.app-field-label) { color: $(text.secondary); }
export template Input {
    param label: String
    param description: String
    param inout! value: String
    box {
        text(label)
        text_input &field_input { key: "field_input"; aria-label: label; value <=> value using change; }
        text(description)
    }
}
export template NumberField {
    param label: String
    param inout! value: Number
    param min: Number
    param max: Number
    box {
        text(label)
        drag_number &field_number { key: "field_number";
            value <=> value; min: min; max: max;
            text_input &number_input @part(input) { key: "number_input"; aria-label: label; }
        }
    }
}
"#;

const PROPERTY_ROW_DEPENDENCY: &str = r#"@fret(1)
export template PropertyRow {
    param label: String
    param label_width: Length
    param label_max_width: Length
    param label_indent: Length
    param reflow: Bool = false
    param read_only: Bool = false
    param reason: String? = null
    param overridden: Bool = false
    param on_reset: Action? = null
    param keyframe_state: String = "none"
    param on_keyframe: Action? = null
    param action_arg: RowKey? = null
    box @class(overridden, overridden) {
        flex-direction: reflow ? "column" : "row"
        text(label) { width: label_width; max-width: label_max_width; padding-start: label_indent; tooltip: reason; }
        slot control
        if (overridden && on_reset != null) {
            button("Reset") { disabled: read_only; on click => emit on_reset(action_arg); }
        }
        if (on_keyframe != null) {
            button(keyframe_state) { disabled: read_only; on click => emit on_keyframe(action_arg); }
        }
    }
}
"#;

const COLOR_DEPENDENCY: &str = r#"@fret(1)
export template WorkbenchColorPicker {
    param color: Color?
    param mixed: Bool
    param label: String
    param read_only: Bool
    param material: Material
    box &color_picker @material(material, params: {float_0: 0, float_4: 0, float_8: 1, vec4_16: [0, 0, 0, 1]}) { key: "color_picker";
        bg: color; aria-label: label; disabled: read_only;
        if (mixed) { text("—"); }
    }
}
"#;

fn insert(provider: &mut MemoryAssetProvider, uri: &str, source: &str) {
    provider
        .insert(uri, AssetBytes::Shared(Arc::from(source.as_bytes())))
        .unwrap();
}

fn provider() -> MemoryAssetProvider {
    let mut roots = PackageRoots::default();
    for package in [APP, STUDIO, "@fret-ui/icons"] {
        roots.insert(package).unwrap();
    }
    let mut provider = MemoryAssetProvider::new(roots);
    for (uri, source) in [
        (
            BUTTON,
            include_str!("../fixtures/native_proofs/button.fret"),
        ),
        (
            CONFIRM,
            include_str!("../fixtures/native_proofs/confirm_dialog.fret"),
        ),
        (
            TOOLTIP,
            include_str!("../fixtures/native_proofs/tooltip.fret"),
        ),
        (
            PALETTE,
            include_str!("../fixtures/native_proofs/command_palette.fret"),
        ),
        (
            TABLE,
            include_str!("../fixtures/native_proofs/data_table.fret"),
        ),
        (
            INSPECTOR,
            include_str!("../fixtures/native_proofs/workbench_inspector.fret"),
        ),
        (
            DOCK,
            include_str!("../fixtures/native_proofs/dock_tab_bar.fret"),
        ),
        (
            COEXISTENCE,
            include_str!("../fixtures/native_proofs/coexistence.fret"),
        ),
        (
            HUD,
            include_str!("../fixtures/native_proofs/phantom_hud.fret"),
        ),
    ] {
        insert(&mut provider, uri, source);
    }
    for (uri, source) in [
        ("@fret-ui/icons/index.fret", ICONS),
        ("@fret-ui/app/components/dialog.fret", DIALOG_DEPENDENCY),
        ("@fret-ui/app/components/field.fret", FIELD_DEPENDENCY),
        (
            "@fret-ui/studio/components/property_row.fret",
            PROPERTY_ROW_DEPENDENCY,
        ),
        (
            "@fret-ui/studio/components/workbench_color_picker.fret",
            COLOR_DEPENDENCY,
        ),
        (
            "@fret-ui/app/components/overlay_motion.fret",
            r#"@fret(1)
            export style (.app-overlay-motion) { @transition(opacity, 80ms, "ease-out"); }
        "#,
        ),
        (
            INSPECTOR_PREVIEW,
            r#"@fret(1)
            export style (.workbench-value) { gap: 14px; }
        "#,
        ),
        (
            "@fret-ui/app/index.fret",
            r#"@fret(1)
            export import "components/dialog.fret"; export import "components/field.fret";
        "#,
        ),
        (
            "@fret-ui/studio/gallery.fret",
            r#"@fret(1)
            import "components/dock_tab_bar.fret"
            export template Gallery {
                box &gallery { key: "gallery"; bg: $(surface.base); DockTabBar(tabs: [{id: "scene", label: "Scene"}]); }
            }
        "#,
        ),
    ] {
        insert(&mut provider, uri, source);
    }
    for (package, dark, light) in [(APP, "#201113", "#f8e4db"), (STUDIO, "#131821", "#e2ecff")] {
        for (filename, background) in [("dark", dark), ("light", light)] {
            insert(
                &mut provider,
                &format!("{package}/themes/{filename}.fret"),
                &format!(
                    "@fret(1)\n@tokens {{ export surface.base: Color = {background}; {PALETTE_TOKENS} }}"
                ),
            );
        }
    }
    provider
}

fn load(provider: &mut MemoryAssetProvider, uri: &str) -> UiBlueprint {
    let uri = AssetUri::new(uri).unwrap();
    let mut sources = SourceStore::default();
    let LoadOutcome::Ready(blueprint) = AssetLoader::new(provider, &mut sources)
        .with_custom_tags(TAGS)
        .load(&uri)
        .unwrap_or_else(|error| panic!("load {uri}: {error:#?}"))
    else {
        panic!("all proof inputs are resident: {uri}");
    };
    blueprint
}

fn compile(blueprint: UiBlueprint) -> Arc<CompiledModule> {
    let module = blueprint
        .compile(TAGS)
        .unwrap_or_else(|error| panic!("compile: {error:#?}"));
    let analysis = module.analyze();
    assert!(
        analysis.errors.is_empty(),
        "strict check: {:#?}",
        analysis.errors
    );
    module
}

fn driver(proof: &str, source: &str) -> UiBlueprint {
    driver_with_provider(&mut provider(), proof, source)
}

fn driver_with_provider(
    provider: &mut MemoryAssetProvider,
    proof: &str,
    source: &str,
) -> UiBlueprint {
    let (package, _) = proof.split_once("/components/").unwrap();
    let uri = format!("{package}/proof.fret");
    insert(
        provider,
        &uri,
        &format!(
            "@fret(1)\nimport \"{}\"\nimport \"themes/dark.fret\"\n{source}",
            &proof[package.len() + 1..],
        ),
    );
    load(provider, &uri)
}

struct Scene {
    tree: UiTree,
    store: DataStore,
    mounted: MountedBlueprint,
}

impl Scene {
    fn mount(blueprint: UiBlueprint, entry: &str, host: &[(&str, UiValue)]) -> Self {
        let module = compile(blueprint);
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        for (path, value) in host {
            let id = store.path(path);
            assert!(store.set(id, value.clone()));
        }
        let surface = tree.spawn(NodeKind::Box, Default::default());
        store.set_surface_environment(
            &tree,
            surface,
            SurfaceEnvironment::new(ViewportMetrics::new([900., 700.]), 96., 1.),
        );
        let mounted = module
            .mount(
                &mut tree,
                &mut store,
                entry,
                MountOptions {
                    environment: EnvironmentScope::Shared(surface),
                    input_roles: vec![("hud".into(), SeatId::PRIMARY)],
                    ..Default::default()
                },
            )
            .unwrap_or_else(|error| panic!("mount {entry}: {error:#?}"));
        Self {
            tree,
            store,
            mounted,
        }
    }

    fn find(&self, key: &str) -> NodeId {
        self.find_below(self.mounted.root(), key)
    }

    fn find_below(&self, root: NodeId, key: &str) -> NodeId {
        self.tree
            .find_by_key(root, key)
            .unwrap_or_else(|| panic!("missing &{key}"))
    }

    fn prop(&self, node: NodeId, property: &str) -> Option<UiValue> {
        self.mounted.active_prop(&self.store, node, property)
    }

    fn text(&self, node: NodeId, expected: &str) {
        assert_eq!(self.tree.kind(node), Some(&NodeKind::Text(expected.into())));
    }

    fn flush(&mut self) {
        self.mounted.flush(&mut self.tree, &mut self.store).unwrap();
    }

    fn emit(&mut self, node: NodeId, event: EventKind, expected: &str, payload: Option<UiValue>) {
        assert!(self.tree.trigger(node, &event, ChangeSource::Programmatic));
        let actions = self
            .store
            .publish_frame(&mut self.tree, [])
            .unwrap()
            .into_actions()
            .collect::<Vec<_>>();
        let [
            UiAction::Trigger {
                action,
                payload: actual,
                ..
            },
        ] = actions.as_slice()
        else {
            panic!("{expected}: {actions:?}");
        };
        assert_eq!(
            self.store.action_interner().resolve(*action),
            Some(expected)
        );
        assert_eq!(*actual, payload);
    }

    fn click_cue(&mut self, node: NodeId, path: &str, haptic: HapticKind) {
        self.tree.set_cue_capacity(8);
        assert!(self.tree.emit_cue(
            node,
            CueTrigger::Click,
            ChangeSource::Programmatic,
            SeatId::PRIMARY,
            [0., 0.],
        ));
        let cues = self.tree.drain_cues().collect::<Vec<_>>();
        assert_eq!(cues.len(), 1);
        assert_eq!(cues[0].source, node);
        assert_eq!(cues[0].cue.0.as_str(), path);
        assert_eq!(cues[0].haptic, haptic);
    }
}

fn record(fields: &[(&str, UiValue)]) -> UiValue {
    UiValue::Object(Arc::new(
        fields
            .iter()
            .map(|(key, value)| ((*key).into(), value.clone()))
            .collect(),
    ))
}

fn inspector_field(
    id: &str,
    label: &str,
    kind: &str,
    state: &str,
    value: (&str, UiValue),
) -> UiValue {
    record(&[
        ("id", id.into()),
        ("role", "field".into()),
        ("kind", kind.into()),
        ("label", label.into()),
        ("depth", 1_i64.into()),
        ("state", state.into()),
        ("read_only", false.into()),
        ("optional", false.into()),
        ("present", true.into()),
        ("override", "inherited".into()),
        ("driven", false.into()),
        ("keyframe", "unsupported".into()),
        ("list_item", false.into()),
        ("error", "".into()),
        value,
    ])
}

fn inspector_rows<const COUNT: usize>(scene: &mut Scene, rows: [UiValue; COUNT]) -> InstanceId {
    let instance = scene
        .mounted
        .instance(scene.find("property_inspector"))
        .expect("Inspector instance");
    assert!(scene.mounted.set_local(
        &mut scene.store,
        instance,
        "rows",
        UiValue::List(Arc::from(rows)),
    ));
    scene.flush();
    instance
}

#[test]
fn inline_cue_overrides_the_shared_rule_and_creates_no_ui_child() {
    let blueprint = parse_blueprint(
        r#"@fret(1)
        style (.sound) { @cue(click, "sounds/default"); }
        template Proof {
            button &sound("Play") { key: "sound";
                class: "sound"
                @cue(click, "sounds/override", haptic: "heavy")
            }
        }
    "#,
    )
    .unwrap();
    let mut scene = Scene::mount(blueprint, "Proof", &[]);
    let sound = scene.find("sound");
    assert!(scene.tree.children(sound).is_empty());
    scene.click_cue(sound, "sounds/override", HapticKind::Heavy);
}

#[test]
fn transition_duration_uses_authored_milliseconds() {
    let blueprint = parse_blueprint(
        r#"@fret(1)
        style (.fader) { opacity: 1; @transition(opacity, 80ms, "linear"); }
        style (.fader:hover) { opacity: 0; }
        template Proof { box &fader { key: "fader"; class: "fader"; } }
    "#,
    )
    .unwrap();
    let mut scene = Scene::mount(blueprint, "Proof", &[]);
    let fader = scene.find("fader");
    assert!(scene.mounted.force_pseudo(
        &mut scene.tree,
        &mut scene.store,
        fader,
        Some(PseudoState::HOVERED),
    ));
    let _ = scene.tree.tick_animations(0.04);
    assert!((scene.tree.style(fader).unwrap().opacity - 0.5).abs() < 0.001);
    let _ = scene.tree.tick_animations(0.04);
    assert!(scene.tree.style(fader).unwrap().opacity < 0.001);
}

#[test]
fn button_size_facts_root_override_and_distinct_press_routes() {
    let blueprint = driver(
        BUTTON,
        r#"
        action simple() = "proof.simple"
        action keyed(String) = "proof.keyed"
        template Proof {
            box &short_button { key: "short_button";
                Button(size: "xs", variant: "outline", label: "Save", action: simple) { root { width: 91px; } }
            }
            box &icon_button { key: "icon_button";
                Button(size: "icon", label: "Add", part: "trigger", action: keyed, payload: "new") {
                    slot prefix { text &plus("+") { key: "plus"; } }
                }
            }
            box &holding { key: "holding"; Button(hold_duration: 700ms, label: "Hold"); }
        }
    "#,
    );
    let mut scene = Scene::mount(blueprint, "Proof", &[]);
    let short = scene.find_below(scene.find("short_button"), "button");
    assert_eq!(scene.mounted.tag(short), Some("base_button"));
    assert_eq!(scene.tree.style(short).unwrap().height, Length::Px(20.));
    assert_eq!(scene.tree.style(short).unwrap().width, Length::Px(91.));
    scene.text(scene.find_below(short, "caption"), "Save");
    scene.emit(short, EventKind::named("press"), "proof.simple", None);
    let icon = scene.find_below(scene.find("icon_button"), "button");
    assert_eq!(scene.mounted.part(icon), Some("trigger"));
    assert!(scene.tree.find_by_key(icon, "caption").is_none());
    scene.text(scene.find_below(icon, "plus"), "+");
    scene.emit(icon, EventKind::Click, "proof.keyed", Some("new".into()));
    assert_eq!(
        scene.prop(scene.find("hold_button_control"), "hold-ms"),
        Some(700.0.into())
    );
}

#[test]
fn confirm_dialog_local_cancellation_and_fallback_description() {
    let mut scene = Scene::mount(
        driver(
            CONFIRM,
            r#"
        template Proof {
            state opened: Bool = true
            ConfirmDialog(open <=> opened, title: "Discard draft?");
        }
    "#,
        ),
        "Proof",
        &[],
    );
    scene.text(scene.find("dialog_description"), "Discard draft?");
    let cancel = scene.find("confirm_dialog_cancel");
    assert_eq!(scene.mounted.part(cancel), Some("safe-action"));
    assert!(
        scene
            .tree
            .trigger(cancel, &EventKind::Click, ChangeSource::Programmatic)
    );
    assert!(
        scene
            .store
            .publish_frame(&mut scene.tree, [&mut scene.mounted])
            .unwrap()
            .actions
            .is_empty()
    );
    assert_eq!(
        scene
            .mounted
            .get_local(&scene.store, scene.mounted.root_instance(), "opened"),
        Some(&UiValue::Bool(false))
    );
}

#[test]
fn alert_dialog_safe_action_survives_replacing_actions() {
    let scene = Scene::mount(
        driver(
            CONFIRM,
            r#"
        template Proof {
            AlertDialog(open: true) { slot actions { text &replacement("Custom actions") { key: "replacement"; } } }
        }
    "#,
        ),
        "Proof",
        &[],
    );
    assert_eq!(
        scene.mounted.part(scene.find("alert_dialog_cancel")),
        Some("safe-action")
    );
    assert!(
        scene
            .tree
            .find_by_key(scene.mounted.root(), "alert_dialog_confirm")
            .is_none()
    );
    scene.text(scene.find("replacement"), "Custom actions");
}

#[test]
fn tooltip_switches_between_controller_and_scoped_fallback() {
    let scene = Scene::mount(
        driver(
            TOOLTIP,
            r#"
        template Proof {
            box &present { key: "present"; Tooltip(message: "Keyboard help"); }
            box &empty { key: "empty"; Tooltip { slot trigger(tooltip_text) { text &hint { key: "hint"; value: f"<{tooltip_text}>"; } } } }
        }
    "#,
        ),
        "Proof",
        &[],
    );
    assert_eq!(
        scene
            .mounted
            .tag(scene.find_below(scene.find("present"), "tooltip")),
        Some("tooltip")
    );
    assert_eq!(
        scene
            .mounted
            .tag(scene.find_below(scene.find("empty"), "tooltip")),
        Some("box")
    );
    scene.text(scene.find("tooltip_panel"), "Keyboard help");
    scene.text(scene.find("hint"), "<>");
}

#[test]
fn hover_card_preserves_the_supplied_trigger_identity() {
    let scene = Scene::mount(
        driver(
            TOOLTIP,
            r#"
        template Proof {
            HoverCard(title: "Preview report", description: "Three pages", delay: 250ms) {
                slot trigger { button &report("Report") @part(trigger) { key: "report"; } }
            }
        }
    "#,
        ),
        "Proof",
        &[],
    );
    let hover = scene.find("hover_card");
    let report = scene.find("report");
    assert!(scene.tree.children(hover).contains(&report));
    assert_eq!(scene.mounted.part(report), Some("trigger"));
    assert_eq!(scene.prop(hover, "delay-ms"), Some(250.0.into()));
    scene.text(scene.find("hover_card_description"), "Three pages");
}

#[test]
fn command_palette_mounts_keyed_original_items_and_emits_selection() {
    let mut scene = Scene::mount(
        driver(
            PALETTE,
            r#"
        action selected(String) = "proof.selected"
        template Proof {
            CommandPalette(presentation: "embedded", open: true, query: "missing", on_select: selected,
                items: [{id: "build", label: "Build project", shortcut: "Ctrl+B"}]);
        }
    "#,
        ),
        "Proof",
        &[],
    );
    assert!(
        scene
            .tree
            .find_by_key(scene.mounted.root(), "command_palette_trigger")
            .is_none()
    );
    let option = scene.find("command_palette_item");
    assert_eq!(scene.prop(option, "item-key"), Some("build".into()));
    scene.text(scene.find("command_palette_item_shortcut"), "Ctrl+B");
    scene.emit(
        option,
        EventKind::Click,
        "proof.selected",
        Some("build".into()),
    );
}

#[test]
fn data_table_mounts_scoped_cells_and_last_row_cascade() {
    let scene = Scene::mount(
        driver(
            TABLE,
            r#"
        template Proof {
            DataTable(variant: "card", selected: "south", columns: [{id: "where", label: "Region"}],
                rows: [{id: "north", cells: [{id: "where", label: "North"}]},
                       {id: "south", cells: [{id: "where", label: "South"}]}]) {
                slot cell(row) { text &custom_cell { key: "custom_cell"; value: f"{row.id} (custom)"; } }
            }
        }
    "#,
        ),
        "Proof",
        &[],
    );
    scene.text(scene.find("data_table_column"), "Region");
    let &[first, last] = scene.tree.children(scene.find("data_table_viewport")) else {
        panic!("expected two eager rows");
    };
    for (row, text, selected, bottom) in [
        (first, "north (custom)", false, 1.0),
        (last, "south (custom)", true, 0.0),
    ] {
        scene.text(scene.find_below(row, "custom_cell"), text);
        assert_eq!(scene.mounted.part(row), Some("row"));
        assert_eq!(
            scene.tree.pseudo_state(row).contains(PseudoState::SELECTED),
            selected
        );
        assert!(scene.tree.find_by_key(row, "data_table_cell").is_none());
        assert_eq!(
            scene.tree.style(row).unwrap().border_width_overrides[3],
            Some(bottom)
        );
    }
    assert_eq!(
        scene
            .tree
            .style(scene.find("data_table"))
            .unwrap()
            .border_width,
        0.0
    );
}

#[test]
fn data_table_hands_off_row_ownership_after_successful_preflight() {
    let authored = |slot: &str| {
        driver(
            TABLE,
            &format!(
                r#"
            extern readonly preview_rows: List<TableRow>? = "preview.rows"
            template Proof {{ DataTable(rows: preview_rows) {{ {slot} }} }}
        "#
            ),
        )
    };
    let rows = UiValue::List(Arc::from([record(&[
        ("id", "shared".into()),
        ("cells", UiValue::List(Arc::from([]))),
    ])]));
    let mut scene = Scene::mount(
        authored(r#"slot row { text &supplied { key: "supplied"; value: "Supplied"; } }"#),
        "Proof",
        &[("preview.rows", rows.clone())],
    );
    let viewport = scene.find("data_table_viewport");
    let supplied = scene.find("supplied");
    assert_eq!(scene.tree.children(viewport), &[supplied]);
    let replace_slot = |scene: &mut Scene, slot| {
        patch_blueprint(
            &mut scene.tree,
            &mut scene.store,
            &mut scene.mounted,
            authored(slot),
        )
        .unwrap();
        assert_eq!(scene.find("data_table_viewport"), viewport);
        assert!(!scene.mounted.is_host_container(viewport));
    };
    replace_slot(&mut scene, "slot row {}");
    assert!(scene.tree.children(viewport).is_empty());
    replace_slot(&mut scene, "");
    let eager = scene.find("data_table_row");
    assert_eq!(scene.tree.children(viewport), &[eager]);
    assert_ne!(eager, supplied);
    assert!(!scene.mounted.is_live_node(supplied));

    let path = scene.store.path("preview.rows");
    assert!(scene.store.set(path, UiValue::List(Arc::from([]))));
    scene.flush();
    assert!(!scene.mounted.is_host_container(viewport));
    assert!(scene.tree.find_by_key(viewport, "data_table_row").is_none());
    assert!(
        scene
            .tree
            .find_by_key(viewport, "data_table_empty")
            .is_some()
    );

    assert!(scene.store.set(path, rows));
    scene.flush();
    let eager = scene.find("data_table_row");
    assert!(scene.store.set(path, UiValue::Null));
    assert!(
        scene
            .mounted
            .flush(&mut scene.tree, &mut scene.store)
            .is_err()
    );
    assert_eq!(scene.tree.children(viewport), &[eager]);
    assert!(scene.mounted.is_live_node(eager));
    assert!(!scene.mounted.is_host_container(viewport));

    let snapshot = VirtualAdapterSnapshot::new(
        1,
        1,
        vec![(
            ValueKey::Str(Arc::from("shared")),
            record(&[("id", "shared".into())]),
        )],
        0..1,
        VirtualRowSize::Fixed(18.0),
    )
    .unwrap();
    scene
        .mounted
        .set_virtual_adapter("data-table", snapshot)
        .unwrap();
    scene.flush();
    assert!(scene.mounted.is_host_container(viewport));
    assert!(!scene.mounted.is_live_node(eager));
    let snapshot = scene.mounted.virtual_viewport_snapshot(viewport).unwrap();
    assert_eq!(snapshot.revision(), 1);
    let hosted = scene.tree.spawn(NodeKind::Box, Default::default());
    scene.tree.append_child(viewport, hosted).unwrap();
    let oversized = VirtualAdapterSnapshot::new(
        1,
        2,
        (0..5)
            .map(|id| (ValueKey::U64(id), UiValue::Null))
            .collect(),
        0..5,
        VirtualRowSize::Fixed(18.0),
    )
    .unwrap();
    scene
        .mounted
        .set_virtual_adapter("data-table", oversized)
        .unwrap();
    assert!(
        scene
            .mounted
            .flush(&mut scene.tree, &mut scene.store)
            .is_err()
    );
    assert_eq!(scene.tree.children(viewport), &[hosted]);
    assert_eq!(
        scene
            .mounted
            .virtual_viewport_snapshot(viewport)
            .unwrap()
            .revision(),
        1
    );
    replace_slot(&mut scene, "slot row {}");
    assert!(scene.tree.children(viewport).is_empty());
    assert!(scene.tree.kind(hosted).is_none());
}

#[test]
fn inspector_rows_refresh_in_place_and_emit_the_section_key() {
    let mut scene = Scene::mount(
        driver(INSPECTOR, "template Proof { PropertyInspector; }"),
        "Proof",
        &[("editor.sv_material", UiValue::U64(0))],
    );
    let filter = scene.find("inspector_filter");
    assert_eq!(scene.mounted.part(filter), Some("filter"));
    inspector_rows(
        &mut scene,
        [record(&[
            ("id", "light".into()),
            ("role", "section".into()),
            ("label", "Lighting".into()),
            ("expanded", true.into()),
        ])],
    );
    assert_eq!(scene.find("inspector_filter"), filter);
    let section = scene.find("section_fold");
    assert_eq!(scene.prop(section, "aria-label"), Some("Lighting".into()));
    scene.emit(
        section,
        EventKind::Click,
        "fret.inspector.fold",
        Some("light".into()),
    );
}

#[test]
fn inspector_enter_edit_keeps_the_keyed_route_across_consensus_changes() {
    let mut scene = Scene::mount(
        driver(INSPECTOR, "template Proof { PropertyInspector; }"),
        "Proof",
        &[("editor.sv_material", UiValue::U64(0))],
    );
    let name = |state, text: &str| {
        inspector_field("name", "Name", "string", state, ("editor", text.into()))
    };
    let notes = inspector_field(
        "notes",
        "Notes",
        "string",
        "same",
        ("editor", "Keep".into()),
    );
    let mixed = name("mixed", "");
    let inspector = inspector_rows(&mut scene, [mixed.clone(), notes.clone()]);
    let editor = scene.find("property_text");
    let binding = scene
        .mounted
        .write_binding(editor, "value")
        .expect("keyed editor route");
    let rows = scene.mounted.local_path(inspector, "rows").unwrap();
    assert_eq!(binding.commit, CommitPolicy::Enter);
    assert_eq!(
        scene.store.row_projection(binding.path),
        Some((rows, "id", &ValueKey::Str(Arc::from("name")), "editor"))
    );
    assert_eq!(scene.prop(editor, "placeholder"), Some("—".into()));

    inspector_rows(&mut scene, [notes.clone(), mixed.clone()]);
    assert_eq!(scene.mounted.write_binding(editor, "value"), Some(binding));
    let edit = |trigger| ValueEdit {
        mode: EditMode::Absolute("Shared name".into()),
        phase: EditPhase::Commit,
        trigger,
        source_kind: ChangeSource::Programmatic,
    };
    assert!(
        !scene
            .tree
            .edit_bound_value(editor, "value", edit(CommitPolicy::Change))
    );
    assert!(
        scene
            .store
            .publish_frame(&mut scene.tree, [&mut scene.mounted])
            .unwrap()
            .actions
            .is_empty()
    );
    assert_eq!(scene.store.get(binding.path), Some(&"".into()));
    assert!(
        scene
            .tree
            .edit_bound_value(editor, "value", edit(CommitPolicy::Enter))
    );
    assert!(
        scene
            .store
            .publish_frame(&mut scene.tree, [&mut scene.mounted])
            .unwrap()
            .actions
            .is_empty()
    );
    assert_eq!(
        scene.store.get(rows),
        Some(&UiValue::List(Arc::from([
            notes.clone(),
            name("mixed", "Shared name")
        ])))
    );

    inspector_rows(&mut scene, [notes.clone(), name("same", "Shared name")]);
    assert_eq!(scene.mounted.write_binding(editor, "value"), Some(binding));
    assert_eq!(scene.prop(editor, "value"), Some("Shared name".into()));
    assert_eq!(scene.prop(editor, "placeholder"), Some("".into()));
    inspector_rows(&mut scene, [mixed, notes]);
    assert_eq!(scene.find("property_text"), editor);
    assert_eq!(scene.prop(editor, "placeholder"), Some("—".into()));
}

#[test]
fn inspector_cascade_compares_component_imported_and_host_winners() {
    const ENTRY: &str = r#"
        theme proof_skin { export style layer overrides (.workbench-value) { gap: 18px; } }
        template Proof { PropertyInspector; }
    "#;
    let mut component_only = provider();
    insert(&mut component_only, INSPECTOR_PREVIEW, "@fret(1)\n");
    for (blueprint, gap) in [
        (
            driver_with_provider(&mut component_only, INSPECTOR, ENTRY),
            4.0,
        ),
        (driver(INSPECTOR, ENTRY), 14.0),
    ] {
        let mut scene = Scene::mount(
            blueprint,
            "Proof",
            &[("editor.sv_material", UiValue::U64(0))],
        );
        inspector_rows(
            &mut scene,
            [inspector_field(
                "name",
                "Name",
                "string",
                "same",
                ("editor", "Atlas".into()),
            )],
        );
        let editor = scene.find("property_text");
        let value_owner = scene.tree.parent(editor).unwrap();
        assert_eq!(scene.tree.style(value_owner).unwrap().gap, Length::Px(gap));
        scene
            .mounted
            .set_themes(&mut scene.tree, &mut scene.store, ["proof_skin".into()])
            .unwrap();
        assert_eq!(scene.find("property_text"), editor);
        assert_eq!(scene.tree.style(value_owner).unwrap().gap, Length::Px(18.));
    }
}

#[test]
fn color_picker_pending_material_preserves_reflected_parameters() {
    let mut scene = Scene::mount(
        driver(INSPECTOR, "template Proof { PropertyInspector; }"),
        "Proof",
        &[("editor.sv_material", UiValue::U64(0))],
    );
    let red = Color::from_srgb8(255, 0, 0, 255);
    let tint =
        |kind, state, color| inspector_field("tint", "Tint", kind, state, ("color_value", color));
    inspector_rows(&mut scene, [tint("color", "same", UiValue::Color(red))]);
    let picker = scene.find("color_picker");
    assert_eq!(scene.prop(picker, "aria-label"), Some("Tint".into()));
    assert_eq!(scene.tree.style(picker).unwrap().background, red);
    assert!(scene.tree.children(picker).is_empty());
    assert_eq!(scene.prop(picker, "material"), Some(0_i64.into()));
    assert_eq!(
        scene.prop(picker, "material-param.float.0"),
        Some(0_i64.into())
    );
    assert_eq!(
        scene.prop(picker, "material-param.float.4"),
        Some(0_i64.into())
    );
    assert_eq!(
        scene.prop(picker, "material-param.float.8"),
        Some(1_i64.into())
    );
    assert_eq!(
        scene.prop(picker, "material-param.vec4.16"),
        Some(UiValue::Vec4([0., 0., 0., 1.]))
    );
    let path = scene.store.find_path("editor.sv_material").unwrap();
    assert!(!scene.store.set(path, UiValue::U64(u64::MAX)));
    assert_eq!(scene.store.get(path), Some(&UiValue::I64(0)));

    inspector_rows(&mut scene, [tint("rgb", "mixed", UiValue::Null)]);
    assert_eq!(scene.find("color_picker"), picker);
    let &[marker] = scene.tree.children(picker) else {
        panic!("expected one mixed-color marker");
    };
    scene.text(marker, "—");
    assert_eq!(scene.prop(picker, "material"), Some(0_i64.into()));
}

#[test]
fn dock_tabs_keep_keyed_close_and_dirty_parts() {
    let mut scene = Scene::mount(
        driver(
            DOCK,
            r#"
        template Proof {
            DockTabBar(active: "logs", tabs: [
                {id: "logs", label: "Log", closable: true, dirty: true},
                {id: "scene", label: "Scene", closable: false, dirty: true},
                {id: "assets", label: "Assets", closable: true, dirty: false},
            ]) {
                slot tools { text &tool("Search") { key: "tool"; } }
                slot panels { text &panel("Messages") { key: "panel"; } }
            }
        }
    "#,
        ),
        "Proof",
        &[],
    );
    let tabs = scene.find("tabs");
    scene.text(scene.find("tab_label"), "Log");
    scene.text(scene.find("tool"), "Search");
    scene.text(scene.find("panel"), "Messages");
    assert_eq!(
        scene.prop(tabs, "selection-fallback"),
        Some("recent".into())
    );
    let &[logs, fixed, clean] = scene.tree.children(scene.find("strip")) else {
        panic!("expected three keyed tab roots");
    };
    let projection = scene.tree.intern_state_attr_channel("tabs");
    for (tab, key, dirty, closable) in [
        (logs, "logs", "true", "true"),
        (fixed, "scene", "true", "false"),
        (clean, "assets", "false", "true"),
    ] {
        for (handle, part) in [("dirty", "dirty-indicator"), ("close", "close")] {
            let node = scene.find_below(tab, handle);
            assert_eq!(scene.mounted.part(node), Some(part));
            assert_eq!(scene.prop(node, "item-key"), Some(key.into()));
            assert!(
                scene
                    .tree
                    .set_state_attr(node, projection, "data-dirty", Some(dirty))
            );
            assert!(
                scene
                    .tree
                    .set_state_attr(node, projection, "data-closable", Some(closable))
            );
        }
    }
    scene.flush();

    let close = scene.find_below(logs, "close");
    let dot = scene.find_below(logs, "dirty");
    let fixed_dot = scene.find_below(fixed, "dirty");
    let clean_dot = scene.find_below(clean, "dirty");
    assert_eq!(scene.prop(close, "aria-label"), Some("Close Log".into()));
    assert_eq!(scene.tree.style(dot).unwrap().opacity, 1.0);
    assert_eq!(scene.tree.style(fixed_dot).unwrap().opacity, 1.0);
    assert_eq!(scene.tree.style(clean_dot).unwrap().opacity, 0.0);
    assert_eq!(scene.tree.style(close).unwrap().text_color.a, 0.0);

    for tab in [logs, fixed, close] {
        scene.tree.set_pseudo_state(tab, PseudoState::HOVERED, true);
    }
    scene.flush();
    assert_eq!(
        scene.tree.state_attr(dot, "data-visual-hover"),
        Some("true")
    );
    assert_eq!(scene.tree.style(dot).unwrap().opacity, 0.0);
    assert_eq!(scene.tree.style(fixed_dot).unwrap().opacity, 1.0);
    assert_eq!(
        scene.tree.style(close).unwrap().text_color,
        Color::from_hex("#bfaba1").unwrap()
    );

    scene
        .tree
        .set_pseudo_state(logs, PseudoState::HOVERED, false);
    scene.flush();
    assert_eq!(scene.tree.state_attr(dot, "data-visual-hover"), None);
    assert_eq!(scene.tree.style(dot).unwrap().opacity, 1.0);
    assert_eq!(
        scene.tree.style(close).unwrap().text_color,
        Color::from_hex("#f4e2cf").unwrap()
    );

    let close_key = scene.prop(close, "item-key").expect("keyed close part");
    let event = EventKind::named("close");
    let route = scene
        .mounted
        .event_route(&scene.tree, tabs, &event)
        .unwrap();
    let surface = scene.tree.surface_origin(scene.mounted.root());
    assert!(
        route.dispatch(
            &mut scene.tree,
            tabs,
            close,
            &event,
            fret_core::input::AuthoredEventInput {
                source_kind: ChangeSource::Programmatic,
                seat: fret_core::SeatId::PRIMARY,
                surface,
                tx: fret_core::TransactionId::allocate(),
                point: None,
                command_context: None,
                payload: Some(UiValue::Object(
                    [("key".into(), close_key)]
                        .into_iter()
                        .collect::<std::collections::BTreeMap<_, _>>()
                        .into()
                )),
            }
        )
    );
    let actions = scene
        .store
        .publish_frame(&mut scene.tree, [])
        .unwrap()
        .into_actions()
        .collect::<Vec<_>>();
    assert!(
        matches!(actions.as_slice(), [UiAction::Trigger { source, action, payload: Some(payload), .. }]
        if *source == close && payload.as_str() == Some("logs")
            && scene.store.action_interner().resolve(*action) == Some("fret-ui-studio.dock.close"))
    );
}

#[test]
fn number_field_mounts_the_required_input_without_a_scrub_handle() {
    let scene = Scene::mount(
        driver(
            "@fret-ui/app/components/field.fret",
            r#"
        state samples: Number = 8.0
        template Proof { NumberField(label: "Samples", value <=> samples, min: 1.0, max: 64.0); }
    "#,
        ),
        "Proof",
        &[],
    );
    let control = scene.find("field_number");
    let input = scene.find_below(control, "number_input");
    assert_eq!(scene.mounted.part(input), Some("input"));
    assert_eq!(scene.prop(input, "aria-label"), Some("Samples".into()));
}

#[test]
fn coexistence_switches_named_palettes_without_remounting() {
    let mut scene = Scene::mount(load(&mut provider(), COEXISTENCE), "Fixture", &[]);
    let window = scene.find("studio_window");
    let gallery = scene.find("gallery");
    scene
        .mounted
        .set_themes(&mut scene.tree, &mut scene.store, ["dark".into()])
        .unwrap();
    let dark = Color::from_hex("#131821").unwrap();
    assert_eq!(scene.tree.style(window).unwrap().background, dark);
    assert_eq!(scene.tree.style(gallery).unwrap().background, dark);
    scene
        .mounted
        .set_themes(&mut scene.tree, &mut scene.store, ["light".into()])
        .unwrap();
    let light = Color::from_hex("#e2ecff").unwrap();
    assert_eq!(scene.tree.style(window).unwrap().background, light);
    assert_eq!(scene.tree.style(gallery).unwrap().background, light);
    assert_eq!(scene.find("gallery"), gallery);
    let project_name = scene.mounted.namespace().qualify("project_name");
    assert_eq!(
        scene
            .store
            .find_path(&project_name)
            .and_then(|path| scene.store.get(path)),
        Some(&"Atlas".into())
    );
    let trigger = scene.find("open_dialog");
    scene.emit(trigger, EventKind::Click, "preview.settings.open", None);
}

#[test]
fn phantom_hud_projects_host_branches_render_slot_and_actions() {
    let mut scene = Scene::mount(
        load(&mut provider(), HUD),
        "PhantomHud",
        &[
            ("hud.hp_bar", "75%".into()),
            ("hud.hp_label", "075".into()),
            ("hud.sentinel_bar", "63%".into()),
            ("hud.filter", "none".into()),
            ("hud.cooldown_label", "Ready".into()),
            ("hud.skill_label", "Rift".into()),
            ("hud.hold_bar", 38.0.into()),
            ("hud.dialogue", true.into()),
            ("hud.cutin", true.into()),
            ("hud.paused", true.into()),
            ("hud.wheel", true.into()),
            ("hud.frame_insets", UiValue::Vec4([4., 4., 4., 4.])),
            ("hud.line", "Hold the line.".into()),
            ("hud.crest", fret_render::TextureId(1).into()),
            ("hud.ring", fret_render::TextureId(2).into()),
            ("hud.frame", fret_render::TextureId(3).into()),
            ("hud.portrait", fret_render::TextureId(4).into()),
            ("hud.mask", fret_render::TextureId(5).into()),
        ],
    );
    let arena = scene.find("arena");
    assert_eq!(
        scene.tree.kind(arena),
        Some(&NodeKind::RenderSlot { id: 8 })
    );
    scene.text(scene.find("dialogue_copy"), "Hold the line.");
    scene.text(scene.find("edge_skill"), "EDGE");
    scene.text(scene.find("trace_skill"), "TRACE");
    assert_eq!(scene.mounted.tag(scene.find("wheel")), Some("radial_menu"));
    let ultimate = scene.find("ultimate");
    for (property, expected) in [("hold-ms", 700.0), ("cancel-threshold", 9.0)] {
        assert_eq!(
            scene
                .prop(ultimate, property)
                .and_then(|value| value.as_f64()),
            Some(expected),
            "{property}"
        );
    }
    assert!(
        scene
            .tree
            .find_by_key(scene.mounted.root(), "pause_banner")
            .is_some()
    );
    let strike = scene.find("strike");
    scene.emit(strike, EventKind::Click, "phantom.strike", None);
    let crest = scene.find("crest");
    scene.click_cue(crest, "examples/phantom/crest", HapticKind::Light);
    let paused = scene.store.path("hud.paused");
    assert!(scene.store.set(paused, false.into()));
    scene
        .mounted
        .flush(&mut scene.tree, &mut scene.store)
        .unwrap();
    assert!(
        scene
            .tree
            .find_by_key(scene.mounted.root(), "pause_banner")
            .is_none()
    );
    assert_eq!(scene.find("arena"), arena);
}
