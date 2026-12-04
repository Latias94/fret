use std::time::Duration;

use fret_core::{
    NodeKind, NodeStyle, UiTree,
    layout::{Direction, Length, Position},
};
use fret_data::DataStore;
use fret_render::{Color, DrawCmd};
use fret_test::{
    FretTester,
    golden::{CpuGoldenRenderer, GoldenRenderer, GoldenTolerance, RgbaImage, wgpu},
};

use super::fixture;

const SOLID: GoldenTolerance = GoldenTolerance {
    max_channel_delta: 2,
    max_differing_pixels: 0,
};

#[test]
fn gpu_backdrop_mask_and_sdf_quad() {
    let mut ui = fixture(
        r#"
        @fret(1)

        template Scene {
            box {
                width: 96px
                height: 72px
                bg: #0000ff
                box {
                    position: "absolute"
                    inset-left: 0px
                    inset-top: 0px
                    width: 48px
                    height: 32px
                    bg: #000000
                }
                box {
                    position: "absolute"
                    inset-left: 48px
                    inset-top: 0px
                    width: 48px
                    height: 32px
                    bg: #ffffff
                }
                box {
                    position: "absolute"
                    inset-left: 32px
                    inset-top: 4px
                    width: 32px
                    height: 24px
                    radius: 4
                    backdrop-blur: 6
                }
                box {
                    position: "absolute"
                    inset-left: 8px
                    inset-top: 40px
                    width: 32px
                    height: 24px
                    isolate-layer: true
                    bg: #ff0000
                    box {
                        position: "absolute"
                        inset-left: 0px
                        inset-top: 0px
                        width: 16px
                        height: 24px
                        bg: #ffffff
                        blend-mode: "dst-in"
                    }
                }
                box {
                    position: "absolute"
                    inset-left: 56px
                    inset-top: 40px
                    width: 32px
                    height: 24px
                    radius: 7
                    bg: #00ff00
                    border-width: 3
                    border-color: #ffff00
                }
            }
        }
        "#,
        [96, 72],
        1.0,
        "en-US",
        Direction::Ltr,
    );
    ui.pump(Duration::ZERO).unwrap();
    assert!(
        ui.draw_list()
            .commands()
            .iter()
            .any(|command| matches!(command, DrawCmd::BackdropBlur { .. }))
    );
    assert!(ui.draw_list().commands().iter().any(|command| matches!(
        command,
        DrawCmd::PushLayer {
            blend_mode: fret_render::BlendMode::DstIn,
            ..
        }
    )));
    assert!(
        ui.draw_list()
            .commands()
            .iter()
            .any(|command| matches!(command, DrawCmd::SdfQuad { .. }))
    );
    let mut renderer = GoldenRenderer::new().unwrap();
    let capture = renderer.capture(&ui, [96, 72]).unwrap();
    capture
        .assert_probes(
            "mask-sdf-and-sharp-backdrop",
            &[
                ([47, 30], [0, 0, 0, 255]),
                ([48, 30], [255; 4]),
                ([16, 52], [255, 0, 0, 255]),
                ([30, 52], [0, 0, 255, 255]),
                ([56, 40], [0, 0, 255, 255]),
                ([72, 41], [255, 255, 0, 255]),
                ([72, 52], [0, 255, 0, 255]),
            ],
            SOLID,
        )
        .unwrap();
    // The seam averages black and white in linear light. Allow for sample-center and kernel rounding.
    capture
        .assert_probes(
            "linear-light-backdrop-seam",
            &[
                ([47, 16], [187, 187, 187, 255]),
                ([48, 16], [187, 187, 187, 255]),
            ],
            GoldenTolerance {
                max_channel_delta: 28,
                max_differing_pixels: 0,
            },
        )
        .unwrap();
}

