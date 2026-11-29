use std::sync::Arc;

use fret_bench::{Gpu, Report, measure, sample, wanted, warmup};
use fret_core::{
    NodeId, NodeKind, NodeStyle, UiTree,
    layout::{EdgeInsets, Length, Position},
    paint::extract_draw_list,
    text::TextStyle,
};
use fret_data::{DataStore, UiValue, expr::CompiledExpr};
use fret_render::{Color, DrawList, UiSurface};
use fret_wgpu::{
    FrameStats, PassTargetKey, WgpuUiRenderer, atlas::FontSource, ortho_projection,
    renderer::InstanceUpload,
};

use super::{layout_with_text, spawn_child, text_cache};

const SIDE: u32 = 100;
const TILE: u32 = 12;
const EXTENT: u32 = SIDE * TILE;
const TILES: u32 = SIDE * SIDE;
const LABELS: u32 = TILES / 5;
const FILL: Color = Color::from_linear(0.1, 0.2, 0.3, 1.0);
const HIGHLIGHT: Color = Color::from_linear(0.8, 0.2, 0.3, 1.0);

pub(super) fn run(reports: &mut Vec<Report>) {
    let workloads = [("B1", false), ("B2", true)];
    if workloads.iter().all(|(id, _)| !wanted(id)) {
        return;
    }
    let gpu = request_device();
    for (id, edit_text) in workloads {
        if wanted(id) {
            reports.push(gpu.as_ref().map_or_else(
                |&reason| Report::skip(id, reason),
                |(device, queue)| local_update(id, edit_text, device, queue),
            ));
        }
    }
}

fn request_device() -> Result<(wgpu::Device, wgpu::Queue), &'static str> {
    let instance = wgpu::Instance::default();
    let adapter =
        pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))
            .map_err(|error| {
                eprintln!("Fret wgpu adapter unavailable ({error})");
                "wgpu adapter unavailable"
            })?;
    pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default())).map_err(
        |error| {
            eprintln!("Fret wgpu device unavailable ({error})");
            "wgpu device unavailable"
        },
    )
}

fn scene() -> (UiTree, NodeId) {
    let mut tree = UiTree::new();
    let size = EXTENT as f32;
    let tile = TILE as f32;
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle {
            width: Length::Px(size),
            height: Length::Px(size),
            ..NodeStyle::default()
        },
    );
    let style = TextStyle {
        font_size: Length::Px(6.0),
        wrap: false,
        ..TextStyle::default()
    };
    for index in 0..TILES {
        let contained = index == 0;
        let node = spawn_child(
            &mut tree,
            root,
            NodeKind::Box,
            NodeStyle {
                width: Length::Px(tile),
                height: Length::Px(tile),
                position: Position::Absolute,
                inset: EdgeInsets {
                    left: Some(Length::Px((index % SIDE) as f32 * tile)),
                    top: Length::Px((index / SIDE) as f32 * tile),
                    ..EdgeInsets::default()
                },
                background: FILL,
                clip_children: contained,
                ..NodeStyle::default()
            },
        );
        if index.is_multiple_of(5) {
            let size = if contained {
                Length::Auto
            } else {
                Length::Px(tile)
            };
            let label = spawn_child(
                &mut tree,
                node,
                NodeKind::Text("A".into()),
                NodeStyle {
                    width: size,
                    height: size,
                    text_color: Color::WHITE,
                    ..NodeStyle::default()
                },
            );
            tree.set_text_style(label, style.clone())
                .expect("tile label style");
        }
    }
    (tree, root)
}

