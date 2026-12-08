#![cfg(feature = "registry-goldens")]

use std::{
    env,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use fret_core::{
    InputEvent, KeyCode, KeyStroke, Modifiers, layout::Direction, paint::PaintCache, text::Blob,
};
use fret_data::{
    DataStore,
    asset::{
        AssetBytes, AssetUri, CompositeAssetProvider, LoadOutcome, MemoryAssetProvider,
        load_blueprint,
    },
};
use fret_game::{
    materials::UI_PARTICLES,
    particles::{
        ColorCurve, EmitterConfig, ParticleBlend, ParticleInit, ParticleShape, UiParticlePool,
    },
};
use fret_render::{BorderWidths, ClipShape, Color, Corners, DrawCmd, DrawList, QuadPaint, Rect};
use fret_test::{
    FretTester,
    golden::{CpuGoldenRenderer, GoldenRenderer, GoldenTolerance, RgbaImage, wgpu},
};
use fret_tooling::{
    oracle::{OracleStatus, OracleVerdict, inspect_drawlist_focus},
    standard_tags,
};
use fret_ui_assets::BuiltinAssetProvider;

const INTER: &[u8] = include_bytes!("../assets/fret-ui-app/fonts/InterVariable.ttf");
const MONO: &[u8] = include_bytes!("../assets/fret-ui-app/fonts/JetBrainsMonoVariable.ttf");

fn maybe_save_artifact(name: &str, image: &RgbaImage) {
    let Ok(dir) = env::var("FRET_SAVE_W2_ARTIFACTS") else {
        return;
    };
    if dir.is_empty() {
        return;
    }
    let path: PathBuf = Path::new(&dir).join(format!("{name}.png"));
    image.save_png(&path).expect("save golden artifact PNG");
}

fn mount_story(
    source: &str,
    viewport: [u32; 2],
    dpi: f32,
    direction: Direction,
    store: DataStore,
) -> FretTester {
    let mut memory = MemoryAssetProvider::default();
    memory
        .insert("scene.fret", AssetBytes::Shared(source.as_bytes().into()))
        .unwrap();
    let mut assets = CompositeAssetProvider::new(memory, BuiltinAssetProvider::new()).unwrap();
    let uri = AssetUri::new("scene.fret").unwrap();
    let LoadOutcome::Ready(blueprint) = load_blueprint(&mut assets, &uri).unwrap() else {
        panic!("embedded asset load unexpectedly pending");
    };
    let mut store = store;
    store.set_system_locale(
        Some(if direction == Direction::Rtl {
            "ar"
        } else {
            "en-US"
        }),
        direction,
    );
    let tags = standard_tags();
    let mut ui = FretTester::mount_with_store(
        blueprint,
        "Scene",
        (viewport[0] as f32, viewport[1] as f32),
        &tags,
        store,
    )
    .unwrap();
    ui.text_cache().font_collection_mut().clear();
    for bytes in [INTER, MONO] {
        assert_eq!(
            ui.text_cache()
                .register_font_blob(Blob::new(Arc::new(bytes))),
            1
        );
    }
    ui.set_scale_factor(dpi).unwrap();
    ui.set_screen_overlay(true);
    ui
}

#[test]
fn gpu_cpu_parity_app_controls_light_dark_hc_and_rtl() {
    let source = r#"
@fret(1)
import "@fret-ui/app/components/button.fret" as app
import "@fret-ui/app/components/switch.fret" as app_sw
import "@fret-ui/app/components/slider.fret" as app_sl
import "@fret-ui/app/themes/light.fret"
theme light @theme(palette: "light") { import "@fret-ui/app/themes/light.fret" }
theme dark @theme(palette: "dark") { import "@fret-ui/app/themes/dark.fret" }
theme high_contrast @theme(contrast: true) { import "@fret-ui/app/themes/high_contrast.fret" }
state enabled: Bool = true
state volume: Number = 65
export template Scene {
    col {
        width: 320px
        height: 168px
        padding: 14px
        gap: 10px
        bg: $(surface.base)
        direction: $(locale.dir)
        row {
            gap: 8px
            align-items: "center"
            app::Button(label: "Save", variant: Solid)
            app::Button(label: "Cancel", variant: Secondary)
        }
        app_sw::Switch(label: "Hardware Acceleration", checked <=> enabled)
        app_sl::Slider(label: "Volume", value <=> volume, min: 0, max: 100)
    }
}
"#;
    let mut gpu = GoldenRenderer::new().unwrap();
    let mut cpu = CpuGoldenRenderer::default();
    let parity = GoldenTolerance {
        max_channel_delta: 6,
        max_differing_pixels: 900,
    };

    for (theme, direction, name) in [
        ("light", Direction::Ltr, "w2b_app_light_ltr"),
        ("dark", Direction::Ltr, "w2b_app_dark_ltr"),
        ("high_contrast", Direction::Ltr, "w2b_app_hc_ltr"),
        ("dark", Direction::Rtl, "w2b_app_dark_rtl"),
    ] {
        let mut ui = mount_story(source, [320, 168], 1.0, direction, DataStore::new());
        ui.with_mount(|tree, store, _, mount| {
            mount.set_themes(tree, store, [theme.into()]).unwrap()
        })
        .unwrap();
        ui.pump(Duration::ZERO).unwrap();
        ui.pump(Duration::from_millis(250)).unwrap();

        let resting_draw = ui.draw_list().clone();
        let cpu_img = cpu.capture(&ui).unwrap();
        let gpu_img = gpu.capture(&ui, cpu_img.image.size()).unwrap();
        maybe_save_artifact(name, &gpu_img.image);
        gpu_img.assert_cpu_parity(name, &cpu_img, parity).unwrap();

        // Tab to the primary button and verify FRT-RT-009 DrawList focus indicator.
        let tab = InputEvent::KeyDown {
            stroke: KeyStroke::logical(KeyCode::Tab, Modifiers::default()),
            repeat: false,
        };
        ui.dispatch(tab);
        ui.pump(Duration::from_millis(16)).unwrap();
        let focused_draw = ui.draw_list().clone();
        let focused_gpu = gpu.capture(&ui, cpu_img.image.size()).unwrap();
        if theme == "dark" && direction == Direction::Ltr {
            maybe_save_artifact("w2b_app_dark_focused", &focused_gpu.image);
        }
        let backdrop = if theme == "light" {
            Color::from_srgb8(250, 250, 250, 255)
        } else {
            Color::from_srgb8(18, 18, 18, 255)
        };
        let finding = inspect_drawlist_focus(
            &ui.tree,
            ui.root(),
            Rect::new(0.0, 0.0, 320.0, 168.0),
            &resting_draw,
            &focused_draw,
            &PaintCache::new(),
            backdrop,
        )
        .expect("focused button produces FRT-RT-009 finding");
        assert_eq!(
            finding.verdict,
            OracleVerdict::Pass,
            "{name} FRT-RT-009 failed: {finding:?}"
        );
        assert_eq!(finding.status, OracleStatus::Enforced);
    }
}

#[test]
fn gpu_cpu_parity_studio_workbench_dense_rows() {
    let source = r#"
@fret(1)
import "@fret-ui/studio/components/property_row.fret" as prop
import "@fret-ui/studio/components/scrub_number.fret" as scrub
import "@fret-ui/studio/components/vec3_row.fret" as vec3
import "@fret-ui/studio/themes/dark.fret"
theme dark @theme(palette: "dark") { import "@fret-ui/studio/themes/dark.fret" }
theme high_contrast @theme(contrast: true) { import "@fret-ui/studio/themes/high_contrast.fret" }
state exposure: Number = 1.25
state px: Number = 12.5
state py: Number = -4.0
state pz: Number = 0.75
export template Scene {
    col {
        width: 320px
        height: 112px
        padding: 10px
        gap: 6px
        bg: $(surface.panel)
        prop::PropertyRow(label: "Exposure") {
            slot control {
                scrub::ScrubNumber(target <=> exposure, label: "EV", min: -4, max: 8)
            }
        }
        vec3::Vec3Row(label: "Position", x <=> px, y <=> py, z <=> pz)
    }
}
"#;
    let mut gpu = GoldenRenderer::new().unwrap();
    let mut cpu = CpuGoldenRenderer::default();
    let parity = GoldenTolerance {
        max_channel_delta: 8,
        max_differing_pixels: 1200,
    };

    for (theme, name) in [
        ("dark", "w2b_studio_dark_125x"),
        ("high_contrast", "w2b_studio_hc_125x"),
    ] {
        let mut ui = mount_story(source, [320, 112], 1.25, Direction::Ltr, DataStore::new());
        ui.with_mount(|tree, store, _, mount| {
            mount.set_themes(tree, store, [theme.into()]).unwrap()
        })
        .unwrap();
        ui.pump(Duration::ZERO).unwrap();
        ui.pump(Duration::from_millis(250)).unwrap();

        let cpu_img = cpu.capture(&ui).unwrap();
        let gpu_img = gpu.capture(&ui, cpu_img.image.size()).unwrap();
        maybe_save_artifact(name, &gpu_img.image);
        gpu_img.assert_cpu_parity(name, &cpu_img, parity).unwrap();
    }
}

#[test]
fn gpu_cpu_parity_game_hud_surface_and_particle_fallback() {
    let source = r#"
@fret(1)
import "@fret-ui/hud/index.fret" as hud
export template Scene {
    col {
        width: 360px
        height: 196px
        padding: 12px
        gap: 10px
        bg: #101521
        hud::DialogBox(
            speaker: "Vanguard",
            line: "Hold the ridge until the orbital drop clears.",
            show_advance: true,
            advance_label: "Continue",
        )
        hud::Hotbar(
            slots: [
                { id: "q", label: "Q Slash", cooldown: 0.0 },
                { id: "e", label: "E Dash", cooldown: 0.45 },
                { id: "r", label: "R Nova", cooldown: 0.0 },
            ],
            current: "q",
        )
    }
}
"#;
    let mut gpu = GoldenRenderer::new().unwrap();
    let mut cpu = CpuGoldenRenderer::default();
    let mut ui = mount_story(source, [360, 196], 1.0, Direction::Ltr, DataStore::new());
    ui.pump(Duration::ZERO).unwrap();

    let cpu_img = cpu.capture(&ui).unwrap();
    let gpu_img = gpu.capture(&ui, cpu_img.image.size()).unwrap();
    maybe_save_artifact("w2b_game_hud_surface", &gpu_img.image);
    gpu_img
        .assert_cpu_parity(
            "w2b_game_hud_surface",
            &cpu_img,
            GoldenTolerance {
                max_channel_delta: 6,
                max_differing_pixels: 1200,
            },
        )
        .unwrap();

    // Also verify CPU fallback `emit_draw_list` renders cleanly via GPU draw-list capture.
    let mut pool = UiParticlePool::with_capacity(16, 42);
    pool.emit_burst(12, &EmitterConfig::spark_burst([160.0, 96.0]));
    pool.step(0.08, &[]);
    let mut list = DrawList::new();
    list.push_quad(
        Rect::new(0.0, 0.0, 320.0, 192.0),
        Color::from_srgb8(14, 18, 28, 255),
        BorderWidths::default(),
        1.0,
        QuadPaint::default(),
    );
    assert_eq!(pool.emit_draw_list(&mut list, None, 1.0), 12);
    let fallback_capture = gpu.capture_draw_list(&list, [320, 192], 1.0).unwrap();
    maybe_save_artifact("w2b_particles_cpu_fallback", &fallback_capture.image);
    assert!(fallback_capture.image.bytes().iter().any(|&c| c > 120));
}

#[test]
fn gpu_ui_particles_vertex_pulled_shader_clipped_mixed_alpha_and_additive() {
    const SIZE: [u32; 2] = [320, 200];
    let mut gpu = GoldenRenderer::new().unwrap();

    // 1. Register UI_PARTICLES (`fs_main` + `fs_atlas`) on real GPU hardware (proves Naga & pipeline!).
    let storage_layout = gpu
        .device()
        .create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("ui_particles storage"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Storage { read_only: true },
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });
    let atlas_layout = gpu
        .device()
        .create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("ui_particles atlas"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });

    let material_main = gpu.register_vertex_pulled_material(
        UI_PARTICLES.id,
        UI_PARTICLES.wgsl,
        "fs_main",
        [Some(&storage_layout), None, None],
    );
    let material_atlas = gpu.register_vertex_pulled_material(
        "fret.game.ui_particles.atlas",
        UI_PARTICLES.wgsl,
        "fs_atlas",
        [Some(&storage_layout), Some(&atlas_layout), None],
    );

    // 2. Build a showcase particle pool with all procedural shapes + mixed alpha & additive + corner clip probe.
    let mut pool = UiParticlePool::with_capacity(32, 7);
    type ParticleSpec = ([f32; 2], f32, ParticleShape, ParticleBlend, [f32; 4]);
    let specs: &[ParticleSpec] = &[
        // SoftDisc (alpha)
        (
            [64.0, 68.0],
            36.0,
            ParticleShape::SoftDisc,
            ParticleBlend::Alpha,
            [0.95, 0.25, 0.25, 1.0],
        ),
        // HardDisc (alpha)
        (
            [124.0, 68.0],
            34.0,
            ParticleShape::HardDisc,
            ParticleBlend::Alpha,
            [0.2, 0.85, 0.4, 1.0],
        ),
        // Ring (alpha, hollow center)
        (
            [188.0, 68.0],
            38.0,
            ParticleShape::Ring { thickness: 0.32 },
            ParticleBlend::Alpha,
            [0.25, 0.72, 1.0, 1.0],
        ),
        // Diamond (alpha)
        (
            [252.0, 68.0],
            36.0,
            ParticleShape::Diamond,
            ParticleBlend::Alpha,
            [1.0, 0.78, 0.15, 1.0],
        ),
        // 5-point Star (alpha)
        (
            [76.0, 136.0],
            42.0,
            ParticleShape::Star { points: 5 },
            ParticleBlend::Alpha,
            [1.0, 0.85, 0.2, 1.0],
        ),
        // Two overlapping additive Glows over the dark blue panel (sum must exceed single glow!)
        (
            [160.0, 136.0],
            54.0,
            ParticleShape::Glow,
            ParticleBlend::Additive,
            [0.35, 0.65, 1.0, 0.9],
        ),
        (
            [160.0, 136.0],
            42.0,
            ParticleShape::Glow,
            ParticleBlend::Additive,
            [0.9, 0.35, 0.1, 0.9],
        ),
        // Quad (alpha)
        (
            [244.0, 136.0],
            32.0,
            ParticleShape::Quad,
            ParticleBlend::Alpha,
            [0.85, 0.4, 1.0, 1.0],
        ),
        // Corner-clip probe centered right on the top-left rounded corner (16, 16) -> outside arc MUST stay clipped!
        (
            [16.0, 16.0],
            36.0,
            ParticleShape::HardDisc,
            ParticleBlend::Alpha,
            [1.0, 0.1, 0.6, 1.0],
        ),
    ];
    pool.spawn_with(specs.len(), |_, i| {
        let (position, size, particle_shape, blend, color) = specs[i];
        ParticleInit {
            position,
            size,
            lifetime: 2.0,
            particle_shape,
            blend,
            color_curve: ColorCurve::constant(color),
            ..Default::default()
        }
    });

    let mut upload = Vec::new();
    let count = pool.append_gpu_bytes(&mut upload);
    assert_eq!(count as usize, specs.len());
    let buffer = gpu.device().create_buffer(&wgpu::BufferDescriptor {
        label: Some("ui_particles storage buffer"),
        size: upload.len().max(64) as u64,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    gpu.queue().write_buffer(&buffer, 0, &upload);
    let storage_group = gpu.device().create_bind_group(&wgpu::BindGroupDescriptor {
        label: None,
        layout: &storage_layout,
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: buffer.as_entire_binding(),
        }],
    });
    assert!(gpu.set_material_bind_group(material_main, 1, storage_group));

    let panel = Rect::new(16.0, 16.0, 288.0, 168.0);
    let mut list = DrawList::new();
    // Outer canvas backdrop
    list.push_quad(
        Rect::new(0.0, 0.0, SIZE[0] as f32, SIZE[1] as f32),
        Color::from_srgb8(10, 12, 18, 255),
        BorderWidths::default(),
        1.0,
        QuadPaint::default(),
    );
    // Rounded UI panel
    list.push_quad(
        panel,
        Color::from_srgb8(24, 30, 44, 255),
        BorderWidths::all(1.5),
        1.0,
        QuadPaint {
            border_color: Color::from_srgb8(76, 92, 122, 255),
            corners: Corners::all(20.0),
            decoration: None,
        },
    );
    // Rounded clip scope: all 9 mixed alpha+additive particles emitted in ONE CustomMaterial call!
    list.push(DrawCmd::PushClip(ClipShape::new(panel, Corners::all(20.0))));
    assert!(pool.emit_vertex_pulled_material(&mut list, panel, material_main, 0, 1.0));
    list.push(DrawCmd::PopClip);

    let capture = gpu.capture_draw_list(&list, SIZE, 1.0).unwrap();
    maybe_save_artifact("w2b_ui_particles_gpu", &capture.image);
    assert_eq!(capture.stats.custom_materials, 1);

    let px = |x, y| capture.image.pixel(x, y).unwrap();
    // 1. Outside rounded top-left corner at (18, 18): corner particle MUST be strictly clipped to canvas!
    let outside_corner = px(18, 18);
    assert!(
        outside_corner[0] < 30 && outside_corner[2] < 40,
        "corner particle leaked outside rounded clip arc: {outside_corner:?}"
    );
    // 2. Inside rounded top-left corner at (26, 26): magenta corner particle IS visible!
    let inside_corner = px(26, 26);
    assert!(
        inside_corner[0] > 200 && inside_corner[2] > 150,
        "corner particle missing inside clip: {inside_corner:?}"
    );
    // 3. HardDisc green center at (124, 68)
    let hard_disc = px(124, 68);
    assert!(
        hard_disc[1] > 210 && hard_disc[0] < 140,
        "hard disc: {hard_disc:?}"
    );
    // 4. Ring hollow center at (188, 68) == dark panel bg, rim at (204, 68) == bright cyan!
    let ring_center = px(188, 68);
    let ring_rim = px(204, 68);
    assert!(
        ring_center[0] < 40 && ring_center[1] < 45 && ring_center[2] < 60,
        "ring center not hollow: {ring_center:?}"
    );
    assert!(
        ring_rim[2] > 220 && ring_rim[1] > 180,
        "ring rim not lit: {ring_rim:?}"
    );
    // 5. Star center at (76, 136) == bright gold
    let star_center = px(76, 136);
    assert!(
        star_center[0] > 230 && star_center[1] > 200,
        "star center: {star_center:?}"
    );
    // 6. Overlapping additive glows at (160, 136): bright warm white (both RGB channels summed > 220)!
    let glow_sum = px(160, 136);
    assert!(
        glow_sum[0] > 220 && glow_sum[1] > 220 && glow_sum[2] > 220,
        "additive glow sum did not brighten both channels: {glow_sum:?}"
    );

    // 3. Verify `fs_atlas` flipbook frame sampling on real GPU with a 2x2 RGBA8 sRGB atlas!
    let atlas_tex = gpu.device().create_texture(&wgpu::TextureDescriptor {
        label: Some("ui_particles flipbook atlas"),
        size: wgpu::Extent3d {
            width: 2,
            height: 2,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8UnormSrgb,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    // 2x2 quadrants: TL=Red, TR=Green, BL=Blue, BR=Yellow (opaque premultiplied).
    let texels: [u8; 16] = [
        255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 0, 255,
    ];
    gpu.queue().write_texture(
        atlas_tex.as_image_copy(),
        &texels,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(8),
            rows_per_image: Some(2),
        },
        wgpu::Extent3d {
            width: 2,
            height: 2,
            depth_or_array_layers: 1,
        },
    );
    let atlas_view = atlas_tex.create_view(&Default::default());
    let sampler = gpu.device().create_sampler(&wgpu::SamplerDescriptor {
        mag_filter: wgpu::FilterMode::Nearest,
        min_filter: wgpu::FilterMode::Nearest,
        ..Default::default()
    });
    let atlas_group = gpu.device().create_bind_group(&wgpu::BindGroupDescriptor {
        label: None,
        layout: &atlas_layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(&atlas_view),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::Sampler(&sampler),
            },
        ],
    });
    let mut flip_pool = UiParticlePool::with_capacity(4, 9);
    flip_pool.spawn_with(1, |_, _| ParticleInit {
        position: [32.0, 32.0],
        size: 40.0,
        lifetime: 2.0,
        particle_shape: ParticleShape::Flipbook {
            uv_rect: [0.0, 0.0, 1.0, 1.0],
            cols: 2,
            rows: 2,
            fps: 4.0,
            looping: false,
        },
        ..Default::default()
    });
    // Advance 0.25s -> frame index 1 (TR = Green!).
    flip_pool.step(0.25, &[]);
    let mut flip_bytes = Vec::new();
    assert_eq!(flip_pool.append_gpu_bytes(&mut flip_bytes), 1);
    let flip_buf = gpu.device().create_buffer(&wgpu::BufferDescriptor {
        label: Some("flipbook buffer"),
        size: 64,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    gpu.queue().write_buffer(&flip_buf, 0, &flip_bytes);
    let flip_storage = gpu.device().create_bind_group(&wgpu::BindGroupDescriptor {
        label: None,
        layout: &storage_layout,
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: flip_buf.as_entire_binding(),
        }],
    });
    assert!(gpu.set_material_bind_group(material_atlas, 1, flip_storage));
    assert!(gpu.set_material_bind_group(material_atlas, 2, atlas_group));
    let mut flip_list = DrawList::new();
    assert!(flip_pool.emit_vertex_pulled_material(
        &mut flip_list,
        Rect::new(0.0, 0.0, 64.0, 64.0),
        material_atlas,
        0,
        1.0,
    ));
    let flip_capture = gpu.capture_draw_list(&flip_list, [64, 64], 1.0).unwrap();
    let center = flip_capture.image.pixel(32, 32).unwrap();
    assert!(
        center[1] > 240 && center[0] < 15 && center[2] < 15 && center[3] > 240,
        "flipbook frame 1 should sample green quadrant, got {center:?}"
    );
}