#[test]
fn gpu_custom_material_and_interleaved_caller_pass() {
    const SIZE: [u32; 2] = [64, 48];
    let mut renderer = GoldenRenderer::new().unwrap();
    let material = renderer.register_quad_material(
        "@tests/solid-green",
        r"
        @vertex fn vs_main(@builtin(vertex_index) vertex: u32,
                           @builtin(instance_index) instance: u32) -> FretVertex {
            return fret_quad_vertex(vertex, instance, 0.0);
        }
        @fragment fn fs_main(input: FretVertex) -> @location(0) vec4<f32> {
            let item = fret_instances[input.instance];
            let alpha = fret_clip_coverage(input, item.clip) * fret_material_opacity(item);
            return fret_target_color(fret_premultiply(vec4<f32>(0.0, 1.0, 0.0, alpha)));
        }
    ",
    );
    let mut tree = UiTree::new();
    let root = tree.spawn(
        NodeKind::Box,
        rect_style([0, 0, SIZE[0], SIZE[1]], Color::from_srgb8(255, 0, 0, 255)),
    );
    let mut draw = |kind, bounds, color| {
        tree.spawn_child(root, kind, rect_style(bounds, color))
            .unwrap()
    };
    draw(
        NodeKind::RenderSlot { id: 7 },
        [6, 6, 32, 24],
        Color::TRANSPARENT,
    );
    draw(
        NodeKind::Custom {
            material,
            vertex_count: 4,
        },
        [16, 8, 40, 20],
        Color::TRANSPARENT,
    );
    draw(
        NodeKind::RenderSlot { id: 21 },
        [42, 12, 16, 20],
        Color::TRANSPARENT,
    );
    draw(NodeKind::Box, [32, 20, 16, 16], Color::WHITE);
    let mut ui = FretTester::new(tree, DataStore::new(), root, (64.0, 48.0));
    ui.set_screen_overlay(true);
    ui.pump(Duration::ZERO).unwrap();

    let host_pipeline = caller_pipeline(renderer.device());
    let mut slots = Vec::new();
    let capture = renderer
        .capture_with_slots(&ui, SIZE, |slot, pass| {
            slots.push((slot.id, slot.scissor_px));
            pass.set_pipeline(&host_pipeline);
            pass.draw(0..3, 0..1);
            // Recording must restore the viewport and scissor before drawing the next UI batch.
            pass.set_viewport(0.0, 0.0, 1.0, 1.0, 0.0, 1.0);
            pass.set_scissor_rect(0, 0, 1, 1);
        })
        .unwrap();
    let expected = RgbaImage::from_rgba8(
        SIZE,
        (0..SIZE[1])
            .flat_map(|y| {
                (0..SIZE[0]).flat_map(move |x| {
                    let inside = |[left, top, width, height]: [u32; 4]| {
                        (left..left + width).contains(&x) && (top..top + height).contains(&y)
                    };
                    if inside([32, 20, 16, 16]) {
                        [255; 4]
                    } else if inside([42, 12, 16, 20]) {
                        [0, 0, 255, 255]
                    } else if inside([16, 8, 40, 20]) {
                        [0, 255, 0, 255]
                    } else if inside([6, 6, 32, 24]) {
                        [0, 0, 255, 255]
                    } else {
                        [255, 0, 0, 255]
                    }
                })
            })
            .collect(),
    )
    .unwrap();
    capture
        .assert_pixels("custom-material-between-engine-slots", &expected, SOLID)
        .unwrap();
    assert_eq!(slots, [(7, [6, 6, 32, 24]), (21, [42, 12, 16, 20])]);
    assert_eq!(capture.stats.custom_materials, 1);
}

#[test]
fn gpu_cpu_parity_for_shared_primitives() {
    let mut ui = fixture(
        r#"
        @fret(1)

        template Scene {
            box {
                width: 112px
                height: 72px
                bg: #223249
                box {
                    position: "absolute"
                    inset-left: 6px
                    inset-top: 6px
                    width: 48px
                    height: 56px
                    bg: #467c9d
                    radius: 8
                    clip-children: true
                    border-width: 2
                    border-color: #ffd396
                    box {
                        position: "absolute"
                        inset-left: -8px
                        inset-top: 19px
                        width: 68px
                        height: 28px
                        bg: #e16f8cc0
                    }
                }
                text {
                    value: "Aa"
                    position: "absolute"
                    inset-left: 67px
                    inset-top: 24px
                    width: 34px
                    font-size: 20px
                    font-family: "Inter"
                    color: #fef7eb
                }
            }
        }
        "#,
        [112, 72],
        1.25,
        "en-US",
        Direction::Ltr,
    );
    ui.pump(Duration::ZERO).unwrap();
    assert_eq!(ui.draw_list().glyphs().len(), 2);
    let cpu = CpuGoldenRenderer::default().capture(&ui).unwrap();
    let gpu = GoldenRenderer::new()
        .unwrap()
        .capture(&ui, cpu.image.size())
        .unwrap();
    gpu.assert_cpu_parity(
        "fractional-dpi-quads-clip-and-text",
        &cpu,
        GoldenTolerance {
            // Covers SDF, clip, and GPU glyph gamma-darkening edges (~157 edge pixels on Metal at 1.25x).
            // Flat interior pixels still require zero outliers and channel delta <= 2.
            max_channel_delta: 4,
            max_differing_pixels: 180,
        },
    )
    .unwrap();
}

fn rect_style([x, y, width, height]: [u32; 4], color: Color) -> NodeStyle {
    NodeStyle::default().with(|style| {
        style.position = Position::Absolute;
        style.inset.start = Length::Px(x as f32);
        style.inset.top = Length::Px(y as f32);
        style.width = Length::Px(width as f32);
        style.height = Length::Px(height as f32);
        style.background = color;
    })
}

fn caller_pipeline(device: &wgpu::Device) -> wgpu::RenderPipeline {
    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("golden caller slot"),
        source: wgpu::ShaderSource::Wgsl(
            r"
            @vertex fn vertex(@builtin(vertex_index) index: u32) -> @builtin(position) vec4<f32> {
                let uv = vec2<f32>(f32((index << 1u) & 2u), f32(index & 2u));
                return vec4<f32>(uv * 2.0 - 1.0, 0.0, 1.0);
            }
            @fragment fn fragment() -> @location(0) vec4<f32> {
                return vec4<f32>(0.0, 0.0, 1.0, 1.0);
            }
        "
            .into(),
        ),
    });
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("golden caller slot"),
        layout: None,
        vertex: wgpu::VertexState {
            module: &shader,
            entry_point: Some("vertex"),
            compilation_options: Default::default(),
            buffers: &[],
        },
        fragment: Some(wgpu::FragmentState {
            module: &shader,
            entry_point: Some("fragment"),
            compilation_options: Default::default(),
            targets: &[Some(wgpu::TextureFormat::Rgba8UnormSrgb.into())],
        }),
        primitive: Default::default(),
        depth_stencil: None,
        multisample: Default::default(),
        multiview_mask: None,
        cache: None,
    })
}
