use std::sync::Arc;

use fret_bench::{Gpu, Report, measure, sample, wanted, warmup};
use fret_core::{
    NodeId, NodeKind, NodeStyle, UiTree,
    layout::{EdgeInsets, Length, Position},
    paint::{PaintCache, extract_draw_list},
    text::TextStyle,
};
use fret_data::{DataStore, UiValue, expr::CompiledExpr};
use fret_render::{Color, DrawList, UiSurface};
use fret_wgpu::{FrameStats, PassTargetKey, WgpuUiRenderer, renderer::InstanceUpload};

use super::{layout_with_text, spawn_child, text_cache};

const SIDE: u32 = 100;
const TILE: u32 = 12;
const EXTENT: u32 = SIDE * TILE;
const TILES: u32 = SIDE * SIDE;
const LABELS: u32 = TILES / 5;
const FILL: Color = Color::from_linear(0.1, 0.2, 0.3, 1.0);
const HIGHLIGHT: Color = Color::from_linear(0.8, 0.2, 0.3, 1.0);
const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
const TARGET: PassTargetKey = PassTargetKey::new(FORMAT);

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
                |(adapter, device, queue)| local_update(id, edit_text, adapter, device, queue),
            ));
        }
    }
}

pub(super) fn request_device() -> Result<(wgpu::Adapter, wgpu::Device, wgpu::Queue), &'static str> {
    let instance = wgpu::Instance::default();
    let adapter =
        pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))
            .map_err(|error| {
                eprintln!("Fret wgpu adapter unavailable ({error})");
                "wgpu adapter unavailable"
            })?;
    let (device, queue) = pollster::block_on(
        adapter.request_device(&wgpu::DeviceDescriptor::default()),
    )
    .map_err(|error| {
        eprintln!("Fret wgpu device unavailable ({error})");
        "wgpu device unavailable"
    })?;
    Ok((adapter, device, queue))
}

pub(super) fn offscreen_target(
    device: &wgpu::Device,
    width: u32,
    height: u32,
) -> wgpu::TextureView {
    device
        .create_texture(&wgpu::TextureDescriptor {
            label: Some("Fret benchmark target"),
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        })
        .create_view(&Default::default())
}

pub(super) fn color_attachment(
    view: &wgpu::TextureView,
    load: wgpu::LoadOp<wgpu::Color>,
) -> wgpu::RenderPassColorAttachment<'_> {
    wgpu::RenderPassColorAttachment {
        view,
        depth_slice: None,
        resolve_target: None,
        ops: wgpu::Operations {
            load,
            store: wgpu::StoreOp::Store,
        },
    }
}

pub(super) fn totals(stats: FrameStats) -> Gpu {
    Gpu {
        draw_calls: stats.draw_calls,
        instance_upload_bytes: stats.instance_upload_bytes,
        uploaded_bytes: stats.instance_upload_bytes + stats.atlas_upload_bytes,
    }
}

fn scene() -> (UiTree, NodeId) {
    let mut tree = UiTree::new();
    let size = EXTENT as f32;
    let tile = TILE as f32;
    let root = tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.width = Length::Px(size);
            style.height = Length::Px(size);
        }),
    );
    let style = TextStyle::default().with(|style| {
        style.font_size = Length::Px(6.0);
        style.wrap = false;
    });
    for index in 0..TILES {
        let contained = index == 0;
        let node = spawn_child(
            &mut tree,
            root,
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.width = Length::Px(tile);
                style.height = Length::Px(tile);
                style.position = Position::Absolute;
                style.inset = EdgeInsets {
                    left: Some(Length::Px((index % SIDE) as f32 * tile)),
                    top: Length::Px((index / SIDE) as f32 * tile),
                    ..EdgeInsets::default()
                };
                style.background = FILL;
                style.clip_children = contained;
            }),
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
                NodeStyle::default().with(|style| {
                    style.width = size;
                    style.height = size;
                    style.text_color = Color::WHITE;
                }),
            );
            tree.node_mut(label)
                .and_then(|mut node| node.set_text_style(Some(style.clone())))
                .expect("tile label style");
        }
    }
    (tree, root)
}

