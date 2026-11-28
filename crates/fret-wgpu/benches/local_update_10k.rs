//! Release gate for a local binding update through CPU layout, extraction and GPU prepare.

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use std::{sync::Arc, time::Instant};

    use fret_core::layout::{Edges, Position, Size, layout_tree};
    use fret_core::paint::extract_draw_list;
    use fret_core::text::{Blob, GenericFamily, TextLayoutCache};
    use fret_core::{NodeId, NodeKind, NodeStyle, UiTree};
    use fret_data::store::DataStore;
    use fret_data::value::{PathOrigin, UiValue};
    use fret_render::{Color, DrawList, UiSurface};
    use fret_wgpu::atlas::FontSource;
    use fret_wgpu::renderer::InstanceUpload;
    use fret_wgpu::{FrameStats, WgpuUiRenderer, ortho_projection};

    const SIDE: u32 = 100;
    const TILE_SIZE: u32 = 20;
    const EXTENT: u32 = SIDE * TILE_SIZE;
    const LABELS: u32 = 2_000;
    const WARMUP: usize = 24;
    const SAMPLES: usize = 128;

    fn scene() -> (UiTree, NodeId, NodeId) {
        let mut tree = UiTree::new();
        let side = EXTENT as f32;
        let tile_size = TILE_SIZE as f32;
        let root = tree.spawn(
            NodeKind::Box,
            NodeStyle {
                width: Some(side),
                height: Some(side),
                ..Default::default()
            },
        );
        let mut edited = root;
        for i in 0..SIDE * SIDE {
            let local = i == SIDE * SIDE - 1;
            let tile = tree.spawn(
                NodeKind::Box,
                NodeStyle {
                    width: Some(tile_size),
                    height: Some(tile_size),
                    position: Position::Absolute,
                    inset: Edges {
                        left: Some((i % SIDE) as f32 * tile_size),
                        top: Some((i / SIDE) as f32 * tile_size),
                        ..Default::default()
                    },
                    background: Color::rgb(0.1, 0.2, 0.3),
                    ..Default::default()
                },
            );
            tree.append_child(root, tile).unwrap();
            if i % 5 == 0 {
                let label = tree.spawn(
                    NodeKind::Text("A".into()),
                    NodeStyle {
                        width: Some(tile_size),
                        height: Some(tile_size),
                        text_color: Color::WHITE,
                        ..Default::default()
                    },
                );
                tree.append_child(tile, label).unwrap();
            }
            if local {
                edited = tile;
            }
        }
        (tree, root, edited)
    }

    pub fn run() {
        let instance = wgpu::Instance::default();
        let adapter =
            pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))
                .expect("benchmark GPU adapter");
        let (device, queue) =
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default()))
                .expect("benchmark GPU device");
        let format = wgpu::TextureFormat::Rgba8Unorm;
        let target = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("10k local update target"),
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
        });
        let target = target.create_view(&Default::default());
        let mut renderer = WgpuUiRenderer::new(&device, format);
        let mut belt = wgpu::util::StagingBelt::new(device.clone(), 2 * 1024 * 1024);
        let logical = EXTENT as f32;
        let surface = UiSurface::Offscreen {
            width: logical,
            height: logical,
            scale_factor: 1.0,
        };
        let (mut tree, root, edited) = scene();
        let mut store = DataStore::new();
        let path = store.path_with_origin("tile.highlight", PathOrigin::Local);
        store.subscribe(path, edited);
        let mut text_cache = TextLayoutCache::new();
        let fonts = text_cache.font_collection_mut();
        let families = fonts.register_fonts(Blob::new(Arc::new(font_test_data::AHEM)), None);
        fonts.set_generic_families(
            GenericFamily::SansSerif,
            families.into_iter().map(|(id, _)| id),
        );
        let mut list = DrawList::new();
        let mut stats = FrameStats::default();
        let mut samples = Vec::with_capacity(SAMPLES);
        let mut allocated = 0;
        for frame in 0..WARMUP + SAMPLES {
            let mut encoder = device.create_command_encoder(&Default::default());
            let color_attachment = |load| wgpu::RenderPassColorAttachment {
                view: &target,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load,
                    store: wgpu::StoreOp::Store,
                },
            };
            // The host owns target clearing, submission, and recycling completed mapped uploads.
            drop(encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                color_attachments: &[Some(color_attachment(wgpu::LoadOp::Clear(
                    wgpu::Color::BLACK,
                )))],
                ..Default::default()
            }));
            let start = Instant::now();
            let allocation = allocation_counter::measure(|| {
                let highlight = frame % 2 == 0;
                for &node in store.set(path, UiValue::Bool(highlight)) {
                    let color = if highlight {
                        Color::rgb(0.8, 0.2, 0.3)
                    } else {
                        Color::rgb(0.1, 0.2, 0.3)
                    };
                    tree.set_background(node, color).unwrap();
                }
                layout_tree(&mut tree, (logical, logical), |_, _, _, _| Size::ZERO);
                extract_draw_list(&tree, root, &mut text_cache, 1.0, &mut list);
                tree.clear_dirty();
                stats = renderer
                    .prepare_with_staging(
                        &queue,
                        &list,
                        surface,
                        |id| {
                            text_cache.font(id).map(|font| FontSource {
                                data: font.face.data.data(),
                                index: font.face.index,
                                normalized_coords: &font.normalized_coords,
                                embolden: font.synthesis.embolden(),
                                skew_degrees: font.synthesis.skew(),
                            })
                        },
                        InstanceUpload {
                            encoder: &mut encoder,
                            belt: &mut belt,
                        },
                    )
                    .unwrap();
                belt.finish();
            });
            let elapsed = start.elapsed();
            if frame >= WARMUP {
                samples.push(elapsed);
                allocated += allocation.count_total;
            }
            {
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    color_attachments: &[Some(color_attachment(wgpu::LoadOp::Load))],
                    ..Default::default()
                });
                renderer.render(&mut pass, ortho_projection(logical, logical));
            }
            let submission = queue.submit([encoder.finish()]);
            belt.recall();
            device
                .poll(wgpu::PollType::Wait {
                    submission_index: Some(submission),
                    timeout: None,
                })
                .unwrap();
            assert_eq!(stats.quad_instances, SIDE * SIDE);
            assert_eq!(stats.glyph_instances, LABELS);
            assert!(stats.draw_calls < 10, "{} GPU draw calls", stats.draw_calls);
        }
        samples.sort_unstable();
        let median = samples[SAMPLES / 2].as_secs_f64() * 1_000.0;
        let p95 = samples[(SAMPLES * 95).div_ceil(100) - 1].as_secs_f64() * 1_000.0;
        println!(
            "{} ({:?}): {} boxes + {} text nodes, {} samples, median {:.3} ms CPU, p95 {:.3} ms CPU, {} GPU draw calls, {} Rust heap allocations",
            adapter.get_info().name,
            adapter.get_info().backend,
            SIDE * SIDE,
            LABELS,
            SAMPLES,
            median,
            p95,
            stats.draw_calls,
            allocated,
        );
        assert_eq!(
            allocated, 0,
            "steady-state update through prepare allocated"
        );
        assert!(p95 < 0.5, "p95 CPU time exceeded the 0.5 ms gate");
    }
}

fn main() {
    #[cfg(not(target_arch = "wasm32"))]
    if !cfg!(debug_assertions) {
        native::run();
    }
}