fn local_update(
    id: &'static str,
    edit_text: bool,
    device: &wgpu::Device,
    queue: &wgpu::Queue,
) -> Report {
    let format = wgpu::TextureFormat::Rgba8Unorm;
    let target = device
        .create_texture(&wgpu::TextureDescriptor {
            label: Some("Fret benchmark target"),
            size: wgpu::Extent3d {
                width: EXTENT,
                height: EXTENT,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        })
        .create_view(&Default::default());
    let mut renderer = WgpuUiRenderer::new(device);
    let mut state = renderer.create_pass_state();
    let target_key = PassTargetKey {
        color_format: format,
        depth_format: None,
        sample_count: 1,
    };
    let mut belt = wgpu::util::StagingBelt::new(device.clone(), 2 * 1024 * 1024);
    let size = EXTENT as f32;
    let surface = UiSurface::Offscreen {
        width: size,
        height: size,
        scale_factor: 1.0,
    };
    let projection = ortho_projection(size, size);
    let (mut tree, root) = scene();
    let mut store = DataStore::new();
    let labels = ["A", "AA"].map(Arc::<str>::from);
    let (node, property, values) = if edit_text {
        let tile = tree.children(root)[0];
        (tree.children(tile)[0], "value", labels.map(UiValue::Str))
    } else {
        (
            *tree.children(root).last().unwrap(),
            "background",
            [FILL, HIGHLIGHT].map(UiValue::Color),
        )
    };
    let path = store.path("tile.edit");
    store.replace_bindings(
        node,
        [(property.into(), Arc::new(CompiledExpr::Direct(path)), None)],
    );
    let mut text = text_cache();
    let mut list = DrawList::new();
    let mut render_frame = |alternate: bool, check_allocations: bool| {
        let mut encoder = device.create_command_encoder(&Default::default());
        let attachment = |load| wgpu::RenderPassColorAttachment {
            view: &target,
            depth_slice: None,
            resolve_target: None,
            ops: wgpu::Operations {
                load,
                store: wgpu::StoreOp::Store,
            },
        };
        drop(encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            color_attachments: &[Some(attachment(wgpu::LoadOp::Clear(wgpu::Color::BLACK)))],
            ..Default::default()
        }));
        let mut frame_stats = FrameStats::default();
        let mut bindings_patched = 0;
        let measurement = measure(|| {
            store.set(path, values[usize::from(alternate)].clone());
            bindings_patched = store.flush(&mut tree).bindings_patched;
            layout_with_text(&mut tree, &mut text, (size, size));
            extract_draw_list(&tree, root, &mut text, 1.0, &mut list);
            tree.clear_dirty();
            frame_stats = renderer
                .prepare_with_staging(
                    &mut state,
                    &list,
                    target_key,
                    surface,
                    |id| {
                        text.font(id).map(|font| FontSource {
                            data: font.face.data.data(),
                            index: font.face.index,
                            normalized_coords: &font.normalized_coords,
                            embolden: font.synthesis.embolden(),
                            skew_degrees: font.synthesis.skew(),
                        })
                    },
                    InstanceUpload {
                        queue,
                        encoder: &mut encoder,
                        belt: &mut belt,
                    },
                )
                .expect("prepare offscreen Fret frame");
            belt.finish();
            Some(Gpu {
                draw_calls: frame_stats.draw_calls,
                uploaded_bytes: frame_stats.instance_upload_bytes + frame_stats.atlas_upload_bytes,
            })
        });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                color_attachments: &[Some(attachment(wgpu::LoadOp::Load))],
                ..Default::default()
            });
            renderer.render(&state, &mut pass, projection);
        }
        let submission = queue.submit([encoder.finish()]);
        belt.recall();
        device
            .poll(wgpu::PollType::Wait {
                submission_index: Some(submission),
                timeout: None,
            })
            .expect("complete offscreen Fret frame");

        assert_eq!(bindings_patched, 1);
        assert_eq!(frame_stats.quad_instances, TILES);
        assert_eq!(
            frame_stats.glyph_instances,
            LABELS + u32::from(edit_text && alternate)
        );
        if !edit_text {
            assert!(
                frame_stats.draw_calls < 10,
                "{} draw calls",
                frame_stats.draw_calls
            );
        }
        if check_allocations {
            assert_eq!(
                measurement.allocations, 0,
                "steady fill update through GPU prepare allocated"
            );
        }
        measurement
    };

    // Prime the retained scene and GPU resources before the configurable warmup.
    render_frame(true, false);
    let warmup = warmup();
    let scope = if edit_text {
        "Contained A/AA binding, layout, extraction and wgpu prepare/staging. Synchronous offscreen encoding, submission and wait outside the sample"
    } else {
        "Local fill binding, layout, extraction and wgpu prepare/staging. Synchronous offscreen encoding, submission and wait outside the sample"
    };
    sample(id, scope, |frame| {
        render_frame(!frame.is_multiple_of(2), !edit_text && frame >= warmup)
    })
}