fn local_update(
    id: &'static str,
    edit_text: bool,
    adapter: &wgpu::Adapter,
    device: &wgpu::Device,
    queue: &wgpu::Queue,
) -> Report {
    let target = offscreen_target(device, EXTENT, EXTENT);
    let mut renderer = WgpuUiRenderer::new(device, adapter).unwrap();
    let mut state = renderer.create_pass_state();
    let mut belt = wgpu::util::StagingBelt::new(device.clone(), 2 * 1024 * 1024);
    let size = EXTENT as f32;
    let surface = UiSurface::Offscreen {
        width: size,
        height: size,
        scale_factor: 1.0,
    };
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
        &tree,
        node,
        [(property.into(), Arc::new(CompiledExpr::Direct(path)), None)],
    );
    let mut text = text_cache();
    let mut paint_cache = PaintCache::new();
    let mut list = DrawList::new();
    let mut render_frame = |alternate: bool, check_allocations: bool| {
        let mut upload_encoder = device.create_command_encoder(&Default::default());
        let attachment = |load| color_attachment(&target, load);
        // Record the host clear before sampling so the encoder allocates its command storage first.
        drop(
            upload_encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                color_attachments: &[Some(attachment(wgpu::LoadOp::Clear(wgpu::Color::BLACK)))],
                ..Default::default()
            }),
        );
        let mut frame_stats = FrameStats::default();
        let mut bindings_patched = 0;
        let mut upload = None;
        let measurement = measure(|| {
            let _ = store.set(path, values[usize::from(alternate)].clone());
            bindings_patched = store.flush(&mut tree).bindings_patched;
            layout_with_text(&mut tree, &mut text, (size, size));
            extract_draw_list(&tree, root, &mut text, &mut paint_cache, 1.0, &mut list);
            tree.clear_dirty();
            let staged = renderer
                .prepare_with_staging(
                    &mut state,
                    &list,
                    TARGET,
                    surface,
                    &text,
                    InstanceUpload {
                        queue,
                        encoder: &mut upload_encoder,
                        belt: &mut belt,
                    },
                )
                .expect("prepare offscreen Fret frame");
            frame_stats = staged.stats();
            upload = Some(staged);
            belt.finish();
            Some(totals(frame_stats))
        });
        let submission = queue.submit([upload_encoder.finish()]);
        upload.expect("recorded UI upload").submitted(&submission);
        belt.recall();

        let mut draw_encoder = device.create_command_encoder(&Default::default());
        {
            let mut pass = draw_encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                color_attachments: &[Some(attachment(wgpu::LoadOp::Load))],
                ..Default::default()
            });
            renderer
                .render_screen(
                    &state,
                    &mut fret_wgpu::UiRenderPass::new(&mut pass, [EXTENT; 2]),
                )
                .unwrap();
        }
        let submission = queue.submit([draw_encoder.finish()]);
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
                (1..=2).contains(&frame_stats.draw_calls),
                "{} draw calls",
                frame_stats.draw_calls
            );
            // B1 has one clipped label, 64-byte quads, and 48-byte glyphs.
            let budget = u64::from(64 * TILES + 48 * LABELS + 112 + 32);
            assert!(
                frame_stats.instance_upload_bytes <= budget,
                "{frame_stats:?}"
            );
        }
        if check_allocations {
            assert_eq!(
                measurement.allocations, 0,
                "sampled fill update through wgpu prepare and staging allocated"
            );
        }
        measurement
    };

    // Prime the retained scene and GPU resources before the configurable warmup.
    render_frame(true, false);
    let warmup = warmup();
    let scope = if edit_text {
        "Contained A/AA binding, layout, extraction and wgpu prepare/staging. Render-pass recording, submission and GPU wait outside the sample"
    } else {
        "Local fill binding, layout, extraction and wgpu prepare/staging. Render-pass recording, submission and GPU wait outside the sample"
    };
    sample(id, scope, |frame| {
        render_frame(!frame.is_multiple_of(2), !edit_text && frame >= warmup)
    })
}

pub(super) struct ScrollTarget {
    device: wgpu::Device,
    queue: wgpu::Queue,
    view: wgpu::TextureView,
    renderer: WgpuUiRenderer,
    states: [fret_wgpu::UiPassState; 2],
    size: (f32, f32),
}

impl ScrollTarget {
    pub(super) fn new(pane_width: u32, height: u32) -> Result<Self, &'static str> {
        let (adapter, device, queue) = request_device()?;
        let view = offscreen_target(&device, pane_width * 2, height);
        let renderer = WgpuUiRenderer::new(&device, &adapter)
            .map_err(|_| "unsupported Fret renderer device")?;
        let states = std::array::from_fn(|_| renderer.create_pass_state());
        Ok(Self {
            device,
            queue,
            view,
            renderer,
            states,
            size: (pane_width as f32, height as f32),
        })
    }

    pub(super) fn render(&mut self, lists: [&DrawList; 2]) -> Gpu {
        let (width, height) = self.size;
        let surface = UiSurface::Offscreen {
            width,
            height,
            scale_factor: 1.0,
        };
        let mut total = Gpu {
            draw_calls: 0,
            instance_upload_bytes: 0,
            uploaded_bytes: 0,
        };
        for (state, list) in self.states.iter_mut().zip(lists) {
            let stats = self
                .renderer
                .prepare(state, &self.queue, list, TARGET, surface)
                .expect("prepare scrolling pane");
            let gpu = totals(stats);
            total.draw_calls += gpu.draw_calls;
            total.instance_upload_bytes += gpu.instance_upload_bytes;
            total.uploaded_bytes += gpu.uploaded_bytes;
        }
        let mut encoder = self.device.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                color_attachments: &[Some(color_attachment(
                    &self.view,
                    wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                ))],
                ..Default::default()
            });
            let extent = [self.view.texture().width(), self.view.texture().height()];
            let mut ui_pass = fret_wgpu::UiRenderPass::new(&mut pass, extent);
            let mut projection = fret_wgpu::renderer::ortho_projection(width * 2.0, height);
            for (index, state) in self.states.iter().enumerate() {
                projection[3][0] = index as f32 - 1.0;
                self.renderer
                    .render_with_projection(state, &mut ui_pass, projection)
                    .unwrap();
            }
        }
        let submission = self.queue.submit([encoder.finish()]);
        self.device
            .poll(wgpu::PollType::Wait {
                submission_index: Some(submission),
                timeout: None,
            })
            .expect("complete scrolling frame");
        total
    }
}
