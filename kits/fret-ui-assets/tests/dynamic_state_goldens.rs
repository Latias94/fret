#![cfg(feature = "registry-goldens")]

use std::{
    env,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use fret_base::{ControlEvent, ControlInput, PartId, TreeRow};
use fret_core::{
    ActiveInputDevice, ChangeSource, InputEvent, KeyCode, KeyStroke, Modifiers, NavDirection,
    NodeId, PointerButton, PointerId, PseudoState, SeatId, UiAction, UiTree, UiValue,
    behaviors::MotionProperty,
    input::PointerPhase,
    layout::{Direction, ViewportMetrics},
    paint::{PaintCache, PaintOverlay, PaintOverlayContext, extract_draw_list_with_overlay},
    semantics::SemanticsRole,
    text::Blob,
};
use fret_data::{
    DataStore, SurfaceEnvironment,
    patch::{EnvironmentScope, MountOptions},
};
use fret_render::{BorderStyle, Color, DrawCmd, DrawList, Rect};
use fret_test::{
    Finder, FretTester,
    golden::{CpuGoldenRenderer, GoldenRenderer, GoldenTolerance, RgbaImage},
};
use fret_tooling::{
    oracle::{OracleStatus, OracleVerdict, inspect_drawlist_focus},
    standard_tags,
};

#[path = "fixtures/inspector_color.rs"]
mod inspector_color;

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
    mount_dynamic_scene_with_store(
        source,
        viewport,
        dpi,
        direction,
        DataStore::new(),
        configure_env,
    )
}

