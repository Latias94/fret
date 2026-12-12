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
use fret_data::DataStore;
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
    let blueprint = crate::package_fixtures::fixture(source);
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
    let mut gpu = GoldenRenderer::new().unwrap();
    let mut cpu = CpuGoldenRenderer::default();
    let parity = GoldenTolerance {
        max_channel_delta: 6,
        max_differing_pixels: 900,
    };

    let mut seen_backgrounds = Vec::new();
    for (theme, direction, name) in [
        ("light", Direction::Ltr, "w2b_app_light_ltr"),
        ("dark", Direction::Ltr, "w2b_app_dark_ltr"),
        ("high_contrast", Direction::Ltr, "w2b_app_hc_ltr"),
        ("dark", Direction::Rtl, "w2b_app_dark_rtl"),
    ] {
        let source = format!(
            r#"@fret(1)

import "@fret_ui/app/components/button.fret" as app

import "@fret_ui/app/components/switch.fret" as app_sw

import "@fret_ui/app/components/slider.fret" as app_sl

import {{ AppTokens, light }} from "@fret_ui/app/themes/light.fret"

import {{ dark }} from "@fret_ui/app/themes/dark.fret"

import {{ high_contrast }} from "@fret_ui/app/themes/high_contrast.fret"

state enabled: Bool = true

state volume: Number = 65

export component Scene() {{
    col(w: 320px, h: 168px, pad: 14px, gap: 10px, bg: $AppTokens.surface.base) @theme(apply: {theme}) {{
        row(gap: 8px, align_y: .center) {{
            app::Button(label: "Save", variant: .Solid)
            app::Button(label: "Cancel", variant: .Secondary)
        }}
        app_sw::Switch(label: "Hardware Acceleration", checked <=> enabled)
        app_sl::Slider(label: "Volume", value <=> volume, min: 0, max: 100)
    }}
}}
"#
        );
        let mut ui = mount_story(&source, [320, 168], 1.0, direction, DataStore::new());
        ui.pump(Duration::ZERO).unwrap();
        ui.pump(Duration::from_millis(250)).unwrap();

        let scene_root = ui.tree.children(ui.root())[0];
        let backdrop = ui.tree.style(scene_root).unwrap().background;
        if direction == Direction::Ltr {
            seen_backgrounds.push((theme, backdrop));
        }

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
    assert_ne!(
        seen_backgrounds[0].1, seen_backgrounds[1].1,
        "light and dark themes must resolve distinct root backgrounds"
    );
    assert_ne!(
        seen_backgrounds[1].1, seen_backgrounds[2].1,
        "dark and high_contrast themes must resolve distinct root backgrounds"
    );
}

#[test]
fn gpu_cpu_parity_studio_workbench_dense_rows() {
    let mut gpu = GoldenRenderer::new().unwrap();
    let mut cpu = CpuGoldenRenderer::default();
    let parity = GoldenTolerance {
        max_channel_delta: 8,
        max_differing_pixels: 1200,
    };

    let mut seen_backgrounds = Vec::new();
    for (theme, name) in [
        ("studio_dark", "w2b_studio_dark_125x"),
        ("studio_high_contrast", "w2b_studio_hc_125x"),
    ] {
        let source = format!(
            r#"@fret(1)

import "@fret_ui/studio/components/property_row.fret" as prop

import "@fret_ui/studio/components/scrub_number.fret" as scrub

import "@fret_ui/studio/components/vec3_row.fret" as vec3

import {{ StudioTokens, studio_dark }} from "@fret_ui/studio/themes/dark.fret"

import {{ studio_high_contrast }} from "@fret_ui/studio/themes/high_contrast.fret"

state exposure: Number? = 1.25

state px: Number? = 12.5

state py: Number? = -4.0

state pz: Number? = 0.75

export component Scene() {{
    col(w: 320px, h: 112px, pad: 10px, gap: 6px, bg: $StudioTokens.surface.panel) @theme(apply: {theme}) {{
        prop::PropertyRow(label: "Exposure") {{
            fill control(field_label: _, field_reason: _, field_disabled: _, field_readonly: _) {{
                scrub::ScrubNumber(value <=> exposure, label: "EV", min: -4, max: 8)
            }}
        }}
        vec3::Vec3Row(label: "Position", x <=> px, y <=> py, z <=> pz)
    }}
}}
"#
        );
        let mut ui = mount_story(&source, [320, 112], 1.25, Direction::Ltr, DataStore::new());
        ui.pump(Duration::ZERO).unwrap();
        ui.pump(Duration::from_millis(250)).unwrap();

        let scene_root = ui.tree.children(ui.root())[0];
        seen_backgrounds.push(ui.tree.style(scene_root).unwrap().background);
        let cpu_img = cpu.capture(&ui).unwrap();
        let gpu_img = gpu.capture(&ui, cpu_img.image.size()).unwrap();
        maybe_save_artifact(name, &gpu_img.image);
        gpu_img.assert_cpu_parity(name, &cpu_img, parity).unwrap();
    }
    assert_ne!(
        seen_backgrounds[0], seen_backgrounds[1],
        "studio_dark and studio_high_contrast must resolve distinct panel backgrounds"
    );
}

