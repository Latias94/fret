#![cfg(feature = "registry-goldens")]

use std::{
    env,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use fret_core::{
    InputEvent, KeyCode, KeyStroke, Modifiers,
    layout::{Direction, ViewportMetrics},
    paint::PaintCache,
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
use fret_render::{Color, Rect};
use fret_test::{
    FretTester,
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
    let dir = Path::new(&dir);
    let _ = std::fs::create_dir_all(dir);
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
    ui.tree.set_reduced_motion(true);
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