fn mount_dynamic_scene_with_store(
    source: &str,
    viewport: [u32; 2],
    dpi: f32,
    direction: Direction,
    mut store: DataStore,
    configure_env: impl FnOnce(&mut SurfaceEnvironment),
) -> FretTester {
    let blueprint = crate::package_fixtures::fixture(source);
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
            "CommandPalette(open <=> open, items: [{ id: 1, label: \"Align\" }])"
        } else {
            "CommandPalette(open <=> open, query <=> query, commands: [{ id: 1, label: \"Align\" }])"
        };
        for theme in ["light", "dark", "high_contrast"] {
            let (theme_name, tokens, base_theme) = if registry == "studio" {
                (format!("studio_{theme}"), "StudioTokens", "dark")
            } else {
                (theme.to_owned(), "AppTokens", "light")
            };
            let source = format!(
                r#"@fret(1)
import {{ {theme_name} }} from "@fret_ui/{registry}/themes/{theme}.fret"
import {{ {tokens} }} from "@fret_ui/{registry}/themes/{base_theme}.fret"
import "@fret_ui/{registry}/components/command_palette.fret"
export component Scene() {{
    state open: Bool = true
    {query}
    col(w: 100%, h: 100%, bg: ${tokens}.surface.base) @theme(apply: {theme_name}) {{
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

import { AppTokens } from "@fret_ui/app/themes/light.fret"
import { dark } from "@fret_ui/app/themes/dark.fret"

import { SegmentedControl } from "@fret_ui/app/components/segmented_control.fret"

import { Slider } from "@fret_ui/app/components/slider.fret"

import { Switch } from "@fret_ui/app/components/switch.fret"

import { Toggle } from "@fret_ui/app/components/toggle.fret"

export component Scene() {
    state writing: Bool = true
    state pinned: Bool = true
    state segment: RowKey? = 1u64
    state gain: Number = 60
    col(w: 100%, h: 100%, pad: $AppTokens.space.lg, gap: $AppTokens.space.md, bg: $AppTokens.surface.base) {
        Switch(checked <=> writing, label: "Write", aria_invalid: true)
        Toggle(checked <=> pinned, label: "Pin", aria_invalid: true)
        SegmentedControl(
            items: [{ id: 1u64, label: "Summary" }],
            selected <=> segment,
            aria_invalid: true,
        )
        Slider(value <=> gain, label: "Gain", aria_invalid: true)
    }
}
"#;
    let mut ui = mount_dynamic_scene(source, [360, 240], 1.0, Direction::Ltr, |_| {});
    let nodes = [
        find(
            &ui,
            Finder::Label("Write").and(Finder::Role(SemanticsRole::Switch)),
        ),
        find(
            &ui,
            Finder::Label("Pin").and(Finder::Role(SemanticsRole::Button)),
        ),
        find(
            &ui,
            Finder::Label("Summary").and(Finder::Role(SemanticsRole::RadioButton)),
        ),
        find(&ui, Finder::Key("slider_thumb")),
    ];
    let resting = nodes.map(|node| ui.tree.style(node).unwrap());
    assert_eq!(ui.tree.focused(), None);
    for style in &resting {
        assert!(
            style.border_width > 0.0
                || style
                    .border_width_overrides
                    .into_iter()
                    .flatten()
                    .any(|w| w > 0.0),
            "invalid resting control must render a visible border"
        );
        assert!(style.border_color.r > style.border_color.g);
        assert!(style.border_color.a > 0.7);
        assert_eq!(style.decoration.as_ref().map_or(0.0, |d| d.ring_width), 0.0);
    }
    let tolerance = GoldenTolerance {
        max_channel_delta: 4,
        max_differing_pixels: 1350,
    };
    assert_gpu_and_cpu_parity("dynamic_app_unfocused_validation", &mut ui, tolerance);
    for node in nodes {
        key_down(&mut ui, KeyCode::Tab);
        ui.pump(Duration::ZERO).unwrap();
        assert_eq!(ui.tree.focused(), Some(node));
        let focused = ui.tree.style(node).unwrap();
        assert!(
            focused.border_width > 0.0
                || focused
                    .border_width_overrides
                    .into_iter()
                    .flatten()
                    .any(|w| w > 0.0)
        );
        assert!(focused.border_color.r > focused.border_color.g && focused.border_color.a > 0.7);
        let ring = focused.decoration.unwrap();
        assert!(ring.ring_width >= 2.0 && ring.ring_color.r > ring.ring_color.g);
    }
    assert_gpu_and_cpu_parity("dynamic_app_focused_validation", &mut ui, tolerance);
}

#[test]
fn app_tabs_keep_pending_paint_separate_from_selection() {
    let source = r#"@fret(1)

import { AppTokens } from "@fret_ui/app/themes/light.fret"
import { dark } from "@fret_ui/app/themes/dark.fret"

import { Tabs } from "@fret_ui/app/components/tabs.fret"

extern selected_tab: RowKey? = "selected_tab"

action select(RowKey)

export component Scene() {
    Tabs(selected <=> selected_tab, items: [{ id: 1u64, label: "Accepted" }, { id: 2u64, label: "Pending" }]) {
        on change(key) => emit select(key)
    }
}
"#;
    let mut store = DataStore::new();
    let tab_path = store.path("selected_tab");
    assert!(store.set(tab_path, UiValue::U64(1)));
    let mut ui =
        mount_dynamic_scene_with_store(source, [320, 120], 1.0, Direction::Ltr, store, |_| {});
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
                    event: ControlEvent::Preview(UiValue::U64(2)),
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

import { StudioTokens } from "@fret_ui/studio/themes/dark.fret"

import { TreeOutliner } from "@fret_ui/studio/components/tree_outliner.fret"

export component Scene() {
    state selection: List<RowKey> = [1u64]
    col(w: 320px, h: 180px, bg: $StudioTokens.surface.base) {
        TreeOutliner(selection <=> selection, row_capacity: 8)
        button(key: "outside", a11y_label: "Outside")
    }
}
"#;
    let mut ui = mount_dynamic_scene(source, [320, 180], 1.0, Direction::Ltr, |_| {});
    let root = ui.root();
    let outline = find(&ui, Finder::Key("outline"));
    let control = ui.base.control(outline).unwrap();
    ui.with_mount(|tree, store, base, _| {
        base.set_tree_view_rows_by_key(
            tree,
            store,
            control,
            [
                TreeRow::new_typed(1u64, "Camera"),
                TreeRow::new_typed(2u64, "Light"),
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
    assert_eq!(ui.tree.state_attr(row, "data-tree-focused"), Some("true"));
    let header = find(&ui, Finder::Key("header"));
    assert!(
        ui.tree
            .state_attr(header, "data-visual-focus-within")
            .is_some()
    );
    let focused_header = ui.tree.style(header).unwrap().border_color;
    let focused = ui.tree.style(row).unwrap();

    let outside = find(&ui, Finder::Key("outside"));
    assert!(ui.tree.set_focus_in(root, outside));
    ui.pump(Duration::ZERO).unwrap();
    assert_eq!(ui.tree.state_attr(header, "data-visual-focus-within"), None);
    assert_ne!(ui.tree.style(header).unwrap().border_color, focused_header);
    assert!(ui.tree.pseudo_state(row).contains(PseudoState::SELECTED));
    assert_eq!(ui.tree.state_attr(row, "data-active"), Some("true"));
    assert_eq!(ui.tree.state_attr(row, "data-tree-focused"), None);
    let unfocused = ui.tree.style(row).unwrap();
    assert_ne!(focused.background, unfocused.background);
    assert_ne!(focused.border_color, unfocused.border_color);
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

import { StudioTokens } from "@fret_ui/studio/themes/dark.fret"

import { AssetGrid, AssetTile } from "@fret_ui/studio/components/asset_grid.fret"

extern readonly rejected: Bool

export component Scene() {
    state selected: RowKey? = 1u64
    col(w: 360px, h: 156px, bg: $StudioTokens.surface.base) {
        AssetGrid(virtualized: true, selection <=> selected, view_height: 112px, content_height: 96px) {
            fill virtual_rows {
                row(gap: $StudioTokens.space.sm) {
                    AssetTile(
                        label: "Atlas",
                        asset_key: 1u64,
                        draggable: true,
                        drag_kind: 17,
                        drag_handle: 1,
                        w: 100px,
                        h: 80px,
                    ) as part option = option
                    AssetTile(label: "River", asset_key: 2u64, drop_rejected: rejected, w: 100px, h: 80px)
                        as part option = option
                    AssetTile(label: "Forest", asset_key: 3u64, w: 100px, h: 80px)
                        as part option = option
                }
            }
        }
    }
}
"#;
    let mut store = DataStore::new();
    let rejected_path = store.path("rejected");
    assert!(store.set(rejected_path, UiValue::Bool(false)));
    let mut ui =
        mount_dynamic_scene_with_store(source, [360, 156], 1.0, Direction::Ltr, store, |_| {});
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

import { AppTokens } from "@fret_ui/app/themes/light.fret"
import { dark } from "@fret_ui/app/themes/dark.fret"

import { Tooltip } from "@fret_ui/app/components/tooltip.fret"

export component Scene() {
    col(w: 100%, h: 100%, pad: $AppTokens.space.lg, bg: $AppTokens.surface.base) {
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

import { GameTokens } from "@fret_ui/game/tokens.fret"

import { AuraStrip } from "@fret_ui/game/components/aura_strip.fret"

import { CastBar } from "@fret_ui/game/components/cast_bar.fret"

import { VitalBar } from "@fret_ui/game/components/combat_vitals.fret"

import { HoldAction } from "@fret_ui/hud_recipes/hold_action.fret"

import { Hotbar } from "@fret_ui/hud_recipes/hotbar.fret"

import { RadialWheel } from "@fret_ui/hud_recipes/radial_wheel.fret"

import { hud_high_contrast } from "@fret_ui/game/themes/high_contrast.fret"

extern readonly hold_progress: Number

extern readonly hold_ready: Bool

action extract()

action use_slot(RowKey)

export component Scene() {
    col(w: 100%, h: 100%, pad: $GameTokens.space_lg, gap: $GameTokens.space_lg, bg: $GameTokens.curtain) {
        row(gap: $GameTokens.space_lg, align_y: .start) {
            col(w: $GameTokens.menu_width, gap: $GameTokens.space_md) {
                HoldAction(label: "Hold to extract", hold_ms: 300, progress: hold_progress, ready: hold_ready) {
                    on press => emit extract()
                }
                Hotbar(slots: [
                    { id: 2u64, label: "Dash", cooldown: 0.65, binding: "X" },
                    { id: 3u64, label: "Ward", insufficient_resource: true, binding: "Y" },
                    { id: 4u64, label: "Recall", disabled: true, binding: "B" },
                    { id: 5u64, label: "Tonic", binding: "A" },
                ], current: 5u64) {
                    on activate(id) => emit use_slot(id)
                }
                VitalBar(current: 0.2, shield: 0.45, segmented: true, readout: "20 / 100")
                AuraStrip(effects: [
                    { id: 6u64, label: "Haste", stacks: 3, remaining_seconds: 1.2, expiring: true },
                    { id: 7u64, label: "Guard", remaining_seconds: 0 },
                ])
            }
            RadialWheel(value: "ping", items: [
                { id: "ping", label: "Ping" },
                { id: "regroup", label: "Regroup" },
                { id: "resupply", label: "Resupply", disabled: true },
                { id: "mark", label: "Mark" },
            ])
        }
        row(gap: $GameTokens.space_md) {
            CastBar(spell: "Recall", status: .Interrupted, progress: 0.47, w: 1fr)
            CastBar(spell: "Blink", status: .Failed, progress: 0.3, w: 1fr)
            CastBar(spell: "Beacon", status: .Completed, progress: 0.93, w: 1fr)
        }
    }
}
"#;
    const SIZE: [u32; 2] = [690, 460];
    let mut store = DataStore::new();
    let progress_path = store.path("hold_progress");
    let ready_path = store.path("hold_ready");
    assert!(store.set(progress_path, 0.0.into()));
    assert!(store.set(ready_path, false.into()));
    let mut ui = mount_dynamic_scene_with_store(source, SIZE, 1.0, Direction::Ltr, store, |env| {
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
        UiAction::Trigger {
            payload: Some(UiValue::U64(5)),
            ..
        }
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
    let track_row = ui.tree.children(health)[1];
    let segments = ui.tree.children(track_row).to_vec();
    assert_eq!(segments.len(), 4);
    for (segment, ratio) in segments.into_iter().zip([1.0f32, 0.8, 0.0, 0.0]) {
        let style = ui.tree.style(segment).unwrap();
        assert_eq!(style.decoration.unwrap().border_style, BorderStyle::Dashed);
        let children = ui.tree.children(segment);
        if ratio > 0.0 {
            assert_eq!(
                children.len(),
                3,
                "segment with shield must include shield overlay"
            );
            let shield = children[2];
            let width = ui
                .tree
                .visual_bounds(shield)
                .map_or(0.0, |bounds| bounds.width);
            let full_width = ui.tree.local_bounds(shield).unwrap().width;
            assert!(full_width > 0.0 && (width / full_width - ratio).abs() < 0.02);
        } else {
            assert_eq!(
                children.len(),
                2,
                "segment with zero shield should omit shield overlay"
            );
        }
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

    let hold = find(
        &ui,
        Finder::Label("Hold to extract").and(Finder::Role(SemanticsRole::Button)),
    );
    let hold_host = ui.tree.parent(hold).unwrap();
    let hold_progress_track = ui.tree.children(hold_host)[1];
    let hold_progress_fill = ui.tree.children(hold_progress_track)[0];
    let progress_path = ui.store.path("hold_progress");
    let ready_path = ui.store.path("hold_ready");
    let sample_progress = |ui: &mut FretTester| {
        let fraction = ui
            .tree
            .state_attr(hold, "data-progress")
            .unwrap()
            .parse::<f64>()
            .unwrap();
        let is_ready = ui.tree.state_attr(hold, "data-state") == Some("ready");
        let _ = ui.store.set(progress_path, fraction.into());
        let _ = ui.store.set(ready_path, is_ready.into());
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
    let fill_width = ui.tree.visual_bounds(hold_progress_fill).unwrap().width;
    assert!(fill_width > 0.0);
    ui.dispatch(InputEvent::KeyUp {
        stroke: KeyStroke::logical(KeyCode::Enter, Modifiers::default()),
    });
    ui.pump(Duration::from_millis(50)).unwrap();
    let decayed = sample_progress(&mut ui);
    assert!(decayed > 0.0 && decayed < held);
    assert!(
        ui.tree.visual_bounds(hold_progress_fill).unwrap().width < fill_width,
        "progress bar fill should shrink as hold decays"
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
fn gpu_z3_hotbar_keeps_the_selected_border_while_hovered() {
    let source = r#"@fret(1)

import { GameTokens } from "@fret_ui/game/tokens.fret"

import { Hotbar } from "@fret_ui/hud_recipes/hotbar.fret"

export component Scene() {
    col(w: 100%, h: 100%, bg: $GameTokens.curtain, pad: 20px, align_x: .start) {
        Hotbar(current: 2u64, slots: [
            { id: 2u64, label: "Dash", binding: "X" },
            { id: 5u64, label: "Tonic", binding: "A" },
        ])
    }
}
"#;
    let mut ui = mount_dynamic_scene(source, [280, 124], 1.0, Direction::Ltr, |_| {});
    let dash = find(
        &ui,
        Finder::Label("Dash").and(Finder::Role(SemanticsRole::Button)),
    );
    let tonic = find(
        &ui,
        Finder::Label("Tonic").and(Finder::Role(SemanticsRole::Button)),
    );
    let border = |ui: &FretTester, node| ui.tree.style(node).unwrap().border_color;
    let accent = border(&ui, dash);
    mouse(&mut ui, PointerPhase::Move([1.0, 0.0]), tonic);
    ui.pump(Duration::ZERO).unwrap();
    assert_ne!(border(&ui, tonic), accent);
    mouse(&mut ui, PointerPhase::Move([-1.0, 0.0]), dash);
    ui.pump(Duration::ZERO).unwrap();
    assert!(
        ui.tree
            .pseudo_state(dash)
            .contains(PseudoState::SELECTED | PseudoState::HOVERED)
    );
    assert_eq!(border(&ui, dash), accent);
    let image = assert_gpu_and_cpu_parity("z3_hotbar_selected_hovered", &mut ui, STATE_TOLERANCE);
    let bounds = ui.tree.visual_bounds(dash).unwrap();
    assert_pixel_color(
        &image,
        [bounds.x + bounds.width / 2.0, bounds.y + 0.5],
        accent,
    );
}

#[test]
fn gpu_z3_vital_bars_fill_from_logical_start_in_rtl() {
    let source = r#"@fret(1)

import { GameTokens } from "@fret_ui/game/tokens.fret"

import { VitalBar } from "@fret_ui/game/components/combat_vitals.fret"

export component Scene() {
    col(w: 100%, h: 100%, direction: .rtl, bg: $GameTokens.curtain, pad: 20px, gap: 14px) {
        VitalBar(label: "Health", current: 0.36, ghost: 0.64, shield: 0.28, readout: "36 / 100", w: 100%)
        VitalBar(label: "Ward", current: 0.36, ghost: 0.64, shield: 0.28, segmented: true, w: 100%)
    }
}
"#;
    let mut ui = mount_dynamic_scene(source, [440, 138], 1.0, Direction::Rtl, |_| {});
    let image = assert_gpu_and_cpu_parity("z3_vital_bar_rtl", &mut ui, STATE_TOLERANCE);
    let health = find(
        &ui,
        Finder::Label("Health").and(Finder::Role(SemanticsRole::ProgressIndicator)),
    );
    let ward = find(
        &ui,
        Finder::Label("Ward").and(Finder::Role(SemanticsRole::ProgressIndicator)),
    );
    let continuous_row = ui.tree.children(health)[1];
    let continuous = ui.tree.children(continuous_row)[0];
    let segmented = ui.tree.children(ward)[1];
    let segments = ui.tree.children(segmented);
    let visual = |node| ui.tree.visual_bounds(node).unwrap();
    assert!(visual(segments[0]).x > visual(segments[1]).x);
    for track in [continuous, segments[1]] {
        let bounds = visual(track);
        let fill = ui.tree.children(track)[1];
        let painted = visual(fill);
        assert!((painted.x + painted.width - bounds.x - bounds.width).abs() <= 1.0);
        let y = bounds.y + bounds.height * 0.7;
        assert_pixel_color(
            &image,
            [bounds.x + bounds.width * 0.8, y],
            ui.tree.style(fill).unwrap().background,
        );
        assert_ne!(
            image.pixel((bounds.x + bounds.width * 0.15) as u32, y as u32),
            image.pixel((bounds.x + bounds.width * 0.8) as u32, y as u32)
        );
    }
    let bounds = visual(continuous);
    let [ghost, _, shield] = ui.tree.children(continuous).try_into().unwrap();
    assert_pixel_color(
        &image,
        [
            bounds.x + bounds.width * 0.5,
            bounds.y + bounds.height * 0.7,
        ],
        ui.tree.style(ghost).unwrap().background,
    );
    let shield_bounds = visual(shield);
    assert!((shield_bounds.y - (bounds.y + 1.0)).abs() <= 1.0);
    assert_pixel_color(
        &image,
        [
            bounds.x + bounds.width * 0.85,
            shield_bounds.y + shield_bounds.height * 0.5,
        ],
        ui.tree.style(shield).unwrap().background,
    );
}

#[test]
fn gpu_z3_property_inspector_mixed_color_and_reset_indicator() {
    let source = inspector_color::scene();
    let mut ui = mount_dynamic_scene_with_store(
        &source,
        [420, 284],
        1.0,
        Direction::Ltr,
        inspector_color::initial_store(),
        |_| {},
    );
    let mut controller = fret_inspector::InspectorController::default();
    let targets = inspector_color::TintTargets::new();
    inspector_color::publish(&mut ui, &mut controller, &targets);
    ui.pump(Duration::ZERO).unwrap();
    let mixed = find(
        &ui,
        Finder::Label("Tint").and(Finder::Role(SemanticsRole::Button)),
    );
    let mixed_text = ui.tree.children(mixed).iter().any(|&child| {
        matches!(
            ui.tree.text_content(child),
            Some(fret_core::text::TextContent::Plain(text)) if text == "Mixed colors"
        )
    });
    assert!(
        mixed_text,
        "mixed color trigger should show Mixed colors label"
    );
    let row = std::iter::successors(Some(mixed), |&node| ui.tree.parent(node))
        .find(|&node| ui.mounted().unwrap().part(node) == Some("property"))
        .unwrap();
    let reset = find(&ui, Finder::Label("Revert Tint"));
    mouse(&mut ui, PointerPhase::Move([1.0, 0.0]), mixed);
    ui.pump(Duration::ZERO).unwrap();
    let label_column = ui
        .mounted()
        .unwrap()
        .live_nodes()
        .find(|&node| {
            ui.mounted().unwrap().part(node) == Some("label_column")
                && std::iter::successors(Some(node), |&n| ui.tree.parent(n)).any(|n| n == row)
        })
        .unwrap();
    let rim = find(
        &ui,
        Finder::Label("Rim").and(Finder::Role(SemanticsRole::Button)),
    );
    let sample = ui.tree.children(rim)[0];
    let baseline = assert_gpu_and_cpu_parity(
        "z3_property_inspector_color_override",
        &mut ui,
        STATE_TOLERANCE,
    );
    let mid = |node| {
        let bounds = ui.tree.visual_bounds(node).unwrap();
        [
            bounds.x + bounds.width / 2.0,
            bounds.y + bounds.height / 2.0,
        ]
    };
    assert!(ui.tree.style(reset).unwrap().opacity > 0.9);
    let override_color = ui
        .draw_list()
        .commands()
        .iter()
        .find_map(|cmd| match cmd {
            DrawCmd::SdfQuad {
                bounds,
                paint: Some(paint),
                ..
            } if *bounds == ui.tree.visual_bounds(label_column).unwrap() => {
                let qp = ui.draw_list().quad_paint(*paint)?;
                qp.decoration
                    .and_then(|d| ui.draw_list().decoration(d))
                    .and_then(|d| d.border_colors)
                    .map(|colors| colors.left)
                    .or(Some(qp.border_color))
            }
            _ => None,
        })
        .expect("PropertyRow label_column must emit a left override border color");
    assert!(override_color.a > 0.0);
    let col_bounds = ui.tree.visual_bounds(label_column).unwrap();
    let mark_point = [col_bounds.x + 1.0, col_bounds.y + col_bounds.height / 2.0];
    assert_pixel_color(&baseline, mark_point, override_color);
    let mark_pixel = baseline.pixel(mark_point[0] as u32, mark_point[1] as u32);
    let reset_bounds = ui.tree.visual_bounds(reset).unwrap();
    assert!(
        (reset_bounds.y as u32..(reset_bounds.y + reset_bounds.height) as u32).any(|y| {
            (reset_bounds.x as u32..(reset_bounds.x + reset_bounds.width) as u32)
                .any(|x| baseline.pixel(x, y) == mark_pixel)
        }),
        "the reset glyph should paint in the override color"
    );
    assert_pixel_color(&baseline, mid(sample), inspector_color::OVERRIDE);
}

#[test]
fn gpu_z3_timeline_focus_paints_above_the_opaque_renderer() {
    use fret_timeline::{
        TimelineController, TimelinePanes, TimelineRenderer, TimelineSnapshot, TimelineTrack,
        TrackId,
    };

    let source = r#"@fret(1)

import { StudioTokens } from "@fret_ui/studio/themes/dark.fret"

import { TimelineEditor } from "@fret_ui/studio/components/timeline_editor.fret"

export component Scene() {
    col(w: 100%, h: 100%, pad: 16px, bg: $StudioTokens.surface.base) {
        TimelineEditor(
            rows: [{ id: "8", label: "Geometry", top: 0px, height: 28px, group: true,
            child: false, collapsed: false, muted: false, locked: false, selected: false }],
            w: 100%,
            h: 100%,
        )
    }
}
"#;
    const SIZE: [u32; 2] = [520, 210];
    let mut ui = mount_dynamic_scene(source, SIZE, 1.0, Direction::Ltr, |_| {});
    let canvas = find(&ui, Finder::Key("timeline-dope-sheet"));
    let pane = ui.tree.parent(canvas).unwrap();
    let timeline = TimelineController::new(
        TimelineSnapshot::new(vec![TimelineTrack::group(TrackId(1), "Geometry")]).unwrap(),
    );
    let panes = TimelinePanes::bind(&ui.tree, ui.mounted().unwrap(), Some(canvas), None);
    let mut renderer = TimelineRenderer::default();
    let background = renderer.style.background;
    let mut gpu = GoldenRenderer::new().unwrap();
    let mut capture = |ui: &mut FretTester| {
        ui.pump(Duration::ZERO).unwrap();
        let mut text = std::mem::take(ui.text_cache());
        let mut list = DrawList::new();
        extract_draw_list_with_overlay(
            &ui.tree,
            pane,
            &mut text,
            &mut PaintCache::default(),
            ui.scale_factor(),
            &mut list,
            &mut renderer.overlay(&timeline, panes),
        );
        *ui.text_cache() = text;
        assert!(list.commands().iter().any(
            |command| matches!(command, DrawCmd::SdfQuad { fill, .. } if *fill == background)
        ));
        gpu.capture_draw_list(&list, SIZE, 1.0).unwrap().image
    };
    let resting = capture(&mut ui);
    for _ in 0..12 {
        if ui.tree.focused() == Some(canvas) {
            break;
        }
        key_down(&mut ui, KeyCode::Tab);
    }
    assert_eq!(ui.tree.focused(), Some(canvas));
    assert!(
        ui.tree
            .pseudo_state(canvas)
            .contains(PseudoState::FOCUS_VISIBLE)
    );
    let focused = capture(&mut ui);
    let [_, feedback] = ui.tree.children(pane).try_into().unwrap();
    let ring = ui.tree.style(feedback).unwrap().decoration.unwrap();
    assert_eq!(ring.ring_width, 2.0);
    let bounds = ui.tree.visual_bounds(canvas).unwrap();
    let edge = [
        bounds.x + bounds.width / 2.0,
        bounds.y + bounds.height - 1.0,
    ];
    assert_ne!(
        resting.pixel(edge[0] as u32, edge[1] as u32),
        focused.pixel(edge[0] as u32, edge[1] as u32)
    );
    assert_pixel_color(&focused, edge, ring.ring_color);
    maybe_save_artifact("z3_timeline_focus_above_canvas", &focused);
}

#[track_caller]
fn assert_pixel_color(image: &RgbaImage, point: [f32; 2], expected: Color) {
    let [r, g, b, a] = image.pixel(point[0] as u32, point[1] as u32).unwrap();
    let actual = Color::from_srgb8(r, g, b, a);
    for (actual, expected) in [actual.r, actual.g, actual.b, actual.a]
        .into_iter()
        .zip([expected.r, expected.g, expected.b, expected.a])
    {
        assert!(
            (actual - expected).abs() <= 0.025,
            "pixel at {point:?}: {actual} vs {expected}"
        );
    }
}

const STATE_TOLERANCE: GoldenTolerance = GoldenTolerance {
    max_channel_delta: 4,
    max_differing_pixels: 1000,
};

#[test]
fn gpu_dynamic_carousel_rotation_control() {
    let source = r#"@fret(1)

import { AppTokens } from "@fret_ui/app/themes/light.fret"
import { dark } from "@fret_ui/app/themes/dark.fret"

import { Carousel } from "@fret_ui/app/components/carousel.fret"

export component Scene() {
    state page: Int = 1
    col(w: 440px, h: 180px, pad: $AppTokens.space.lg, bg: $AppTokens.surface.base) {
        Carousel(
            page <=> page,
            autoplay: 1500,
            slides: [{ id: 1u64, label: "Morning light" }, { id: 2u64, label: "Evening light" }],
        )
    }
}
"#;
    let mut ui = mount_dynamic_scene(source, [440, 180], 1.0, Direction::Ltr, |_| {});
    let toggle = ui
        .mounted()
        .unwrap()
        .live_nodes()
        .find(|&node| ui.mounted().unwrap().part(node) == Some("autoplay_toggle"))
        .expect("Carousel autoplay_toggle part");
    key_down(&mut ui, KeyCode::Tab);
    assert_eq!(ui.tree.focused(), Some(toggle));
    assert_eq!(
        ui.tree.semantic_node(toggle).unwrap().label.as_deref(),
        Some("Pause slide rotation")
    );
    let visible_caption = |ui: &FretTester| {
        ui.tree
            .children(toggle)
            .iter()
            .copied()
            .filter(|&child| {
                ui.tree.style(child).is_some_and(|s| {
                    s.display != fret_core::layout::Display::None
                        && s.display_mode != fret_core::layout::DisplayMode::None
                })
            })
            .find_map(|child| match ui.tree.text_content(child) {
                Some(fret_core::text::TextContent::Plain(text)) => Some(text.to_owned()),
                _ => None,
            })
    };
    assert_eq!(
        visible_caption(&ui).as_deref(),
        Some("Pause slide rotation")
    );
    let playing = assert_gpu_and_cpu_parity("dynamic_carousel_playing", &mut ui, STATE_TOLERANCE);
    key_down(&mut ui, KeyCode::Enter);
    ui.pump(Duration::ZERO).unwrap();
    assert_eq!(
        ui.tree.semantic_node(toggle).unwrap().label.as_deref(),
        Some("Start slide rotation")
    );
    assert_eq!(
        visible_caption(&ui).as_deref(),
        Some("Start slide rotation")
    );
    assert_eq!(ui.tree.state_attr(toggle, "data-autoplay"), Some("paused"));
    let paused = assert_gpu_and_cpu_parity("dynamic_carousel_paused", &mut ui, STATE_TOLERANCE);
    assert_ne!(playing.bytes(), paused.bytes());
}

#[test]
fn gpu_dynamic_pagination_jumps_and_shrinks_the_window() {
    use fret_core::semantics::AriaCurrent;

    let source = r#"@fret(1)

import { AppTokens, light } from "@fret_ui/app/themes/light.fret"

import { Pagination } from "@fret_ui/app/components/pagination.fret"

extern readonly page_count: Int

export component Scene() {
    state page: Int = 6
    col(w: 520px, h: 100px, pad: $AppTokens.space.lg, bg: $AppTokens.surface.base) {
        Pagination(page <=> page, page_count: page_count)
    }
}
"#;
    let mut store = DataStore::new();
    let count = store.path("page_count");
    assert!(store.set(count, 12.into()));
    let mut ui =
        mount_dynamic_scene_with_store(source, [520, 100], 1.0, Direction::Ltr, store, |_| {});
    let count = ui.store.path("page_count");
    let ellipses = |ui: &FretTester| {
        ui.mounted()
            .unwrap()
            .live_nodes()
            .filter(|&node| {
                ui.tree.key(node) == Some("pagination_ellipsis")
                    && ui.tree.eligibility(node).is_painted()
            })
            .count()
    };
    assert_eq!(ellipses(&ui), 2);
    let middle = assert_gpu_and_cpu_parity("dynamic_pagination_middle", &mut ui, STATE_TOLERANCE);
    let last = Finder::Role(SemanticsRole::Button).and(Finder::Label("Page 12"));
    ui.click(&last, true).unwrap();
    ui.pump(Duration::ZERO).unwrap();
    assert_eq!(ellipses(&ui), 1);
    let next = find(
        &ui,
        Finder::Role(SemanticsRole::Button).and(Finder::Label("Next")),
    );
    assert!(ui.tree.pseudo_state(next).contains(PseudoState::DISABLED));
    let end = assert_gpu_and_cpu_parity("dynamic_pagination_last", &mut ui, STATE_TOLERANCE);
    assert_ne!(middle.bytes(), end.bytes());

    assert!(ui.store.set(count, 4.into()));
    ui.pump(Duration::ZERO).unwrap();
    assert_eq!(ellipses(&ui), 0);
    let current = find(
        &ui,
        Finder::Role(SemanticsRole::Button).and(Finder::Label("Page 4")),
    );
    assert_eq!(
        ui.tree
            .semantic_node(current)
            .unwrap()
            .properties
            .unwrap()
            .current,
        Some(AriaCurrent::Page)
    );
    assert!(ui.tree.pseudo_state(next).contains(PseudoState::DISABLED));
    let shrunk = assert_gpu_and_cpu_parity("dynamic_pagination_shrunk", &mut ui, STATE_TOLERANCE);
    assert_ne!(end.bytes(), shrunk.bytes());
}

#[test]
fn gpu_dynamic_select_keeps_its_open_popup_after_selection() {
    let source = r#"@fret(1)

import { AppTokens } from "@fret_ui/app/themes/light.fret"
import { dark } from "@fret_ui/app/themes/dark.fret"

import { Select } from "@fret_ui/app/components/select.fret"

export component Scene() {
    state choice: String? = "Linen"
    col(w: 320px, h: 230px, pad: $AppTokens.space.lg, bg: $AppTokens.surface.base) {
        Select(
            label: "Material",
            value <=> choice,
            items: ["Linen", "Canvas", "Wool"],
            close_on_select: false,
        )
    }
}
"#;
    let mut ui = mount_dynamic_scene(source, [320, 230], 1.0, Direction::Ltr, |_| {});
    ui.click(&Finder::Key("select_trigger"), true).unwrap();
    ui.pump(Duration::ZERO).unwrap();
    let canvas = Finder::Role(SemanticsRole::Option).and(Finder::Label("Canvas"));
    let [option] = canvas.find(&ui.snapshot()).try_into().unwrap();
    assert_ne!(ui.tree.state_attr(option, "data-selected"), Some("true"));
    ui.click(&canvas, true).unwrap();
    ui.pump(Duration::ZERO).unwrap();
    assert_eq!(ui.tree.state_attr(option, "data-selected"), Some("true"));
    let panel = find(&ui, Finder::Key("select_options"));
    assert!(ui.tree.layers().contains(panel));
    assert_gpu_and_cpu_parity("dynamic_select_stays_open", &mut ui, STATE_TOLERANCE);
}

#[test]
fn gpu_dynamic_file_dropzone_distinguishes_drag_validation_and_disabled() {
    let source = r#"@fret(1)

import { AppTokens } from "@fret_ui/app/themes/light.fret"
import { dark } from "@fret_ui/app/themes/dark.fret"

import { FileDropzone } from "@fret_ui/app/components/file_dropzone.fret"

extern readonly invalid: Bool

extern readonly disabled: Bool

export component Scene() {
    col(w: 340px, h: 218px, pad: $AppTokens.space.lg, bg: $AppTokens.surface.base) {
        FileDropzone(
            show_browse: true,
            disabled: disabled == true,
            error: invalid == true ? "Choose a PNG image" : "",
        )
    }
}
"#;
    let mut store = DataStore::new();
    let invalid = store.path("invalid");
    let disabled = store.path("disabled");
    assert!(store.set(invalid, false.into()));
    assert!(store.set(disabled, false.into()));
    let mut ui =
        mount_dynamic_scene_with_store(source, [340, 218], 1.0, Direction::Ltr, store, |_| {});
    let zone = find(&ui, Finder::Key("file_dropzone"));
    let baseline =
        assert_gpu_and_cpu_parity("dynamic_file_dropzone_idle", &mut ui, STATE_TOLERANCE);
    let bounds = ui.tree.bounds(zone).unwrap();
    ui.dispatch(InputEvent::ExternalFileHover {
        paths: vec!["image.png".into()],
        point: [bounds.x + 8.0, bounds.y + 8.0],
    });
    ui.pump(Duration::ZERO).unwrap();
    assert!(ui.tree.pseudo_state(zone).contains(PseudoState::DRAG_OVER));
    let dragging =
        assert_gpu_and_cpu_parity("dynamic_file_dropzone_dragging", &mut ui, STATE_TOLERANCE);
    assert_ne!(baseline.bytes(), dragging.bytes());

    let invalid = ui.store.path("invalid");
    assert!(ui.store.set(invalid, true.into()));
    ui.pump(Duration::ZERO).unwrap();
    let danger =
        assert_gpu_and_cpu_parity("dynamic_file_dropzone_invalid", &mut ui, STATE_TOLERANCE);
    assert_ne!(danger.bytes(), dragging.bytes());

    let disabled = ui.store.path("disabled");
    assert!(ui.store.set(disabled, true.into()));
    ui.pump(Duration::ZERO).unwrap();
    let disabled_image =
        assert_gpu_and_cpu_parity("dynamic_file_dropzone_disabled", &mut ui, STATE_TOLERANCE);
    assert_ne!(danger.bytes(), disabled_image.bytes());
}

#[test]
fn gpu_dynamic_party_damage_and_timeline_track_states() {
    let source = r#"@fret(1)

import { StudioTokens } from "@fret_ui/studio/themes/dark.fret"

import { TimelineEditor } from "@fret_ui/studio/components/timeline_editor.fret"

import { PartyFrame } from "@fret_ui/game/components/party_frame.fret"

extern readonly changed: Bool

export component Scene() {
    row(
        w: 744px,
        h: 270px,
        align_y: .start,
        pad: $StudioTokens.space.lg,
        gap: $StudioTokens.space.lg,
        bg: $StudioTokens.surface.base,
    ) {
        PartyFrame(members: [
            { id: 9u64, name: "Avery", role_label: "Scout", health: 0.42,
              ghost: changed == true ? 0.76 : null, leader: true, status: "Poisoned" },
            { id: 10u64, name: "Mina", role_label: "Medic", health: 0.68,
              ghost: 0.9, downed: changed == true },
        ])
        TimelineEditor(
            track_width: 140px,
            rows: [
            { id: "position", label: "Position", top: 0px, height: 28px, group: false,
              child: false, collapsed: false, muted: changed == true, locked: false, selected: false },
            { id: "rotation", label: "Rotation", top: 28px, height: 28px, group: false,
              child: false, collapsed: false, muted: false, locked: changed == true, selected: false },
            { id: "lighting", label: "Lighting", top: 56px, height: 28px, group: true,
              child: false, collapsed: changed == true, muted: false, locked: false, selected: false },
        ],
            w: 420px,
            h: 222px,
        )
    }
}
"#;
    let mut store = DataStore::new();
    let changed_path = store.path("changed");
    assert!(store.set(changed_path, false.into()));
    let mut ui =
        mount_dynamic_scene_with_store(source, [744, 270], 1.0, Direction::Ltr, store, |_| {});
    let scout = find(
        &ui,
        Finder::Role(SemanticsRole::ProgressIndicator).within(Finder::Label("Avery")),
    );
    let track = ui.tree.bounds(ui.tree.children(scout)[1]).unwrap();
    let trail = |image: &RgbaImage| {
        image.pixel(
            (track.x + track.width * 0.6) as u32,
            (track.y + track.height * 0.5) as u32,
        )
    };
    let before = assert_gpu_and_cpu_parity("dynamic_party_timeline_rest", &mut ui, STATE_TOLERANCE);
    let changed = ui.store.path("changed");
    assert!(ui.store.set(changed, true.into()));
    ui.pump(Duration::ZERO).unwrap();
    for label in [
        "Downed",
        "Position, muted",
        "Rotation, locked",
        "Lighting, collapsed",
    ] {
        find(&ui, Finder::Label(label));
    }
    let medic = find(
        &ui,
        Finder::Role(SemanticsRole::ProgressIndicator).within(Finder::Label("Mina")),
    );
    assert_eq!(
        ui.tree.semantic_node(medic).unwrap().numeric.unwrap().value,
        0.0
    );
    find(&ui, Finder::Label("Muted"));
    find(&ui, Finder::Label("Locked"));
    let after =
        assert_gpu_and_cpu_parity("dynamic_party_timeline_changed", &mut ui, STATE_TOLERANCE);
    assert_ne!(trail(&before), trail(&after));
    let [red, green, blue, alpha] = trail(&after).unwrap();
    assert!(red > green && red > blue && alpha == 255);
}

fn assert_graph_feedback_over_host_canvas(ui: &mut FretTester, graph: NodeId, status: NodeId) {
    struct OpaqueCanvas(NodeId);
    const BACKGROUND: Color = Color::from_linear(0.01, 0.02, 0.04, 1.0);

    impl PaintOverlay for OpaqueCanvas {
        fn bounds(&self, node: NodeId, bounds: Rect) -> Option<Rect> {
            (node == self.0).then_some(bounds)
        }

        fn paint(&mut self, _: &UiTree, context: PaintOverlayContext, out: &mut DrawList) {
            out.push(DrawCmd::SdfQuad {
                bounds: context.bounds,
                fill: BACKGROUND,
                border_width: Default::default(),
                paint: None,
                opacity: context.opacity,
            });
        }
    }

    let mut text = std::mem::take(ui.text_cache());
    let mut list = DrawList::new();
    extract_draw_list_with_overlay(
        &ui.tree,
        ui.root(),
        &mut text,
        &mut PaintCache::default(),
        ui.scale_factor(),
        &mut list,
        &mut OpaqueCanvas(graph),
    );
    *ui.text_cache() = text;
    let host = list
        .commands()
        .iter()
        .position(|command| matches!(command, DrawCmd::SdfQuad { fill, .. } if *fill == BACKGROUND))
        .unwrap();
    let overlays = &list.commands()[host + 1..];
    let status_bounds = ui.tree.bounds(status).unwrap();
    let status_fill = ui.tree.style(status).unwrap().background;
    assert!(overlays.iter().any(|command| matches!(command,
        DrawCmd::SdfQuad { bounds, fill, .. } if *bounds == status_bounds && *fill == status_fill
    )));
    assert!(overlays.iter().any(|command| {
        let DrawCmd::SdfQuad {
            paint: Some(paint), ..
        } = command
        else {
            return false;
        };
        list.quad_paint(*paint)
            .and_then(|paint| paint.decoration)
            .and_then(|decoration| list.decoration(decoration))
            .is_some_and(|decoration| decoration.ring_width >= 2.0)
    }));
}

#[test]
fn gpu_dynamic_studio_chrome_scales_and_keeps_overflowed_tabs_reachable() {
    let source = r#"@fret(1)

import { StudioTokens } from "@fret_ui/studio/themes/dark.fret"

import { MenuBar } from "@fret_ui/studio/components/menu_bar.fret"

import { DockTabBar } from "@fret_ui/studio/components/dock_tab_bar.fret"

import { NodeGraph } from "@fret_ui/studio/components/node_graph.fret"

import { AssetPickerPopover } from "@fret_ui/studio/components/asset_picker_popover.fret"

import { ColorPickerPopover } from "@fret_ui/studio/components/color_picker_popover.fret"

extern readonly show_assets: Bool

extern readonly show_color: Bool

extern readonly valid_connection: Bool

export component Scene() {
    state tab: RowKey? = 15u64
    col(
        w: 560px,
        h: 710px,
        pad: $StudioTokens.space.lg,
        gap: $StudioTokens.space.sm,
        bg: $StudioTokens.surface.base,
    ) {
        MenuBar(menus: [{ id: 13u64, label: "File", items: [{ id: 14u64, label: "New" }] }])
        DockTabBar(
            active <=> tab,
            tabs: [
            { id: 15u64, label: "Scene overview" },
            { id: 16u64, label: "Material library" },
            { id: 17u64, label: "Animation", reorder_target: .Before },
        ],
            w: 248px,
        )
        NodeGraph(projection: { zoom: 1, lod: "full", selection_count: 0u64, hovered_port: null, preview: {
            state: valid_connection == true ? "valid" : "rejected",
            fixed: { node: 1u64, port: 2u64 }, target: { node: 3u64, port: 4u64 },
            replacing: null, reason: "Ports use different types", cubic: [],
        } }, h: 136px)
        row(gap: $StudioTokens.space.lg) {
            AssetPickerPopover(open: show_assets == true, query: "Atlas", empty: true, w: 192px)
            ColorPickerPopover(open: show_color == true, label: "Tint")
        }
    }
}
"#;
    let mut store = DataStore::new();
    for name in ["show_assets", "show_color", "valid_connection"] {
        let p = store.path(name);
        assert!(store.set(p, false.into()));
    }
    let mut ui =
        mount_dynamic_scene_with_store(source, [560, 710], 1.0, Direction::Ltr, store, |env| {
            *env = env.with_font_scale(2.0);
        });
    let bar = find(&ui, Finder::Role(SemanticsRole::MenuBar));
    assert!(ui.tree.bounds(bar).unwrap().height > 28.0);
    let strip = find(&ui, Finder::Key("dock_strip"));
    assert!(ui.tree.scroll_limit(strip)[0] > 0.0);
    let first = Finder::Role(SemanticsRole::Tab).and(Finder::Label("Scene overview"));
    ui.click(&first, true).unwrap();
    key_down(&mut ui, KeyCode::End);
    ui.pump(Duration::ZERO).unwrap();
    let last = find(
        &ui,
        Finder::Role(SemanticsRole::Tab).and(Finder::Label("Animation")),
    );
    assert_eq!(ui.tree.focused(), Some(last));
    assert!(ui.tree.scroll_offset(strip)[0] > 0.0);
    let graph = find(&ui, Finder::Key("graph-canvas"));
    key_down(&mut ui, KeyCode::Tab);
    ui.pump(Duration::ZERO).unwrap();
    assert_eq!(ui.tree.focused(), Some(graph));
    assert!(
        ui.tree
            .pseudo_state(graph)
            .contains(PseudoState::FOCUS_VISIBLE)
    );

    let color_trigger = find(
        &ui,
        Finder::Label("Tint").and(Finder::Role(SemanticsRole::Button)),
    );
    assert!(ui.tree.set_focus_in(ui.root(), color_trigger));
    ui.dispatch(InputEvent::Navigate {
        seat: SeatId::PRIMARY,
        direction: NavDirection::Up,
        device: ActiveInputDevice::Gamepad,
    });
    ui.pump(Duration::ZERO).unwrap();
    assert_eq!(ui.tree.focused(), Some(graph));
    let feedback = ui
        .tree
        .find_by_key(ui.root(), "graph-feedback")
        .expect("decorative graph-feedback overlay");
    assert_eq!(ui.tree.bounds(feedback), ui.tree.bounds(graph));
    let status = find(
        &ui,
        Finder::Role(SemanticsRole::Status).and(Finder::Label("Ports use different types")),
    );
    assert_graph_feedback_over_host_canvas(&mut ui, graph, status);
    let rejected =
        assert_gpu_and_cpu_parity("dynamic_studio_editor_chrome_2x", &mut ui, STATE_TOLERANCE);
    let valid_connection = ui.store.path("valid_connection");
    assert!(ui.store.set(valid_connection, true.into()));
    ui.pump(Duration::ZERO).unwrap();
    find(
        &ui,
        Finder::Role(SemanticsRole::Status).and(Finder::Label("Valid connection")),
    );
    let valid = assert_gpu_and_cpu_parity(
        "dynamic_studio_graph_connection_valid",
        &mut ui,
        STATE_TOLERANCE,
    );
    assert_ne!(valid.bytes(), rejected.bytes());

    let show_assets = ui.store.path("show_assets");
    assert!(ui.store.set(show_assets, true.into()));
    ui.pump(Duration::ZERO).unwrap();
    let search = find(&ui, Finder::Label("Search assets"));
    assert!(ui.tree.bounds(search).unwrap().height >= 35.0);
    assert_gpu_and_cpu_parity("dynamic_studio_asset_picker_2x", &mut ui, STATE_TOLERANCE);

    assert!(ui.store.set(show_assets, false.into()));
    let show_color = ui.store.path("show_color");
    assert!(ui.store.set(show_color, true.into()));
    ui.pump(Duration::ZERO).unwrap();
    let hex = find(
        &ui,
        Finder::Role(SemanticsRole::TextInput).within(Finder::Key("color-picker-panel")),
    );
    assert!(ui.tree.bounds(hex).unwrap().height >= 35.0);
    assert_gpu_and_cpu_parity("dynamic_studio_color_picker_2x", &mut ui, STATE_TOLERANCE);
}

#[test]
fn gpu_dynamic_select_collision_flip_and_focus_ring() {
    let source = r#"@fret(1)

import { AppTokens } from "@fret_ui/app/themes/light.fret"
import { dark } from "@fret_ui/app/themes/dark.fret"

import "@fret_ui/app/components/select.fret" as selects

export component Scene() {
    state selected: String? = "vulkan"
    state open: Bool? = false
    col(w: 320px, h: 220px, bg: $AppTokens.surface.base, pad: 16px) {
        frame(h: 136px)
        selects::Select(
            label: "Render Backend",
            items: ["vulkan", "metal", "dx12", "webgpu"],
            value <=> selected,
            open <=> open,
            w: 240px,
        )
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

import { StudioTokens } from "@fret_ui/studio/themes/dark.fret"

import "@fret_ui/studio/components/scrub_number.fret" as scrub

export component Scene() {
    state mixed_x: Number? = null
    state active_y: Number? = 42.5
    state active_z: Number? = -18.0
    col(w: 420px, h: 110px, bg: $StudioTokens.surface.base, pad: 16px, gap: 12px) {
        text("Transform (3 Selected — Mixed X)", color: $StudioTokens.text.secondary, font_size: 12px)
        row(w: 100%, gap: 8px) {
            scrub::ScrubNumber(
                value <=> mixed_x,
                label: "X",
                axis: .X,
                accessible_name: "Position X",
                min: -100,
                max: 100,
                w: 1fr,
            )
            scrub::ScrubNumber(
                value <=> active_y,
                label: "Y",
                axis: .Y,
                accessible_name: "Position Y",
                min: -100,
                max: 100,
                w: 1fr,
            )
            scrub::ScrubNumber(
                value <=> active_z,
                label: "Z",
                axis: .Z,
                accessible_name: "Position Z",
                min: -100,
                max: 100,
                w: 1fr,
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

import { AppTokens } from "@fret_ui/app/themes/light.fret"
import { dark } from "@fret_ui/app/themes/dark.fret"

import "@fret_ui/app/components/field.fret" as fields

export component Scene() {
    state bad_name: String = "!!"
    col(w: 360px, h: 120px, bg: $AppTokens.surface.base, pad: 16px) {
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

import { AppTokens } from "@fret_ui/app/themes/light.fret"
import { dark } from "@fret_ui/app/themes/dark.fret"

import "@fret_ui/app/components/tabs.fret" as tabs

import "@fret_ui/app/components/slider.fret" as sliders

export component Scene() {
    state active_tab: RowKey? = 18u64
    state volume: Number = 72
    col(w: 340px, h: 160px, direction: .rtl, bg: $AppTokens.surface.base, pad: 16px, gap: 14px) {
        tabs::Tabs(selected <=> active_tab, items: [
                { id: 18u64, label: "General", content: "RTL Tab 1" },
                { id: 19u64, label: "Display", content: "RTL Tab 2" },
                { id: 20u64, label: "Audio", content: "RTL Tab 3" },
            ])
        sliders::Slider(label: "Output Gain", value <=> volume, min: 0, max: 100, step: 1)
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

import { AppTokens } from "@fret_ui/app/themes/light.fret"
import { dark } from "@fret_ui/app/themes/dark.fret"

import "@fret_ui/app/components/button.fret" as buttons

import "@fret_ui/app/components/switch.fret" as switches

import "@fret_ui/app/components/badge.fret" as badges

export component Scene() {
    state enabled: Bool = true
    col(w: 420px, h: 180px, bg: $AppTokens.surface.base, pad: 16px, gap: 12px) {
        row(gap: 10px, align_y: .center) {
            buttons::Button(label: "Confirm", variant: .Solid)
            badges::Badge(label: "Ready", tone: .Success)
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

import { AppTokens, light } from "@fret_ui/app/themes/light.fret"

import "@fret_ui/app/components/button.fret" as buttons

import "@fret_ui/app/components/checkbox.fret" as checks

import "@fret_ui/app/components/badge.fret" as badges

import "@fret_ui/app/components/field.fret" as fields

export component Scene() {
    state checked: Bool? = true
    state query: String = "fret-wgpu"
    col(w: 320px, h: 192px, bg: $AppTokens.surface.base, pad: 14px, gap: 10px) {
        row(w: 100%, gap: 8px, align_y: .center) {
            buttons::Button(label: "Build", variant: .Solid)
            buttons::Button(label: "Cancel", variant: .Outline)
            badges::Badge(label: "150% DPI", tone: .Info)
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

fn painted_glyphs(ui: &mut FretTester, labels: &[&str], scale: f32) -> Vec<Vec<(u16, u16)>> {
    use fret_core::{
        paint::{extract_draw_list_unobserved, inspect_text_runs},
        text::TextLayoutCache,
    };

    let mut text = TextLayoutCache::new();
    *text.font_collection_mut() = ui.text_cache().font_collection().clone();
    let mut draw = DrawList::new();
    extract_draw_list_unobserved(
        &ui.tree,
        ui.root(),
        &mut text,
        &mut PaintCache::new(),
        1.0,
        &mut draw,
    );
    let mut runs = vec![Vec::new(); labels.len()];
    let mut nodes = vec![None; labels.len()];
    inspect_text_runs(
        &ui.tree,
        ui.root(),
        &mut text,
        &draw,
        1.0,
        |node, run, _| {
            let Some(fret_core::text::TextContent::Plain(value)) = ui.tree.text_content(node)
            else {
                return;
            };
            let index = if let Some(existing) = nodes.iter().position(|&n| n == Some(node)) {
                existing
            } else if let Some(slot) = labels
                .iter()
                .zip(&nodes)
                .position(|(label, slot)| *label == value && slot.is_none())
            {
                nodes[slot] = Some(node);
                slot
            } else {
                return;
            };
            runs[index].extend(
                run.glyphs
                    .iter()
                    .map(|glyph| (glyph.key.glyph_id, glyph.key.size_px_q4)),
            );
        },
    );
    for (label, run) in labels.iter().zip(&runs) {
        assert_eq!(
            run.len(),
            label.chars().count(),
            "{label}: expected every glyph"
        );
    }
    if scale == 2.0 {
        use fret_tooling::oracle::{TextScaleSample, inspect_text_scale_overlay_tail_glyphs};
        let sample =
            TextScaleSample::capture(&ui.tree, ui.root(), &mut text, &draw, 16.0 * scale, 1.0);
        for (label, node) in labels.iter().zip(nodes) {
            let finding = inspect_text_scale_overlay_tail_glyphs(&ui.tree, &sample, node.unwrap());
            assert_eq!(finding.verdict, OracleVerdict::Pass, "{label}: {finding:?}");
        }
    }
    runs
}

#[test]
fn gpu_numeric_readouts_keep_their_glyph_order_and_scale_live() {
    let game = r#"@fret(1)

import { GameTokens } from "@fret_ui/game/tokens.fret"

import { VitalBar } from "@fret_ui/game/components/combat_vitals.fret"

import { Scoreboard } from "@fret_ui/game/components/scoreboard.fret"

import { CompassBar } from "@fret_ui/hud_recipes/compass_bar.fret"

import { MinimapFrame } from "@fret_ui/hud_recipes/minimap_frame.fret"

import { ResourceBar } from "@fret_ui/hud_recipes/resource_bar.fret"

import { DialogBox } from "@fret_ui/hud_recipes/dialog_box.fret"

import { QuestTracker } from "@fret_ui/hud_recipes/quest_tracker.fret"

import { RadialWheel } from "@fret_ui/hud_recipes/radial_wheel.fret"

export component Scene() {
    row(w: 100%, h: 100%, pad: 20px, gap: 20px, bg: $GameTokens.curtain) {
        col(gap: 12px, w: 480px, align_x: .start) {
            VitalBar(current: 0.36, readout: "36 / 100", w: 390px)
            ResourceBar(label: "Stamina", readout: "27 / 50", w: 390px)
            CompassBar(heading: "NE 042°")
            MinimapFrame(coordinates: "E 128 · N 064 · 1x", w: 420px)
            Scoreboard(w: 480px)
        }
        col(gap: 12px, align_x: .start, w: 1fr) {
            DialogBox(speaker: "Navigator", line: "Return to the dock.")
            QuestTracker(quests: [{ id: 21u64, label: "Reach the dock", objectives: [{ id: 22u64, label: "Recover the key" }] }])
            RadialWheel(items: [{ id: "signal", label: "Signal" }, { id: "guard", label: "Guard" }])
        }
    }
}
"#;
    let app = r#"@fret(1)

import { AppTokens } from "@fret_ui/app/themes/light.fret"
import { dark } from "@fret_ui/app/themes/dark.fret"

import { Pagination } from "@fret_ui/app/components/pagination.fret"

import { Carousel } from "@fret_ui/app/components/carousel.fret"

export component Scene() {
    state page: Int = 1
    col(w: 100%, h: 100%, pad: 20px, gap: 20px, bg: $AppTokens.surface.base, align_x: .start) {
        Pagination(page <=> page, page_count: 2)
        Carousel(page <=> page, slides: [{ id: 1, label: "First" }, { id: 2, label: "Second" }])
    }
}
"#;
    let studio = r#"@fret(1)

import { StudioTokens } from "@fret_ui/studio/themes/dark.fret"

import { ColorField } from "@fret_ui/studio/components/property_row.fret"

import { LogConsole } from "@fret_ui/studio/components/log_console.fret"

import { TimelineEditor } from "@fret_ui/studio/components/timeline_editor.fret"

export component Scene() {
    col(w: 100%, h: 100%, pad: 20px, gap: 20px, bg: $StudioTokens.surface.base) {
        ColorField(hdr: true, exposure: "+1.50 EV", w: 480px)
        LogConsole(rows: [{ id: 1, time: "12:34:56.789", level: .Success, message: "Renderer initialized", repeats: 1234 }], filters: false)
        TimelineEditor(ruler: [{ id: "23", x: 48px, major: true, label: "01:23:45:12" }], h: 130px)
    }
}
"#;
    let app_readouts = ["1 / 2", "1 / 2"];
    for (name, source, viewport, labels) in [
        (
            "hud",
            game,
            [1040, 780],
            &[
                "36 / 100",
                "27 / 50",
                "NE 042°",
                "E 128 · N 064 · 1x",
                "K / D / A",
                "Callsign",
                "Navigator",
                "Return to the dock.",
                "Reach the dock",
                "Recover the key",
                "Signal",
            ][..],
        ),
        ("app", app, [580, 230], &app_readouts[..]),
        (
            "studio",
            studio,
            [960, 400],
            &["+1.50 EV", "01:23:45:12", "Success", "×1234"][..],
        ),
    ] {
        let mut ui = mount_dynamic_scene(source, viewport, 1.0, Direction::Ltr, |_| {});
        let size = [viewport[0] as f32, viewport[1] as f32];
        let baseline = painted_glyphs(&mut ui, labels, 1.0);
        let mut gpu = GoldenRenderer::new().unwrap();
        ui.pump(Duration::ZERO).unwrap();
        let baseline_image = gpu.capture(&ui, viewport).unwrap().image;
        let environment = SurfaceEnvironment::new(ViewportMetrics::new(size), 1.0, 1.0);
        for (direction, factor) in [
            (Direction::Rtl, 1.0),
            (Direction::Rtl, 2.0),
            (Direction::Ltr, 2.0),
            (Direction::Ltr, 1.0),
        ] {
            let env = environment.with_font_scale(factor);
            ui.store.set_system_locale(
                Some(if direction.is_rtl() { "ar" } else { "en-US" }),
                direction,
            );
            ui.store.set_surface_environment(&ui.tree, ui.root(), env);
            ui.set_viewport(env.viewport);
            ui.pump(Duration::ZERO).unwrap();
            assert_eq!(ui.tree.root_direction(), direction);
            let scaled = painted_glyphs(&mut ui, labels, factor);
            for ((label, base), actual) in labels.iter().zip(&baseline).zip(&scaled) {
                for (&(glyph, ppem), &(actual_glyph, actual_ppem)) in base.iter().zip(actual) {
                    if name != "hud" || labels[..5].contains(label) {
                        assert_eq!(glyph, actual_glyph, "{label} {direction:?} {factor}x");
                    }
                    assert!(
                        (f32::from(actual_ppem) - factor * f32::from(ppem)).abs() <= 1.0,
                        "{label}: {actual_ppem} vs {ppem} at {factor}x"
                    );
                }
            }
            if factor == 2.0 && name == "studio" {
                painted_glyphs(&mut ui, &["12:34:56.789"], factor);
            }
            if name == "studio" {
                let severity = ui.tree.node_ids().find(|&node| {
                    matches!(ui.tree.text_content(node), Some(fret_core::text::TextContent::Plain(text)) if text == "Success")
                }).expect("success severity cell");
                let repeat = ui
                    .mounted()
                    .unwrap()
                    .live_nodes()
                    .find(|&node| ui.mounted().unwrap().part(node) == Some("repeats"))
                    .expect("LogConsole repeats part");
                let severity = ui.tree.bounds(severity).unwrap();
                let repeat = ui.tree.bounds(repeat).unwrap();
                assert!((severity.width - 58.0 * factor).abs() <= 1.0);
                assert!((repeat.width - 58.0 * factor).abs() <= 1.0);
                assert_eq!(repeat.x < severity.x, direction.is_rtl());
            }
            ui.pump(Duration::ZERO).unwrap();
            let image = gpu.capture(&ui, viewport).unwrap().image;
            if factor == 1.0 && !direction.is_rtl() {
                assert_eq!(image.bytes(), baseline_image.bytes(), "{name} 1x LTR reset");
            } else {
                assert_ne!(
                    image.bytes(),
                    baseline_image.bytes(),
                    "{name} {direction:?} {factor}x"
                );
            }
            if factor == 2.0 && direction.is_rtl() {
                maybe_save_artifact(&format!("z4c_{name}_rtl_2x"), &image);
            }
        }
    }
}

#[path = "fixtures/packages.rs"]
mod package_fixtures;