#[test]
fn gpu_cpu_parity_game_hud_surface_and_particle_fallback() {
    let source = r#"@fret(1)

import "@fret_ui/hud_recipes/index.fret" as hud

export component Scene() {
    col(w: 360px, h: 196px, pad: 12px, gap: 10px, bg: #101521) {
        hud::DialogBox(
            speaker: "Vanguard",
            line: "Hold the ridge until the orbital drop clears.",
            show_advance: true,
            advance_label: "Continue",
        )
        hud::Hotbar(slots: [
                { id: 1u64, label: "Q Slash", cooldown: 0.0 },
                { id: 3u64, label: "E Dash", cooldown: 0.45 },
                { id: 4u64, label: "R Nova", cooldown: 0.0 },
            ], current: 1u64)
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

#[test]
fn gpu_cpu_parity_per_edge_borders_pixel_snap_and_nearest_scale_down() {
    use fret_core::UiTree;
    use fret_data::runtime::BundleMountOptions;
    use fret_render::{BorderColors, TextureFit, TextureId, TextureSampling};
    use fret_tooling::project::{MemoryPackageFs, compile_project};

    const MANIFEST: &str = r#"[package]
name = "fixture"
version = "1.0.0"
role = "app"
entry = "src/main.fret"
"#;
    const PNG_1X1: &[u8] = &[
        0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, b'I', b'H', b'D',
        b'R', 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F,
        0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0A, b'I', b'D', b'A', b'T', 0x78, 0x9C, 0x63, 0x00,
        0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00, 0x00, 0x00, 0x00, b'I',
        b'E', b'N', b'D', 0xAE, 0x42, 0x60, 0x82,
    ];
    let source = r#"@fret(1)

export component Scene() {
    row(w: 160px, h: 80px, pad: 8px, gap: 12px, bg: #10141c, align_y: .center) {
        frame(
            w: 56px,
            h: 56px,
            bg: #1e2633,
            radius: 6px,
            border_width: 4px,
            border_top_color: #ff2020,
            border_right_color: #20ff20,
            border_bottom_color: #2060ff,
            border_left_color: #ffe020,
            pixel_snap: .auto,
        )
        image(
            asset("assets/sprite.png"),
            w: 48px,
            h: 48px,
            fit: .scale_down,
            sampling: .nearest,
            pixel_snap: .none,
        )
    }
}
"#;
    let mut fs = MemoryPackageFs::new();
    fs.insert_text("fixture/fret.toml", MANIFEST);
    fs.insert_text("fixture/src/main.fret", source);
    fs.insert_bytes("fixture/assets/sprite.png", PNG_1X1.to_vec());
    let compiled = compile_project(&fs, Path::new("fixture"), |path| {
        path.to_string_lossy().into_owned()
    })
    .expect("compile fixture package");
    assert!(
        compiled
            .diagnostics
            .iter()
            .all(|d| d.severity != fret_tooling::Severity::Error),
        "unexpected compiler errors: {:?}",
        compiled.diagnostics
    );
    let bundle = compiled.bundle.expect("compiled FretBundle");
    let tex = TextureId(77);
    let textures = [(bundle.asset(0).expect("sprite image asset").digest, tex)];
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mounted = bundle
        .mount(
            "Scene",
            &mut tree,
            &mut store,
            BundleMountOptions {
                textures: &textures,
                ..Default::default()
            },
        )
        .expect("mount Scene bundle");
    let root = mounted.root();
    let mut ui = FretTester::new(tree, store, root, (160.0, 80.0));
    ui.set_scale_factor(1.5).unwrap();
    ui.pump(Duration::ZERO).unwrap();

    // Verify DrawList carries the exact 4-edge BorderColors, ScaleDown fit, and Nearest sampling.
    let scene_root = ui.tree.children(root)[0];
    let root_children = ui.tree.children(scene_root);
    assert_eq!(root_children.len(), 2);
    let expected_borders = BorderColors {
        top: Color::from_srgb8(0xff, 0x20, 0x20, 0xff),
        right: Color::from_srgb8(0x20, 0xff, 0x20, 0xff),
        bottom: Color::from_srgb8(0x20, 0x60, 0xff, 0xff),
        left: Color::from_srgb8(0xff, 0xe0, 0x20, 0xff),
    };
    let emitted_borders = ui
        .draw_list()
        .commands()
        .iter()
        .find_map(|cmd| match cmd {
            DrawCmd::SdfQuad {
                paint: Some(paint), ..
            } => ui
                .draw_list()
                .quad_paint(*paint)?
                .decoration
                .and_then(|d| ui.draw_list().decoration(d))
                .and_then(|d| d.border_colors),
            _ => None,
        })
        .expect("4-edge border quad must emit BorderColors in DrawList");
    assert_eq!(emitted_borders, expected_borders);
    let (emitted_fit, emitted_sampling) = ui
        .draw_list()
        .commands()
        .iter()
        .find_map(|cmd| match cmd {
            DrawCmd::Sprite {
                paint: Some(paint), ..
            } => Some((
                ui.draw_list().texture_fit(*paint)?,
                ui.draw_list().texture_paint(*paint)?.sampling,
            )),
            _ => None,
        })
        .expect("image must emit Sprite with TexturePaint in DrawList");
    assert_eq!(emitted_fit, TextureFit::ScaleDown);
    assert_eq!(emitted_sampling, TextureSampling::Nearest);
    assert_eq!(
        ui.tree.texture_sampling(root_children[1]),
        TextureSampling::Nearest
    );

    let texels: &[u8] = &[
        0xe8, 0x38, 0x38, 0xff, // TL red
        0x38, 0xd8, 0x58, 0xff, // TR green
        0x38, 0x78, 0xf0, 0xff, // BL blue
        0xf0, 0xd0, 0x38, 0xff, // BR yellow
    ];
    let mut cpu = CpuGoldenRenderer::default();
    cpu.register_rgba8_texture(tex, 2, 2, texels);
    let mut gpu = GoldenRenderer::new().unwrap();
    gpu.register_rgba8_texture(tex, 2, 2, texels);
    let cpu_img = cpu.capture(&ui).unwrap();
    let gpu_img = gpu.capture(&ui, cpu_img.image.size()).unwrap();
    gpu_img
        .assert_cpu_parity(
            "w2b_borders_snap_nearest_scale_down",
            &cpu_img,
            GoldenTolerance {
                max_channel_delta: 4,
                max_differing_pixels: 40,
            },
        )
        .unwrap();
}

#[path = "fixtures/packages.rs"]
mod package_fixtures;
