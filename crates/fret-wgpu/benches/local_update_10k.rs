//! Release gate for a paint-only binding update through layout, extraction, and GPU prepare.
//! The default case reuses batch order. Pass `--text-edit` to measure a contained text edit
//! that reshapes a label and changes the instance count, including the cost of reordering.

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use std::{sync::Arc, time::Instant};

    use fret_core::layout::{
        AvailableSpace, Display, EdgeInsets, GridTrack, Length, Position, Size, ViewportMetrics,
        layout_tree,
    };
    use fret_core::paint::extract_draw_list;
    use fret_core::text::{Blob, GenericFamily, TextLayoutCache, TextStyle};
    use fret_core::{NodeId, NodeKind, NodeStyle, UiTree};
    use fret_data::expr::CompiledExpr;
    use fret_data::parse_blueprint;
    use fret_data::patch::mount_blueprint;
    use fret_data::store::DataStore;
    use fret_data::value::{PathOrigin, UiValue};
    use fret_render::{Color, DrawList, UiSurface};
    use fret_wgpu::atlas::FontSource;
    use fret_wgpu::renderer::InstanceUpload;
    use fret_wgpu::{FrameStats, PassTargetKey, WgpuUiRenderer, ortho_projection};

    const SIDE: u32 = 100;
    const TILE_SIZE: u32 = 20;
    const EXTENT: u32 = SIDE * TILE_SIZE;
    const LABELS: u32 = 2_000;
    const WARMUP: usize = 24;
    const SAMPLES: usize = 128;

    fn check_grid_binding_allocations() {
        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let width = store.key::<i32>("width");
        let _ = store.set_typed(width, 80);
        let source =
            parse_blueprint(r#"template Main { box display=grid width="{width}"; }"#).unwrap();
        let mount = mount_blueprint(&mut tree, &mut store, source, "Main", None).unwrap();
        let grid = tree.children(mount.root())[0];
        tree.style_mut(grid, |style| {
            assert_eq!(style.display, Display::Grid);
            style.grid_template_columns =
                vec![GridTrack::length(Length::Px(25.0)), GridTrack::fr(1.0)];
        })
        .unwrap();
        let _ = store.set_typed(width, 100);
        assert_eq!(store.flush(&mut tree).bindings_patched, 1);
        tree.clear_dirty();
        let allocations = allocation_counter::measure(|| {
            let _ = store.set_typed(width, 120);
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
        let mut renderer = WgpuUiRenderer::new(&device);
        let mut ui_pass = renderer.create_pass_state();
        let target_key = PassTargetKey::new(format, None, 1);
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
            tree.style_mut(parent, |style| style.clip_children = true)
                .unwrap();
            tree.style_mut(label, |style| {
                style.width = Length::Auto;
                style.height = Length::Auto;
            })
            .unwrap();
            tree.set_text_style(label, Some(text_style.clone()))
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
        let mut max_draw_calls = 0;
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
                layout_tree(
                    &mut tree,
                    ViewportMetrics::new((logical, logical)),
                    |id, kind, style, known, available| {
                        if edit_text
                            && id == edited
                            && let Some(content) = kind.text_content()
                        {
                            let width = known
                                .width
                                .map(AvailableSpace::Definite)
                                .unwrap_or(available.width);
                            let (width, height) =
                                text_cache.measure_intrinsic(id, content, style, width, 1.0);
                            Size { width, height }
                        } else {
                            Size::ZERO
                        }
                    },
                );
                extract_draw_list(&tree, root, &mut text_cache, 1.0, &mut list);
                tree.clear_dirty();
                let staged = renderer
                    .prepare_with_staging(
                        &mut ui_pass,
                        &list,
                        target_key,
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
                            queue: &queue,
                            encoder: &mut encoder,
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
            let uploaded = upload.expect("recorded UI upload");
            {
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    color_attachments: &[Some(color_attachment(wgpu::LoadOp::Load))],
                    ..Default::default()
                });
                renderer.render(
                    uploaded.pass_state(),
                    &mut pass,
                    ortho_projection(logical, logical),
                );
            }
            let submission = queue.submit([encoder.finish()]);
            uploaded.submitted(&submission);
            belt.recall();
            device
                .poll(wgpu::PollType::Wait {
                    submission_index: Some(submission),
                    timeout: None,
                })
                .unwrap();
            assert_eq!(stats.quad_instances, SIDE * SIDE);
            assert_eq!(
                stats.glyph_instances,
                LABELS + u32::from(edit_text && alternate)
            );
            if !edit_text {
                assert!(stats.draw_calls < 10, "{} GPU draw calls", stats.draw_calls);
            }
        }
        samples.sort_unstable();
        let median = samples[SAMPLES / 2].as_secs_f64() * 1_000.0;
        let p95 = samples[(SAMPLES * 95).div_ceil(100) - 1].as_secs_f64() * 1_000.0;
        let workload = if edit_text {
            "contained text edit"
        } else {
            "paint-only edit"
        };
        println!(
            "{} ({:?}): {} boxes + {} text nodes, {workload}, {} samples, median {:.3} ms CPU, p95 {:.3} ms CPU, {max_draw_calls} GPU draw calls (max), {allocated} Rust heap allocations",
            adapter.get_info().name,
            adapter.get_info().backend,
            SIDE * SIDE,
            LABELS,
            SAMPLES,
            median,
            p95,
        );
        if !edit_text {
            assert_eq!(
                allocated, 0,
                "steady-state update through prepare allocated"
            );
            assert!(p95 < 0.5, "p95 CPU time exceeded the 0.5 ms gate");
        }
    }
}

fn main() {
    #[cfg(not(target_arch = "wasm32"))]
    if !cfg!(debug_assertions) {
        native::run();
    }
}
