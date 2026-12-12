//! Release gate for a paint-only binding update through layout, extraction, and GPU prepare.
//! The default case reuses batch order. Pass `--text-edit` to measure a contained text edit
//! that reshapes a label and changes the instance count, including the cost of reordering.

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use std::{
        sync::Arc,
        time::{Duration, Instant},
    };

    use fret_core::layout::{
        Display, EdgeInsets, GridTrack, LayoutPass, Length, Position, ViewportMetrics,
    };
    use fret_core::paint::{PaintCache, extract_draw_list};
    use fret_core::text::{Blob, GenericFamily, TextLayoutCache, TextStyle};
    use fret_core::{NodeId, NodeKind, NodeStyle, UiTree};
    use fret_data::expr::CompiledExpr;
    use fret_data::parse_blueprint;
    use fret_data::patch::mount_blueprint;
    use fret_data::store::DataStore;
    use fret_data::value::{PathOrigin, UiValue};
    use fret_render::{Color, DrawList, UiSurface};
    use fret_wgpu::renderer::InstanceUpload;
    use fret_wgpu::{FrameStats, PassTargetKey, WgpuUiRenderer};

    const SIDE: u32 = 100;
    const TILE_SIZE: u32 = 20;
    const EXTENT: u32 = SIDE * TILE_SIZE;
    const LABELS: u32 = 2_000;
    const WARMUP: usize = 24;
    const SAMPLES: usize = 128;

    fn median_and_p95_ms(samples: &mut [Duration]) -> (f64, f64) {
        samples.sort_unstable();
        let ms = |sample: Duration| sample.as_secs_f64() * 1_000.0;
        (
            ms(samples[samples.len() / 2]),
            ms(samples[(samples.len() * 95).div_ceil(100) - 1]),
        )
    }

    fn check_grid_binding_allocations() {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let width = store.key::<Length>("width");
        let _ = store.set_typed(width, Length::Px(80.0));
        let source = parse_blueprint(
            r#"
            @fret(1)
            extern readonly width: Length
            export component Main() {
                grid(w: width) {}
            }
            "#,
        )
        .unwrap();
        let mount = mount_blueprint(&mut tree, &mut store, source, "Main", None).unwrap();
        let grid = tree.children(mount.root())[0];
        tree.node_mut(grid)
            .and_then(|mut node| {
                node.edit_style(|style| {
                    assert_eq!(style.display, Display::Grid);
                    style.grid_template_columns =
                        vec![GridTrack::length(Length::Px(25.0)), GridTrack::fr(1.0)];
                })
            })
            .unwrap();
        let _ = store.set_typed(width, Length::Px(100.0));
        assert_eq!(store.flush(&mut tree).bindings_patched, 1);
        tree.clear_dirty();
        let allocations = allocation_counter::measure(|| {
            let _ = store.set_typed(width, Length::Px(120.0));
            assert_eq!(store.flush(&mut tree).bindings_patched, 1);
        });
        let style = tree.style(grid).unwrap();
        assert_eq!(style.width, Length::Px(120.0));
        assert_eq!(
            style.grid_template_columns,
            [GridTrack::length(Length::Px(25.0)), GridTrack::fr(1.0)]
        );
        assert_eq!(allocations.count_total, 0, "Grid binding update allocated");
    }

    fn scene() -> (UiTree, NodeId, NodeId, NodeId) {
        let mut tree = UiTree::new();
        let side = EXTENT as f32;
        let tile_size = TILE_SIZE as f32;
        let root = tree.spawn(
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.width = Length::Px(side);
                style.height = Length::Px(side);
            }),
        );
        let mut last_tile = root;
        let mut first_label = root;
        for i in 0..SIDE * SIDE {
            let tile = tree.spawn(
                NodeKind::Box,
                NodeStyle::default().with(|style| {
                    style.width = Length::Px(tile_size);
                    style.height = Length::Px(tile_size);
                    style.position = Position::Absolute;
                    style.inset = EdgeInsets {
                        left: Some(Length::Px((i % SIDE) as f32 * tile_size)),
                        top: Length::Px((i / SIDE) as f32 * tile_size),
                        ..Default::default()
                    };
                    style.background = Color::from_linear(0.1, 0.2, 0.3, 1.0);
                }),
            );
            tree.append_child(root, tile).unwrap();
            if i % 5 == 0 {
                let label = tree.spawn(
                    NodeKind::Text("A".into()),
                    NodeStyle::default().with(|style| {
                        style.width = Length::Px(tile_size);
                        style.height = Length::Px(tile_size);
                        style.text_color = Color::WHITE;
                    }),
                );
                tree.append_child(tile, label).unwrap();
                if i == 0 {
                    first_label = label;
                }
            }
            last_tile = tile;
        }
        (tree, root, last_tile, first_label)
    }

    pub fn run() {
        check_grid_binding_allocations();
        let edit_text = std::env::args_os().any(|arg| arg == "--text-edit");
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
        let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
        let mut ui_pass = renderer.create_pass_state();
        let target_key = PassTargetKey::new(format);
        let mut belt = wgpu::util::StagingBelt::new(device.clone(), 2 * 1024 * 1024);
        let logical = EXTENT as f32;
        let surface = UiSurface::Offscreen {
            width: logical,
            height: logical,
            scale_factor: 1.0,
        };
        let (mut tree, root, tile, label) = scene();
        let mut store = DataStore::new();
        let text_style = TextStyle::default().with(|style| {
            style.font_size = Length::Px(8.0);
        });
        let labels = ["A", "AA"].map(Arc::<str>::from);
        let (path, edited) = if edit_text {
            let parent = tree.parent(label).unwrap();
            tree.node_mut(parent)
                .and_then(|mut node| node.edit_style(|style| style.clip_children = true))
                .unwrap();
            tree.node_mut(label)
                .and_then(|mut node| {
                    node.edit_style(|style| {
                        style.width = Length::Auto;
                        style.height = Length::Auto;
                    })
                })
                .unwrap();
            tree.node_mut(label)
                .and_then(|mut node| node.set_text_style(Some(text_style.clone())))
                .unwrap();
            ("tile.label", label)
        } else {
            ("tile.highlight", tile)
        };
        let path = store.path_with_origin(path, PathOrigin::Local);
        let property = if edit_text { "value" } else { "background" };
        store.replace_bindings(
            &tree,
            edited,
            [(property.into(), Arc::new(CompiledExpr::Direct(path)), None)],
        );
        let mut text_cache = TextLayoutCache::new();
        let mut paint_cache = PaintCache::new();
        let fonts = text_cache.font_collection_mut();
        let families = fonts.register_fonts(Blob::new(Arc::new(font_test_data::AHEM)), None);
        fonts.set_generic_families(
            GenericFamily::SansSerif,
            families.into_iter().map(|(id, _)| id),
        );
        let mut list = DrawList::new();
        let mut stats = FrameStats::default();
        let mut samples = Vec::with_capacity(SAMPLES);
        let mut upload_submit_samples = Vec::with_capacity(SAMPLES);
        let mut record_samples = Vec::with_capacity(SAMPLES);
        let mut submit_wait_samples = Vec::with_capacity(SAMPLES);
        let mut allocated = 0;
        let mut max_draw_calls = 0;
        for frame in 0..WARMUP + SAMPLES {
            let mut upload_encoder = device.create_command_encoder(&Default::default());
            let color_attachment = |load| wgpu::RenderPassColorAttachment {
                view: &target,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load,
                    store: wgpu::StoreOp::Store,
                },
            };
            // Record the host clear before sampling so the encoder allocates its command storage first.
            drop(
                upload_encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    color_attachments: &[Some(color_attachment(wgpu::LoadOp::Clear(
                        wgpu::Color::BLACK,
                    )))],
                    ..Default::default()
                }),
            );
            let alternate = frame.is_multiple_of(2);
            let start = Instant::now();
            let mut upload = None;
            let allocation = allocation_counter::measure(|| {
                let text = &labels[usize::from(alternate)];
                let value = if edit_text {
                    UiValue::Str(text.clone())
                } else {
                    let red = if alternate { 0.8 } else { 0.1 };
                    UiValue::Color(Color::from_linear(red, 0.2, 0.3, 1.0))
                };
                let _ = store.set(path, value);
                store.flush(&mut tree);
                tree.layout(
                    LayoutPass::new(ViewportMetrics::new([logical, logical]))
                        .with_text(&mut text_cache, 1.0),
                );
                extract_draw_list(
                    &tree,
                    root,
                    &mut text_cache,
                    &mut paint_cache,
                    1.0,
                    &mut list,
                );
                tree.clear_dirty();
                let staged = renderer
                    .prepare_with_staging(
                        &mut ui_pass,
                        &list,
                        target_key,
                        surface,
                        &text_cache,
                        InstanceUpload {
                            queue: &queue,
                            encoder: &mut upload_encoder,
                            belt: &mut belt,
                        },
                    )
                    .unwrap();
                stats = staged.stats();
                upload = Some(staged);
                belt.finish();
            });
            let elapsed = start.elapsed();
            if frame >= WARMUP {
                samples.push(elapsed);
                allocated += allocation.count_total;
                max_draw_calls = max_draw_calls.max(stats.draw_calls);
            }
            let upload_submit_start = Instant::now();
            let submission = queue.submit([upload_encoder.finish()]);
            upload.expect("recorded UI upload").submitted(&submission);
            belt.recall();
            let upload_submit_elapsed = upload_submit_start.elapsed();

            let record_start = Instant::now();
            let mut draw_encoder = device.create_command_encoder(&Default::default());
            {
                let mut pass = draw_encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    color_attachments: &[Some(color_attachment(wgpu::LoadOp::Load))],
                    ..Default::default()
                });
                renderer
                    .render_screen(
                        &ui_pass,
                        &mut fret_wgpu::UiRenderPass::new(&mut pass, [EXTENT; 2]),
                    )
                    .unwrap();
            }
            let commands = draw_encoder.finish();
            let record_elapsed = record_start.elapsed();
            let submit_start = Instant::now();
            let submission = queue.submit([commands]);
            device
                .poll(wgpu::PollType::Wait {
                    submission_index: Some(submission),
                    timeout: None,
                })
                .unwrap();
            let submit_wait_elapsed = submit_start.elapsed();
            if frame >= WARMUP {
                upload_submit_samples.push(upload_submit_elapsed);
                record_samples.push(record_elapsed);
                submit_wait_samples.push(submit_wait_elapsed);
            }
            assert_eq!(stats.quad_instances, SIDE * SIDE);
            assert_eq!(
                stats.glyph_instances,
                LABELS + u32::from(edit_text && alternate)
            );
            if !edit_text {
                assert!(stats.draw_calls <= 2, "{} GPU draw calls", stats.draw_calls);
            }
        }
        let (median, p95) = median_and_p95_ms(&mut samples);
        let (upload_median, upload_p95) = median_and_p95_ms(&mut upload_submit_samples);
        let (record_median, record_p95) = median_and_p95_ms(&mut record_samples);
        let (submit_median, submit_p95) = median_and_p95_ms(&mut submit_wait_samples);
        let workload = if edit_text {
            "contained text edit"
        } else {
            "paint-only edit"
        };
        println!(
            "{} ({:?}): {} boxes + {} text nodes, {workload}, {} samples, CPU update through upload staging median {median:.3} ms p95 {p95:.3} ms (upload encoder creation and host clear recording excluded), upload finish + queue submit + staging bookkeeping median {upload_median:.3} ms p95 {upload_p95:.3} ms, draw encoder record + finish median {record_median:.3} ms p95 {record_p95:.3} ms, draw queue submit + GPU wait (including queued upload completion) median {submit_median:.3} ms p95 {submit_p95:.3} ms, {max_draw_calls} GPU draw calls (max), {allocated} Rust heap allocations",
            adapter.get_info().name,
            adapter.get_info().backend,
            SIDE * SIDE,
            LABELS,
            samples.len(),
        );
        if edit_text {
            println!(
                "LOCAL_UPDATE_10K_DIAGNOSTIC (--text-edit; paint-only sign-off gates not applied)"
            );
        } else {
            assert_eq!(samples.len(), 128, "release sign-off requires 128 samples");
            assert!(max_draw_calls <= 2, "{max_draw_calls} GPU draw calls");
            assert_eq!(
                allocated, 0,
                "steady-state update through prepare allocated"
            );
            assert!(p95 < 0.5, "p95 CPU time exceeded the 0.5 ms gate");
            println!("LOCAL_UPDATE_10K_SIGN_OFF_OK (128 samples, paint-only gates passed)");
        }
    }
}

fn main() {
    if cfg!(debug_assertions) {
        println!(
            "local_update_10k: SKIPPED (debug_assertions enabled; run `cargo bench --locked -p fret-wgpu --bench local_update_10k` for release sign-off)"
        );
        return;
    }
    #[cfg(not(target_arch = "wasm32"))]
    native::run();
}
