#![cfg(feature = "registry-goldens")]

use std::{
    env,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use fret_base::{ControlEvent, ControlInput, PartId, TreeRow, TreeViewSkin};
use fret_core::{
    ActiveInputDevice, ChangeSource, InputEvent, KeyCode, KeyStroke, Modifiers, NodeId,
    PointerButton, PointerId, PseudoState, SeatId, UiAction, UiValue,
    behaviors::MotionProperty,
    input::PointerPhase,
    layout::{Direction, ViewportMetrics},
    paint::PaintCache,
    semantics::SemanticsRole,
    text::Blob,
};
use fret_data::{
    DataStore, SurfaceEnvironment,
    asset::{
        AssetBytes, AssetUri, CompositeAssetProvider, LoadOutcome, MemoryAssetProvider,
        load_blueprint,
    },
    patch::{EnvironmentScope, MountOptions},
};
use fret_render::{BorderStyle, Color, Rect};
use fret_test::{
    Finder, FretTester,
    golden::{CpuGoldenRenderer, GoldenRenderer, GoldenTolerance, RgbaImage},
};
use fret_tooling::{
    oracle::{OracleStatus, OracleVerdict, inspect_drawlist_focus},
    standard_tags,
};
use fret_ui_assets::BuiltinAssetProvider;

const INTER: &[u8] = include_bytes!("../assets/fret-ui-app/fonts/InterVariable.ttf");
const MONO: &[u8] = include_bytes!("../assets/fret-ui-app/fonts/JetBrainsMonoVariable.ttf");
const CJK: &[u8] = include_bytes!("../../../crates/fret-wgpu/tests/fixtures/atlas_cjk.otf");

fn maybe_save_artifact(name: &str, image: &RgbaImage) {
    let Ok(dir) = env::var("FRET_SAVE_T2_ARTIFACTS") else {
        return;
    };
    if dir.is_empty() {
        return;
    }
    let dir = if dir == "1" {
        env::var_os("FRET_GOLDEN_ARTIFACT_DIR").map_or_else(
            || env::temp_dir().join("fret-dynamic-goldens"),
            PathBuf::from,
        )
    } else {
        Path::new(&dir).to_path_buf()
    };
    std::fs::create_dir_all(&dir).expect("create dynamic golden artifact directory");
    let path: PathBuf = dir.join(format!("{name}.png"));
    image.save_png(&path).expect("save dynamic state PNG");
}

fn mount_dynamic_scene(
    source: &str,
    viewport: [u32; 2],
    dpi: f32,
    direction: Direction,
    configure_env: impl FnOnce(&mut SurfaceEnvironment),
) -> FretTester {
    let mut memory = MemoryAssetProvider::default();
    memory
        .insert("scene.fret", AssetBytes::Shared(source.as_bytes().into()))
        .unwrap();
    let mut assets = CompositeAssetProvider::new(memory, BuiltinAssetProvider::new()).unwrap();
    let uri = AssetUri::new("scene.fret").unwrap();
    let LoadOutcome::Ready(blueprint) = load_blueprint(&mut assets, &uri).unwrap() else {
        panic!("embedded scene load unexpectedly pending");
    };
    let mut store = DataStore::new();
    let locale = if direction == Direction::Rtl {
        "ar"
    } else {
        "en-US"
    };
    store.set_system_locale(Some(locale), direction);
    let size = (viewport[0] as f32, viewport[1] as f32);
    let mut environment = SurfaceEnvironment::new(ViewportMetrics::new(size.into()), dpi, 1.0);
    environment.reduced_motion = Some(true);
    configure_env(&mut environment);
    let tags = standard_tags();
    let mut ui = FretTester::mount_with_options(
        blueprint,
        "Scene",
        size,
        &tags,
        store,
        MountOptions {
            environment: EnvironmentScope::Initial(environment),
            ..MountOptions::default()
        },
    )
    .unwrap();
    ui.set_viewport(environment.viewport);
    ui.tree
        .set_reduced_motion(environment.reduced_motion == Some(true));
    ui.text_cache().font_collection_mut().clear();
    for bytes in [INTER, MONO, CJK] {
        assert_eq!(
            ui.text_cache()
                .register_font_blob(Blob::new(Arc::new(bytes))),
            1
        );
    }
    ui.set_scale_factor(dpi).unwrap();
    ui.set_screen_overlay(true);
    ui.pump(Duration::ZERO).unwrap();
    ui
}

#[track_caller]
fn find(ui: &FretTester, finder: Finder<'_>) -> NodeId {
    let nodes = finder.find(&ui.snapshot());
    let [node] = nodes.as_slice() else {
        panic!("expected exactly one {finder:?}, got {nodes:?}");
    };
    *node
}

fn key_down(ui: &mut FretTester, key: KeyCode) {
    ui.dispatch(InputEvent::KeyDown {
        stroke: KeyStroke::logical(key, Modifiers::default()),
        repeat: false,
    });
}

fn mouse(ui: &mut FretTester, phase: PointerPhase, node: NodeId) {
    let bounds = ui.tree.visual_bounds(node).unwrap();
    let point = [
        bounds.x + bounds.width / 2.0,
        bounds.y + bounds.height / 2.0,
    ];
    ui.dispatch(phase.at(PointerId::Mouse, point));
}

#[test]
fn command_palette_press_preserves_the_current_row_inset() {
    for registry in ["app", "studio"] {
        let call = if registry == "app" {
            "CommandPalette(open <=> open, items: [{ id: \"align\", label: \"Align\" }])"
        } else {
            "CommandPalette(open <=> open, query <=> query, commands: [{ id: \"align\", label: \"Align\" }])"
        };
        for theme in ["light", "dark", "high_contrast"] {
            let source = format!(
                r#"@fret(1)
import "@fret-ui/{registry}/themes/{theme}.fret"
import "@fret-ui/{registry}/components/command_palette.fret"
export template Scene {{
    state open: Bool = true
    {query}
    col {{
        width: 100%
        height: 100%
        bg: $(surface.base)
        {call}
    }}
}}
"#,
                query = if registry == "studio" {
                    r#"state query: String = """#
                } else {
                    ""
                }
            );
            let mut ui = mount_dynamic_scene(&source, [440, 360], 1.0, Direction::Ltr, |env| {
                env.high_contrast = theme == "high_contrast";
                if registry == "studio" {
                    *env = env.with_font_scale(2.0);
                }
            });
            let row = find(
                &ui,
                Finder::Label("Align").and(Finder::Role(SemanticsRole::Option)),
            );
            let edit = ui.tree.focused().expect("search retains focus in palette");
            assert_eq!(
                ui.tree.semantic_node(edit).unwrap().active_descendant,
                Some(row)
            );
            let inset = |ui: &FretTester| {
                ui.tree
                    .style(row)
                    .unwrap()
                    .decoration
                    .and_then(|decoration| {
                        decoration
                            .shadows
                            .into_iter()
                            .find(|shadow| shadow.inset && shadow.spread == 2.0)
                    })
            };
            let resting = ui.tree.style(row).unwrap().background;
            let current_inset = inset(&ui).expect("current result has a 2px inset");
            mouse(&mut ui, PointerPhase::Move([0.0; 2]), row);
            mouse(&mut ui, PointerPhase::Down(PointerButton::Primary), row);
            ui.pump(Duration::ZERO).unwrap();
            assert!(ui.tree.pseudo_state(row).contains(PseudoState::ACTIVE));
            assert_eq!(ui.tree.state_attr(row, "data-active"), Some("true"));
            assert_eq!(inset(&ui), Some(current_inset), "{registry} {theme}");
            assert_ne!(ui.tree.style(row).unwrap().background, resting);
            if env::var_os("FRET_SAVE_T2_ARTIFACTS").is_some() {
                let size = [440, 360];
                let gpu = GoldenRenderer::new().unwrap().capture(&ui, size).unwrap();
                maybe_save_artifact(
                    &format!("dynamic_{registry}_palette_{theme}_pressed"),
                    &gpu.image,
                );
            }
        }
    }
}

#[test]
fn app_invalid_controls_keep_a_border_and_add_a_halo_on_focus() {
    let source = r#"@fret(1)
import "@fret-ui/app/themes/dark.fret"
import "@fret-ui/app/components/segmented_control.fret"
import "@fret-ui/app/components/slider.fret"
import "@fret-ui/app/components/switch.fret"
import "@fret-ui/app/components/toggle.fret"
export template Scene {
    state writing: Bool = true
    state pinned: Bool = true
    state segment: RowKey? = "summary"
    state gain: Number = 60
    col {
        width: 100%
        height: 100%
        padding: $(space.lg)
        gap: $(space.md)
        bg: $(surface.base)
        Switch(checked <=> writing, label: "Write", aria_invalid: true)
        Toggle(checked <=> pinned, label: "Pin", aria_invalid: true)
        SegmentedControl(items: [{ id: "summary", label: "Summary" }], selected <=> segment, aria_invalid: true)
        Slider(value <=> gain, label: "Gain", aria_invalid: true)
    }
}
"#;
    let mut ui = mount_dynamic_scene(source, [360, 240], 1.0, Direction::Ltr, |_| {});
    let nodes = ["switch", "toggle_trigger", "segment", "slider_thumb"]
        .map(|key| find(&ui, Finder::Key(key)));
    let resting = nodes.map(|node| ui.tree.style(node).unwrap());
    assert_eq!(ui.tree.focused(), None);
    for style in &resting {
        assert!(style.border_color.r > style.border_color.g);
        assert!(style.border_color.a > 0.7);
        assert_eq!(style.decoration.as_ref().map_or(0.0, |d| d.ring_width), 0.0);
    }
    let tolerance = GoldenTolerance {
        max_channel_delta: 4,
        max_differing_pixels: 1350,
    };
    assert_gpu_and_cpu_parity("dynamic_app_unfocused_validation", &mut ui, tolerance);
    for (node, rest) in nodes.into_iter().zip(resting) {
        key_down(&mut ui, KeyCode::Tab);
        ui.pump(Duration::ZERO).unwrap();
        assert_eq!(ui.tree.focused(), Some(node));
        let focused = ui.tree.style(node).unwrap();
        assert_ne!(focused.border_color, rest.border_color);
        let ring = focused.decoration.unwrap();
        assert!(ring.ring_width >= 2.0 && ring.ring_color.r > ring.ring_color.g);
    }
    assert_gpu_and_cpu_parity("dynamic_app_focused_validation", &mut ui, tolerance);
}

#[test]
fn app_tabs_keep_pending_paint_separate_from_selection() {
    let source = r#"@fret(1)
import "@fret-ui/app/themes/dark.fret"
import "@fret-ui/app/components/tabs.fret"
action select(RowKey)
export template Scene {
    Tabs(selected: "a", items: [{ id: "a", label: "Accepted" }, { id: "b", label: "Pending" }]) {
        on change(key) => emit select(key)
    }
}
"#;
    let mut ui = mount_dynamic_scene(source, [320, 120], 1.0, Direction::Ltr, |_| {});
    let [accepted, next] = Finder::Key("tab").find(&ui.snapshot()).try_into().unwrap();
    let idle = ui.tree.style(next).unwrap().border_color;
    let root = ui.root();
    assert!(
        ui.base
            .handle(
                &mut ui.tree,
                &mut ui.store,
                root,
                ControlInput {
                    target: next,
                    seat: SeatId::PRIMARY,
                    source: ChangeSource::Keyboard,
                    event: ControlEvent::Preview(UiValue::from("b")),
                }
            )
            .is_some()
    );
    ui.pump(Duration::ZERO).unwrap();
    assert_eq!(ui.tree.state_attr(accepted, "data-state"), Some("selected"));
    assert_eq!(ui.tree.state_attr(next, "data-state"), Some("pending"));
    let pending = ui.tree.style(next).unwrap();
    assert_ne!(pending.border_color, idle);
    assert_eq!(
        pending.decoration.unwrap().border_style,
        BorderStyle::Dashed
    );
}

#[test]
fn studio_outliner_dims_selection_when_focus_leaves_the_tree() {
    let source = r#"@fret(1)
import "@fret-ui/studio/themes/dark.fret"
import "@fret-ui/studio/components/tree_outliner.fret"
export template Scene {
    state selection: Value = "camera"
    col {
        width: 320px
        height: 180px
        bg: $(surface.base)
        TreeOutliner(selection_mode: "single", selection <=> selection)
        button { key: "outside"; label: "Outside" }
    }
}
"#;
    let mut ui = mount_dynamic_scene(source, [320, 180], 1.0, Direction::Ltr, |_| {});
    let root = ui.root();
    let outline = find(&ui, Finder::Key("outline"));
    let control = ui.base.control(outline).unwrap();
    ui.with_mount(|tree, store, base, mount| {
        base.set_tree_view_skin(
            tree,
            store,
            mount,
            control,
            TreeViewSkin::new(Arc::clone(mount.module()), "TreeOutlinerRow", 8),
        )
        .unwrap();
        base.set_tree_view_rows(
            tree,
            store,
            control,
            [
                TreeRow::new("camera", "Camera"),
                TreeRow::new("light", "Light"),
            ],
        )
        .unwrap();
    })
    .unwrap();
    ui.pump(Duration::ZERO).unwrap();
    let row = find(
        &ui,
        Finder::Label("Camera").and(Finder::Role(SemanticsRole::TreeItem)),
    );
    assert!(ui.tree.set_focus_in(root, outline));
    ui.pump(Duration::ZERO).unwrap();
    assert_eq!(ui.tree.state_attr(row, "data-active"), Some("true"));
    let header = find(&ui, Finder::Key("header"));
    assert!(
        ui.tree
            .state_attr(header, "data-visual-focus-within")
            .is_some()
    );
    let focused_header = ui.tree.style(header).unwrap().border_color;

    assert!(ui.tree.set_accessibility_focus(root, row));
    ui.pump(Duration::ZERO).unwrap();
    assert_eq!(ui.tree.focused(), Some(row));
    let focused = ui.tree.style(row).unwrap();
    let outside = find(&ui, Finder::Key("outside"));
    assert!(ui.tree.set_focus_in(root, outside));
    ui.pump(Duration::ZERO).unwrap();
    assert_eq!(ui.tree.state_attr(header, "data-visual-focus-within"), None);
    assert_ne!(ui.tree.style(header).unwrap().border_color, focused_header);
    assert!(ui.tree.pseudo_state(row).contains(PseudoState::SELECTED));
    assert_eq!(ui.tree.state_attr(row, "data-active"), Some("true"));
    let unfocused = ui.tree.style(row).unwrap();
    assert_ne!(focused.background, unfocused.background);
    assert_eq!(unfocused.decoration.map_or(0.0, |d| d.ring_width), 0.0);
    assert_gpu_and_cpu_parity(
        "dynamic_studio_unfocused_outliner",
        &mut ui,
        GoldenTolerance {
            max_channel_delta: 4,
            max_differing_pixels: 1000,
        },
    );
}

#[test]
fn studio_asset_tiles_show_capture_and_drop_feedback() {
    let source = r#"@fret(1)
import "@fret-ui/studio/themes/dark.fret"
import "@fret-ui/studio/components/asset_grid.fret"
extern readonly rejected: Bool
export template Scene {
    state selected: Value = "atlas"
    col {
        width: 360px
        height: 156px
        bg: $(surface.base)
        AssetGrid(virtualized: true, selection <=> selected, view_height: 112, content_height: 96) {
            slot default {
                row {
                    gap: $(space.sm)
                    AssetTile(label: "Atlas", asset_key: "atlas", draggable: true, drag_kind: 17, drag_handle: 1) {
                        root { width: 100px; height: 80px }
                    }
                    AssetTile(label: "River", asset_key: "river", drop_rejected: rejected) {
                        root { width: 100px; height: 80px }
                    }
                    AssetTile(label: "Forest", asset_key: "forest") {
                        root { width: 100px; height: 80px }
                    }
                }
            }
        }
    }
}
"#;
    let mut ui = mount_dynamic_scene(source, [360, 156], 1.0, Direction::Ltr, |_| {});
    let tiles = ["Atlas", "River", "Forest"].map(|label| {
        find(
            &ui,
            Finder::Label(label).and(Finder::Role(SemanticsRole::Option)),
        )
    });
    let [source, rejected, destination] = tiles;
    let accept = fret_core::input::DropTarget::new(fret_core::input::DragKindId(17));
    ui.tree.set_drop_target(destination, Some(accept));
    let list = find(&ui, Finder::Key("assets-listbox"));
    assert!(ui.tree.set_focus_in(ui.root(), list));
    ui.dispatch(InputEvent::KeyDown {
        stroke: KeyStroke::logical(KeyCode::Home, Modifiers::default()),
        repeat: false,
    });
    ui.pump(Duration::ZERO).unwrap();
    assert_eq!(ui.tree.state_attr(source, "data-active"), Some("true"));
    assert!(
        !ui.tree
            .pseudo_state(source)
            .contains(PseudoState::FOCUS_VISIBLE)
    );
    let active = ui.tree.style(source).unwrap();
    let inset = active
        .decoration
        .unwrap()
        .shadows
        .into_iter()
        .find(|shadow| shadow.inset)
        .unwrap();
    assert_eq!(inset.spread, 1.0);

    mouse(&mut ui, PointerPhase::Move([0.0; 2]), source);
    mouse(&mut ui, PointerPhase::Down(PointerButton::Primary), source);
    mouse(&mut ui, PointerPhase::Move([108.0, 0.0]), rejected);
    let path = ui.store.path("rejected");
    assert!(ui.store.set(path, UiValue::Bool(true)));
    ui.pump(Duration::ZERO).unwrap();
    assert!(ui.tree.drag_session().is_some());
    let border = |ui: &FretTester, id| {
        ui.tree
            .style(id)
            .unwrap()
            .decoration
            .map_or(BorderStyle::Solid, |decoration| decoration.border_style)
    };
    assert_eq!(border(&ui, source), BorderStyle::Dashed);
    assert_eq!(border(&ui, rejected), BorderStyle::Dashed);
    assert!(
        !ui.tree
            .pseudo_state(rejected)
            .contains(PseudoState::DRAG_OVER)
    );

    mouse(&mut ui, PointerPhase::Move([108.0, 0.0]), destination);
    assert!(ui.store.set(path, UiValue::Bool(false)));
    ui.pump(Duration::ZERO).unwrap();
    assert!(
        ui.tree
            .pseudo_state(destination)
            .contains(PseudoState::DRAG_OVER)
    );
    let accepted = ui.tree.style(destination).unwrap().background;
    assert_eq!(border(&ui, rejected), BorderStyle::Solid);
    assert_ne!(accepted, ui.tree.style(rejected).unwrap().background);
    assert_gpu_and_cpu_parity(
        "dynamic_studio_asset_drop",
        &mut ui,
        GoldenTolerance {
            max_channel_delta: 4,
            max_differing_pixels: 1000,
        },
    );
    ui.dispatch(InputEvent::PointerCancel {
        id: PointerId::Mouse,
    });
    ui.pump(Duration::ZERO).unwrap();
    assert_eq!(border(&ui, source), BorderStyle::Solid);
    assert!(
        !ui.tree
            .pseudo_state(destination)
            .contains(PseudoState::DRAG_OVER)
    );
}

#[test]
fn app_tooltip_reopens_from_its_in_flight_exit_opacity() {
    let source = r#"@fret(1)
import "@fret-ui/app/themes/dark.fret"
import "@fret-ui/app/components/tooltip.fret"
export template Scene {
    col {
        width: 100%
        height: 100%
        padding: $(space.lg)
        bg: $(surface.base)
        Tooltip(message: "Inspect the source", delay: 0ms)
    }
}
"#;
    let mut ui = mount_dynamic_scene(source, [320, 200], 1.0, Direction::Ltr, |env| {
        env.reduced_motion = Some(false);
    });
    let trigger = find(&ui, Finder::Key("tooltip_trigger"));
    let controller = ui.base.control(find(&ui, Finder::Key("tooltip"))).unwrap();
    let panel = ui
        .base
        .state(controller)
        .unwrap()
        .part(PartId("content"))
        .unwrap();
    mouse(&mut ui, PointerPhase::Move([0.0; 2]), trigger);
    ui.pump(Duration::ZERO).unwrap();
    ui.pump(Duration::from_millis(120)).unwrap();
    assert!(ui.tree.layers().contains(panel));
    ui.dispatch(PointerPhase::Move([0.0; 2]).at(PointerId::Mouse, [310.0, 190.0]));
    ui.pump(Duration::ZERO).unwrap();
    ui.pump(Duration::from_millis(35)).unwrap();
    let exiting = ui
        .tree
        .motion_sample(panel, MotionProperty::Opacity)
        .expect("retained exit opacity")[0];
    assert!(
        (0.0..1.0).contains(&exiting) && exiting > 0.0,
        "opacity during exit: {exiting}"
    );
    mouse(&mut ui, PointerPhase::Move([0.0; 2]), trigger);
    ui.pump(Duration::ZERO).unwrap();
    let reopened = ui
        .tree
        .motion_sample(panel, MotionProperty::Opacity)
        .expect("reopen opacity")[0];
    assert!(
        (reopened - exiting).abs() < 0.01,
        "opacity snapped from {exiting} to {reopened}"
    );
    ui.pump(Duration::from_millis(120)).unwrap();
    assert!(ui.tree.layers().contains(panel));
    assert_eq!(ui.tree.style(panel).unwrap().opacity, 1.0);
}

#[test]
fn gpu_dynamic_game_hud_combat_and_confirmation() {
    let source = r#"@fret(1)
import "@fret-ui/game/tokens.fret"
import "@fret-ui/game/components/aura_strip.fret"
import "@fret-ui/game/components/cast_bar.fret"
import "@fret-ui/game/components/combat_vitals.fret"
import "@fret-ui/hud/hold_action.fret"
import "@fret-ui/hud/hotbar.fret"
import "@fret-ui/hud/radial_wheel.fret"
theme high_contrast @theme(contrast: true) { import "@fret-ui/game/themes/high_contrast.fret" }
extern readonly hold_progress: Number
action extract()
action use_slot(RowKey)

export template Scene {
    col {
        width: 100%
        height: 100%
        padding: $(hud.space-lg)
        gap: $(hud.space-lg)
        bg: $(hud.curtain)
        row {
            gap: $(hud.space-lg)
            align-items: "start"
            col {
                width: $(hud.menu-width)
                gap: $(hud.space-md)
                HoldAction(label: "Hold to extract", hold_ms: 300, progress: hold_progress) {
                    on press => emit extract()
                }
                Hotbar(slots: [
                    { id: "dash", label: "Dash", cooldown: 0.65, binding: "X" },
                    { id: "ward", label: "Ward", insufficient_resource: true, binding: "Y" },
                    { id: "recall", label: "Recall", disabled: true, binding: "B" },
                    { id: "tonic", label: "Tonic", binding: "A" },
                ], current: "tonic") {
                    on activate(id) => emit use_slot(id)
                }
                VitalBar(current: 0.2, shield: 0.45, segmented: true, readout: "20 / 100")
                AuraStrip(effects: [
                    { id: "haste", label: "Haste", stacks: 3, remaining_seconds: 1.2, expiring: true },
                    { id: "guard", label: "Guard", remaining_seconds: 0 },
                ])
            }
            RadialWheel(value: "ping", items: [
                { id: "ping", label: "Ping" },
                { id: "regroup", label: "Regroup" },
                { id: "resupply", label: "Resupply", disabled: true },
                { id: "mark", label: "Mark" },
            ])
        }
        row {
            gap: $(hud.space-md)
            CastBar(spell: "Recall", status: Interrupted, progress: 0.47) {
                root { flex-grow: 1; width: 0px; min-width: 0px }
            }
            CastBar(spell: "Blink", status: Failed, progress: 0.3) {
                root { flex-grow: 1; width: 0px; min-width: 0px }
            }
            CastBar(spell: "Beacon", status: Completed, progress: 0.93) {
                root { flex-grow: 1; width: 0px; min-width: 0px }
            }
        }
    }
}
"#;
    const SIZE: [u32; 2] = [690, 460];
    let mut ui = mount_dynamic_scene(source, SIZE, 1.0, Direction::Ltr, |env| {
        env.high_contrast = true;
    });
    for label in [
        "Dash, Cooldown",
        "Ward, Insufficient resource",
        "Recall, Disabled",
    ] {
        let id = find(
            &ui,
            Finder::Label(label).and(Finder::Role(SemanticsRole::Button)),
        );
        assert!(ui.tree.pseudo_state(id).contains(PseudoState::DISABLED));
        mouse(&mut ui, PointerPhase::Down(PointerButton::Primary), id);
        mouse(&mut ui, PointerPhase::Up(PointerButton::Primary), id);
        assert!(ui.take_output().actions.is_empty());
    }
    ui.click(
        &Finder::Label("Tonic").and(Finder::Role(SemanticsRole::Button)),
        true,
    )
    .unwrap();
    assert!(ui.take_output().actions.iter().any(|action| matches!(
        action,
        UiAction::Trigger { payload: Some(payload), .. } if payload.as_str() == Some("tonic")
    )));
    let disabled = find(&ui, Finder::Label("Resupply"));
    let enabled = find(&ui, Finder::Label("Regroup"));
    let disabled = ui.tree.style(disabled).unwrap();
    let enabled = ui.tree.style(enabled).unwrap();
    assert_eq!(disabled.opacity, 1.0);
    assert_ne!(disabled.background, enabled.background);
    assert_eq!(
        disabled.decoration.unwrap().border_style,
        BorderStyle::Dashed
    );

    let vital =
        || Finder::Label("Health, Critical").and(Finder::Role(SemanticsRole::ProgressIndicator));
    let health = find(&ui, vital());
    assert_eq!(
        ui.tree
            .semantic_node(health)
            .unwrap()
            .numeric
            .unwrap()
            .value,
        20.0
    );
    let shields = Finder::Key("vital-shield")
        .within(vital())
        .find(&ui.snapshot());
    assert_eq!(shields.len(), 4);
    for (shield, ratio) in shields.into_iter().zip([1.0, 0.8, 0.0, 0.0]) {
        let segment = ui.tree.parent(shield).unwrap();
        let style = ui.tree.style(segment).unwrap();
        assert_eq!(style.decoration.unwrap().border_style, BorderStyle::Dashed);
        let width = ui
            .tree
            .visual_bounds(shield)
            .map_or(0.0, |bounds| bounds.width);
        let full_width = ui.tree.local_bounds(shield).unwrap().width;
        assert!(full_width > 0.0 && (width / full_width - ratio).abs() < 0.02);
    }

    let cast_tracks = ["Recall, Interrupted", "Blink, Failed", "Beacon, Completed"].map(|label| {
        let cast = find(&ui, Finder::Label(label));
        let [_, track, _] = ui.tree.children(cast).try_into().unwrap();
        let [fill] = ui.tree.children(track).try_into().unwrap();
        (track, fill)
    });
    let cast_colors = cast_tracks.map(|(_, fill)| ui.tree.style(fill).unwrap().background);
    assert_ne!(cast_colors[0], cast_colors[1]);
    assert_ne!(cast_colors[1], cast_colors[2]);
    assert_ne!(cast_colors[0], cast_colors[2]);
    let (track, fill) = cast_tracks[2];
    assert!(
        (ui.tree.visual_bounds(fill).unwrap().width - ui.tree.visual_bounds(track).unwrap().width)
            .abs()
            < 0.01
    );

    let expiring = find(
        &ui,
        Finder::Label("Buff: Haste, 3 stacks, 1.2 seconds remaining, Expiring"),
    );
    let expired = find(
        &ui,
        Finder::Label("Buff: Guard, 1 stack, 0.0 seconds remaining, Expired"),
    );
    let expiring = ui.tree.style(expiring).unwrap();
    let expired = ui.tree.style(expired).unwrap();
    assert_ne!(expiring.border_color, expired.border_color);
    assert_eq!(
        expired.decoration.unwrap().border_style,
        BorderStyle::Dashed
    );

    let hold = find(&ui, Finder::Key("hold-trigger"));
    let progress_path = ui.store.path("hold_progress");
    let sample_progress = |ui: &mut FretTester| {
        let fraction = ui
            .tree
            .state_attr(hold, "data-progress")
            .unwrap()
            .parse::<f64>()
            .unwrap();
        let _ = ui.store.set(progress_path, fraction.into());
        ui.pump(Duration::ZERO).unwrap();
        fraction
    };
    let root = ui.root();
    assert!(ui.tree.set_focus_in(root, hold));
    key_down(&mut ui, KeyCode::Enter);
    for _ in 0..4 {
        ui.pump(Duration::from_millis(50)).unwrap();
    }
    let held = sample_progress(&mut ui);
    assert!((0.5..0.8).contains(&held));
    assert_eq!(ui.tree.state_attr(hold, "data-state"), Some("holding"));
    let fill = ui.tree.style(hold).unwrap().decoration.unwrap().gradient;
    ui.dispatch(InputEvent::KeyUp {
        stroke: KeyStroke::logical(KeyCode::Enter, Modifiers::default()),
    });
    ui.pump(Duration::from_millis(50)).unwrap();
    let decayed = sample_progress(&mut ui);
    assert!(decayed > 0.0 && decayed < held);
    assert_ne!(
        fill,
        ui.tree.style(hold).unwrap().decoration.unwrap().gradient
    );
    let tolerance = GoldenTolerance {
        max_channel_delta: 4,
        max_differing_pixels: 1800,
    };
    let holding = assert_gpu_and_cpu_parity("dynamic_game_hud_holding", &mut ui, tolerance);
    assert_eq!(holding.size(), SIZE);

    let confirm = InputEvent::Confirm {
        seat: SeatId::PRIMARY,
        device: ActiveInputDevice::Gamepad,
    };
    ui.dispatch(confirm.clone());
    for _ in 0..6 {
        ui.pump(Duration::from_millis(50)).unwrap();
    }
    assert_eq!(sample_progress(&mut ui), 1.0);
    assert_eq!(ui.tree.state_attr(hold, "data-state"), Some("ready"));
    assert!(ui.take_output().actions.is_empty());
    assert!(
        ui.tree
            .semantic_node(hold)
            .unwrap()
            .label
            .unwrap()
            .starts_with("Confirm again")
    );
    let ready = assert_gpu_and_cpu_parity("dynamic_game_hud_ready", &mut ui, tolerance);
    assert_ne!(holding.bytes(), ready.bytes());
    ui.dispatch(confirm);
    let actions = ui.take_output().actions;
    assert!(
        matches!(actions.as_slice(), [UiAction::Trigger { action, .. }]
        if ui.store.action_interner().resolve(*action) == Some("extract"))
    );
}

fn assert_gpu_and_cpu_parity(
    name: &str,
    ui: &mut FretTester,
    tolerance: GoldenTolerance,
) -> RgbaImage {
    ui.pump(Duration::ZERO).unwrap();
    let cpu = CpuGoldenRenderer::default().capture(ui).unwrap();
    let gpu = GoldenRenderer::new()
        .unwrap()
        .capture(ui, cpu.image.size())
        .unwrap();
    maybe_save_artifact(name, &gpu.image);
    gpu.assert_cpu_parity(name, &cpu, tolerance).unwrap();
    gpu.image
}

#[test]
fn gpu_dynamic_select_collision_flip_and_focus_ring() {
    let source = r#"@fret(1)
import "@fret-ui/app/themes/dark.fret"
import "@fret-ui/app/components/select.fret" as selects

export template Scene {
    state selected: RowKey? = "vulkan"
    state open: Bool? = false
    col {
        width: 320px
        height: 220px
        bg: $(surface.base)
        padding: 16px
        box { height: 136px; flex-shrink: 0 }
        selects::Select(
            label: "Render Backend",
            items: ["vulkan", "metal", "dx12", "webgpu"],
            value <=> selected,
            open <=> open,
        ) {
            root {
                width: 240px
            }
        }
    }
}
"#;
    let mut ui = mount_dynamic_scene(source, [320, 220], 1.0, Direction::Ltr, |_| {});
    let root = ui.root();
    let resting_draw = ui.draw_list().clone();
    let _ = ui.dispatch(InputEvent::WindowFocus(true));
    let _ = ui.dispatch(InputEvent::KeyDown {
        stroke: KeyStroke::logical(KeyCode::Tab, Modifiers::default()),
        repeat: false,
    });
    ui.pump(Duration::ZERO).unwrap();
    let focused_draw = ui.draw_list().clone();

    let focus_finding = inspect_drawlist_focus(
        &ui.tree,
        root,
        Rect::new(0.0, 0.0, 320.0, 220.0),
        &resting_draw,
        &focused_draw,
        &PaintCache::new(),
        Color::from_srgb8(18, 18, 18, 255),
    )
    .expect("focused Select trigger must produce focus oracle finding");
    assert_eq!(
        focus_finding.verdict,
        OracleVerdict::Pass,
        "focused Select trigger must have visible focus ring: {focus_finding:?}",
    );
    assert_eq!(focus_finding.status, OracleStatus::Enforced);

    // Open Select via Space near bottom edge so the popup flips upward inside viewport.
    let trigger = ui.tree.focused().expect("Select trigger must be focused");
    let trigger_bounds = ui.tree.visual_bounds(trigger).expect("trigger bounds");
    let _ = ui.dispatch(InputEvent::KeyDown {
        stroke: KeyStroke::logical(KeyCode::Space, Modifiers::default()),
        repeat: false,
    });
    let _ = ui.dispatch(InputEvent::KeyUp {
        stroke: KeyStroke::logical(KeyCode::Space, Modifiers::default()),
    });
    ui.pump(Duration::from_millis(16)).unwrap();

    let layers: Vec<_> = ui.tree.layers().paint_order_in(root).collect();
    assert!(
        !layers.is_empty(),
        "Select popup layer must open on keyboard activation"
    );
    let popup_bounds = ui.tree.visual_bounds(layers[0].root).expect("popup bounds");
    assert!(
        popup_bounds.y >= 0.0 && popup_bounds.y + popup_bounds.height <= 220.5,
        "flipped Select popup must stay inside viewport: {popup_bounds:?}",
    );
    assert!(
        popup_bounds.y + popup_bounds.height <= trigger_bounds.y + 4.0,
        "Select anchored near bottom must flip above trigger: popup={popup_bounds:?} trigger={trigger_bounds:?}",
    );

    let image = assert_gpu_and_cpu_parity(
        "dynamic_select_flip_and_focus",
        &mut ui,
        GoldenTolerance {
            max_channel_delta: 4,
            max_differing_pixels: 900,
        },
    );
    assert_eq!(image.size(), [320, 220]);
}

#[test]
fn gpu_dynamic_studio_mixed_and_validation_error() {
    let studio_source = r#"@fret(1)
import "@fret-ui/studio/themes/dark.fret"
import "@fret-ui/studio/components/scrub_number.fret" as scrub

export template Scene {
    state mixed_x: Number? = null
    state active_y: Number? = 42.5
    state active_z: Number? = -18.0
    col {
        width: 420px
        height: 110px
        bg: $(surface.base)
        padding: 16px
        gap: 12px
        text {
            value: "Transform (3 Selected — Mixed X)"
            color: $(text.secondary)
            font-size: 12px
        }
        row {
            width: 100%
            gap: 8px
            scrub::ScrubNumber(
                target <=> mixed_x,
                label: "X",
                axis: "x",
                accessible_name: "Position X",
                min: -100,
                max: 100,
                grow: 1,
            )
            scrub::ScrubNumber(
                target <=> active_y,
                label: "Y",
                axis: "y",
                accessible_name: "Position Y",
                min: -100,
                max: 100,
                grow: 1,
            )
            scrub::ScrubNumber(
                target <=> active_z,
                label: "Z",
                axis: "z",
                accessible_name: "Position Z",
                min: -100,
                max: 100,
                grow: 1,
            )
        }
    }
}
"#;
    let mut studio = mount_dynamic_scene(studio_source, [420, 110], 1.0, Direction::Ltr, |_| {});
    let _ = studio.dispatch(InputEvent::WindowFocus(true));
    let _ = studio.dispatch(InputEvent::KeyDown {
        stroke: KeyStroke::logical(KeyCode::Tab, Modifiers::default()),
        repeat: false,
    });
    studio.pump(Duration::ZERO).unwrap();

    let studio_img = assert_gpu_and_cpu_parity(
        "dynamic_studio_mixed_xyz",
        &mut studio,
        GoldenTolerance {
            max_channel_delta: 4,
            max_differing_pixels: 950,
        },
    );
    assert_eq!(studio_img.size(), [420, 110]);

    let error_source = r#"@fret(1)
import "@fret-ui/app/themes/dark.fret"
import "@fret-ui/app/components/field.fret" as fields

export template Scene {
    state bad_name: String = "!!"
    col {
        width: 360px
        height: 120px
        bg: $(surface.base)
        padding: 16px
        fields::Input(
            label: "Asset Slug",
            value <=> bad_name,
            error: "Only lowercase letters, digits, and dashes are allowed",
            required: true,
        )
    }
}
"#;
    let mut err_ui = mount_dynamic_scene(error_source, [360, 120], 1.0, Direction::Ltr, |_| {});
    let _ = err_ui.dispatch(InputEvent::WindowFocus(true));
    let _ = err_ui.dispatch(InputEvent::KeyDown {
        stroke: KeyStroke::logical(KeyCode::Tab, Modifiers::default()),
        repeat: false,
    });
    err_ui.pump(Duration::ZERO).unwrap();

    let err_img = assert_gpu_and_cpu_parity(
        "dynamic_field_validation_error",
        &mut err_ui,
        GoldenTolerance {
            max_channel_delta: 4,
            max_differing_pixels: 950,
        },
    );
    assert_eq!(err_img.size(), [360, 120]);
}

#[test]
fn gpu_dynamic_rtl_tabs_and_slider() {
    let source = r#"@fret(1)
import "@fret-ui/app/themes/dark.fret"
import "@fret-ui/app/components/tabs.fret" as tabs
import "@fret-ui/app/components/slider.fret" as sliders

export template Scene {
    state active_tab: RowKey? = "first"
    state volume: Number = 72
    col {
        width: 340px
        height: 160px
        direction: "rtl"
        bg: $(surface.base)
        padding: 16px
        gap: 14px
        tabs::Tabs(
            selected <=> active_tab,
            items: [
                { id: "first", label: "General", content: "RTL Tab 1" },
                { id: "second", label: "Display", content: "RTL Tab 2" },
                { id: "third", label: "Audio", content: "RTL Tab 3" },
            ],
        )
        sliders::Slider(
            label: "Output Gain",
            value <=> volume,
            min: 0,
            max: 100,
            step: 1,
        )
    }
}
"#;
    let mut ui = mount_dynamic_scene(source, [340, 160], 1.0, Direction::Rtl, |_| {});
    ui.pump(Duration::ZERO).unwrap();

    let image = assert_gpu_and_cpu_parity(
        "dynamic_rtl_tabs_and_slider",
        &mut ui,
        GoldenTolerance {
            max_channel_delta: 4,
            max_differing_pixels: 850,
        },
    );
    assert_eq!(image.size(), [340, 160]);
}

#[test]
fn gpu_dynamic_high_contrast_and_2x_text_scale() {
    let source = r#"@fret(1)
import "@fret-ui/app/themes/dark.fret"
import "@fret-ui/app/components/button.fret" as buttons
import "@fret-ui/app/components/switch.fret" as switches
import "@fret-ui/app/components/badge.fret" as badges

export template Scene {
    state enabled: Bool = true
    col {
        width: 420px
        height: 180px
        bg: $(surface.base)
        padding: 16px
        gap: 12px
        row {
            gap: 10px
            align-items: "center"
            buttons::Button(label: "Confirm", variant: Solid)
            badges::Badge(label: "Ready", tone: Success)
        }
        switches::Switch(checked <=> enabled, label: "High Contrast Mode")
    }
}
"#;
    let mut ui = mount_dynamic_scene(source, [420, 180], 1.0, Direction::Ltr, |env| {
        *env = env.with_font_scale(2.0);
        env.high_contrast = true;
    });
    let _ = ui.dispatch(InputEvent::WindowFocus(true));
    let _ = ui.dispatch(InputEvent::KeyDown {
        stroke: KeyStroke::logical(KeyCode::Tab, Modifiers::default()),
        repeat: false,
    });
    ui.pump(Duration::ZERO).unwrap();

    let image = assert_gpu_and_cpu_parity(
        "dynamic_high_contrast_2x_text",
        &mut ui,
        GoldenTolerance {
            max_channel_delta: 4,
            max_differing_pixels: 1200,
        },
    );
    assert_eq!(image.size(), [420, 180]);
}

#[test]
fn gpu_dynamic_150_fractional_dpi_controls() {
    let source = r#"@fret(1)
import "@fret-ui/app/themes/light.fret"
import "@fret-ui/app/components/button.fret" as buttons
import "@fret-ui/app/components/checkbox.fret" as checks
import "@fret-ui/app/components/badge.fret" as badges
import "@fret-ui/app/components/field.fret" as fields

export template Scene {
    state checked: Bool = true
    state query: String = "fret-wgpu"
    col {
        width: 320px
        height: 192px
        bg: $(surface.base)
        padding: 14px
        gap: 10px
        row {
            width: 100%
            gap: 8px
            align-items: "center"
            buttons::Button(label: "Build", variant: Solid)
            buttons::Button(label: "Cancel", variant: Outline)
            badges::Badge(label: "150% DPI", tone: Info)
        }
        checks::Checkbox(checked <=> checked, label: "Enable pixel snapping")
        fields::Input(label: "Target Crate", value <=> query)
    }
}
"#;
    let mut ui = mount_dynamic_scene(source, [320, 192], 1.5, Direction::Ltr, |_| {});
    ui.pump(Duration::ZERO).unwrap();

    let image = assert_gpu_and_cpu_parity(
        "dynamic_150_fractional_dpi",
        &mut ui,
        GoldenTolerance {
            max_channel_delta: 4,
            max_differing_pixels: 1800,
        },
    );
    assert_eq!(image.size(), [480, 288]);
}
