use std::{
    fmt::Write as _,
    sync::{Arc, Mutex},
};

use fret_core::{
    ActionId, FrameClockSample, InputEvent, NodeKind, NodeStyle, PointerButton, PointerId, Ray3,
    SeatId, UiAction, UiTree, WorldPointerRouter, WorldPointerTarget, WorldUiFace, WorldUiPanel,
    WorldUiQuad,
    behaviors::{Layer, LayerKind, Placement, PlacementAdjustments, PortalClip, PortalModal},
    input::PointerPhase,
    layout::{LayoutPass, Length, RootSizing, ViewportMetrics},
    observe::{CoreFrameStats, UiObserver},
    paint::{PaintCache, extract_draw_list},
    text::{Blob, TextLayoutCache, TextStyle, WhiteSpace},
};
use fret_data::{
    DataStore,
    frame::{SurfaceFrame, SurfaceFrameInput},
    parse_blueprint,
    patch::MountOptions,
};
use fret_game::{
    combat::{DamageNumberEvent, DamageNumberMotion, DamageNumberPool},
    mount::{GAME_TAGS, GameHudMount},
    spatial::{WorldMarker, WorldMarkerPlacement, WorldMarkerProjection},
};
use fret_render::{ClipShape, Color, DrawCmd, DrawList, Rect, UiSurface};

#[test]
fn world_panel_keeps_portal_paint_and_input_local_and_yields_to_nearer_scene_depth() {
    const ACTIVATE: ActionId = ActionId(1);
    let surface = UiSurface::WorldSpace3D {
        width: 160.0,
        height: 96.0,
        pixels_per_unit: 32.0,
        raster_scale: 2.0,
        model_matrix: [
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
            [2.0, -1.0, -8.0, 1.0],
        ],
    };
    let mut tree = UiTree::new();
    let hud = tree.spawn(NodeKind::Box, NodeStyle::default());
    let world = tree.spawn(NodeKind::Box, NodeStyle::default());
    let fixed_box = |width, height, background| {
        NodeStyle::default().with(|style| {
            style.width = Length::Px(width);
            style.height = Length::Px(height);
            style.background = background;
        })
    };
    let panel = tree
        .spawn_child(
            world,
            NodeKind::Box,
            fixed_box(112.0, 72.0, Color::TRANSPARENT),
        )
        .expect("local panel");
    let popup = tree
        .spawn_child(world, NodeKind::Box, fixed_box(24.0, 16.0, Color::WHITE))
        .expect("world popup");
    tree.set_click_action(popup, Some(ACTIVATE));
    tree.layout(
        LayoutPass::new(ViewportMetrics::new([320.0, 180.0])).for_root(hud, RootSizing::Surface),
    );
    let world_layout = || {
        LayoutPass::new(ViewportMetrics::new([160.0, 96.0]))
            .for_surface(surface)
            .for_root(world, RootSizing::Surface)
    };
    tree.layout(world_layout());

    let host = tree
        .capture_portal_host(world, panel, PortalClip::Panel, PortalModal::Local)
        .expect("panel-local portal host");
    let anchor = tree
        .register_domain_hit(
            host,
            panel,
            1_u64.into(),
            0,
            Rect::new(104.0, 18.0, 4.0, 4.0),
        )
        .expect("procedural anchor near the right edge");
    let layer = Layer::new(popup, LayerKind::Popover).with(|layer| {
        layer.placement = Some(Placement {
            adjustments: PlacementAdjustments::empty(),
            ..Placement::default()
        });
    });
    tree.open_portal(host, layer, None, Some(&anchor.hit()), SeatId::PRIMARY)
        .expect("open popover in the world panel");
    tree.layout(world_layout());

    assert_eq!(tree.layer_surface(popup), Some(world));
    assert_eq!(tree.layers().paint_order_in(hud).count(), 0);
    let panel_clip = DrawCmd::PushClip(ClipShape::rect(Rect::new(0.0, 0.0, 112.0, 72.0)));
    let mut text = TextLayoutCache::new();
    let mut paint = PaintCache::new();
    let mut draw = DrawList::new();
    extract_draw_list(
        &tree,
        world,
        &mut text,
        &mut paint,
        surface.scale_factor(),
        &mut draw,
    );
    let commands = draw.commands();
    let clip = commands
        .iter()
        .position(|command| *command == panel_clip)
        .expect("paint must push the panel clip");
    assert!(
        commands[clip + 1..]
            .iter()
            .take_while(|command| !matches!(command, DrawCmd::PopClip))
            .any(
                |command| matches!(command, DrawCmd::SdfQuad { fill, .. } if *fill == Color::WHITE)
            ),
        "popup paint must be inside the panel clip"
    );

    let quad = WorldUiQuad::from_surface(surface).expect("pickable world panel");
    let panels = [WorldUiPanel {
        id: world,
        quad,
        cull: Some(WorldUiFace::Back),
    }];
    let inside = Ray3 {
        origin: [2.875, -0.4375, 0.0],
        dir: [0.0, 0.0, -2.0],
    };
    let clipped = Ray3 {
        origin: [3.25, -0.4375, 0.0],
        ..inside
    };
    let popup_bounds = tree.visual_bounds(popup).expect("placed popover");
    for (ray, expected_point) in [(inside, [108.0, 30.0]), (clipped, [120.0, 30.0])] {
        let hit = quad
            .pick(ray, panels[0].cull)
            .expect("ray intersects the world surface");
        assert_eq!(hit.distance, 4.0);
        assert_eq!([hit.x, hit.y], expected_point);
        assert!(
            popup_bounds.contains(hit.x, hit.y),
            "fixture must aim at popup geometry"
        );
    }
    let panel_target = WorldPointerTarget::Panel(world);
    let scene = WorldPointerTarget::Scene;
    let mut router = WorldPointerRouter::new(PointerId::Mouse, 1);
    for (ray, scene_t, expected, offered_to_panel) in [
        (inside, Some(5.0), panel_target, true),
        (clipped, None, scene, true),
        (inside, Some(3.0), scene, false),
        (inside, Some(4.0), scene, false),
        (inside, None, panel_target, true),
    ] {
        let mut panel_presses = 0;
        for phase in [
            PointerPhase::Down(PointerButton::Primary),
            PointerPhase::Up(PointerButton::Primary),
        ] {
            let routed = router.route(
                phase,
                [290.0, 140.0],
                ray,
                scene_t,
                &panels,
                |target, event| {
                    let root = match target {
                        WorldPointerTarget::Hud => hud,
                        WorldPointerTarget::Panel(root) => {
                            if let InputEvent::PointerDown { id, .. } = event {
                                assert_eq!(id, PointerId::Ray(1));
                                panel_presses += 1;
                            }
                            root
                        }
                        WorldPointerTarget::Scene => return true,
                    };
                    tree.dispatch_surface_pointer(root, event, Default::default())
                        .consumed
                },
            );
            assert_eq!(
                routed,
                Some(expected),
                "phase {phase:?}, scene t {scene_t:?}, ray {ray:?}"
            );
        }
        assert_eq!(panel_presses, usize::from(offered_to_panel));
        assert_eq!(router.owner(), None);
        let mut actions = tree.drain_actions();
        let action = actions.next();
        if expected == panel_target {
            assert!(matches!(
                action,
                Some(UiAction::Trigger {
                    action: ACTIVATE,
                    source,
                    ..
                }) if source == popup
            ));
        } else {
            assert_eq!(action, None, "blocked ray triggered an action");
        }
        assert_eq!(actions.next(), None);
    }
}

const TARGETS: usize = 64;
const DAMAGE_SLOTS: usize = 2 * TARGETS;
const HZ: u64 = 120;
const DT: f32 = 1.0 / HZ as f32;
const VIEWPORT: Rect = Rect::new(0.0, 0.0, 640.0, 360.0);
const VIEW_PROJECTION: [[f32; 4]; 4] = [
    [1.25, 0.0, 0.0, 0.0],
    [0.0, 1.5, 0.0, 0.0],
    [0.0, 0.0, 0.0, -1.0],
    [0.0, 0.0, 1.0, 0.0],
];
const DAMAGE_MOTION: DamageNumberMotion = DamageNumberMotion {
    duration: 2.0,
    drift: [8.0, -24.0],
    arc_height: 10.0,
};
const DAMAGE_EVENTS: [DamageNumberEvent; 2] = [
    DamageNumberEvent {
        amount: 42.0,
        critical: false,
    },
    DamageNumberEvent {
        amount: 99.0,
        critical: true,
    },
];

fn project_targets(frame: u64) -> [Option<WorldMarkerProjection>; TARGETS] {
    std::array::from_fn(|index| {
        let sweep = ((frame + index as u64 * 7) % HZ) as f32 * 0.004 - 0.24;
        WorldMarker {
            id: index as u64,
            position: [
                (index % 8) as f32 * 0.65 - 2.3 + sweep,
                (index / 8) as f32 * 0.48 - 1.7 - sweep,
                -5.0 - (index % 5) as f32 * 0.2,
            ],
        }
        .project(&VIEW_PROJECTION, VIEWPORT, VIEWPORT, None)
    })
}

fn hud_source() -> String {
    let mut source = String::from(
        r#"@fret(1)

component Markers() wraps headless::GameWorldMarkers {
    stack(key: "markers", w: 640px, h: 360px, hit: .none, anchor: .top_start) {
"#,
    );
    for index in 0..TARGETS {
        writeln!(
            source,
            r#"            frame(key: "m{index}", item_key: {index}u64, anchor: .top_start, w: 6px, h: 6px, bg: #36adc9) as part slot"#
        )
        .expect("write marker slot");
    }
    source.push_str(
        r#"    }
}
component Damage() wraps headless::GameDamageNumbers {
    stack(key: "damage", anchor: .top_start, w: 640px, h: 360px, hit: .none) {
"#,
    );
    for index in 0..DAMAGE_SLOTS {
        writeln!(
            source,
            r#"            host_slot(key: "d{index}", item_key: {index}u64, anchor: .top_start, w: 48px, h: 20px, a11y: .decorative) as part slot"#
        )
        .expect("write damage slot");
    }
    source.push_str("    }\n}\nexport component Main() {\n    stack(w: 640px, h: 360px) {\n        Markers()\n        Damage()\n    }\n}\n");
    source
}

#[derive(Debug, Default)]
struct FrameWork(Mutex<CoreFrameStats>);

impl UiObserver for FrameWork {
    fn on_frame(&self, stats: CoreFrameStats) {
        *self.0.lock().expect("frame work") = stats;
    }
}

#[test]
fn moving_targets_and_damage_slots_at_120hz_keep_layout_and_work_bounded() {
    const WARMUP: u64 = 8;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = parse_blueprint(&hud_source())
        .expect("parse procedural HUD")
        .compile(GAME_TAGS)
        .expect("compile game tags")
        .mount(
            &mut tree,
            &mut store,
            "Main",
            MountOptions {
                track_changes: true,
                ..MountOptions::default()
            },
        )
        .expect("mount procedural HUD");
    let root = mount.root();
    let label_style = NodeStyle::default().with(|style| {
        style.width = Length::Px(48.0);
        style.height = Length::Px(20.0);
        style.clip_children = true;
        style.text_color = Color::WHITE;
    });
    let typography = TextStyle::default().with(|style| style.white_space = WhiteSpace::NoWrap);
    let damage_labels: [_; DAMAGE_SLOTS] = std::array::from_fn(|index| {
        let carrier = tree
            .find_by_key(root, &format!("d{index}"))
            .expect("damage carrier");
        assert!(mount.is_host_container(carrier));
        let label = tree
            .spawn_child(carrier, NodeKind::Text("0".into()), label_style.clone())
            .expect("fixed-box damage label");
        tree.node_mut(label)
            .unwrap()
            .set_text_style(Some(typography.clone()))
            .unwrap();
        label
    });
    let input = |frame| {
        let dt = if frame == 0 { 0.0 } else { DT };
        SurfaceFrameInput::new(
            root,
            ViewportMetrics::new([VIEWPORT.width, VIEWPORT.height]),
            1.0,
            dt,
        )
        .with_clock(FrameClockSample {
            frame_epoch: frame,
            monotonic_ns: frame * 1_000_000_000 / HZ,
            dt_seconds: dt,
        })
    };
    let mut text = TextLayoutCache::new();
    text.register_font_blob(Blob::new(Arc::new(ttf_noto_sans::REGULAR)));
    let mut paint = PaintCache::new();
    let mut draw = DrawList::new();
    SurfaceFrame {
        tree: &mut tree,
        store: &mut store,
        text: &mut text,
        paint_cache: &mut paint,
        draw_list: &mut draw,
    }
    .step(input(0), [&mut mount], |_| {})
    .expect("initialize retained HUD layout");

    let markers = tree.find_by_key(root, "markers").expect("marker container");
    let damage = tree.find_by_key(root, "damage").expect("damage container");
    let marker_mount =
        GameHudMount::attach(&mut tree, &store, &mount, markers).expect("bind marker slots");
    let damage_mount =
        GameHudMount::attach(&mut tree, &store, &mount, damage).expect("bind damage slots");
    let marker_slot = tree.find_by_key(root, "m0").expect("first marker slot");
    let damage_slot = damage_labels[1];
    let mut pool = DamageNumberPool::new(DAMAGE_SLOTS);
    let mut previous = project_targets(0);
    for marker in previous.iter().flatten() {
        for event in DAMAGE_EVENTS {
            pool.spawn_at(event, DAMAGE_MOTION, marker.position())
                .expect("fill pooled damage slot");
        }
    }

    let work = Arc::new(FrameWork::default());
    tree.set_observer(Some(work.clone()));
    let live_nodes = tree.len();
    #[cfg(not(debug_assertions))]
    let mut peak = (std::time::Duration::ZERO, 0);
    for frame in 1..=WARMUP + HZ {
        #[cfg(not(debug_assertions))]
        let start = std::time::Instant::now();

        let targets = project_targets(frame);
        let target = (frame as usize - 1) % TARGETS;
        let anchor = targets[target].expect("live damage anchor").position();
        pool.tick(DT);
        for event in DAMAGE_EVENTS {
            pool.spawn_at_evicting(event, DAMAGE_MOTION, anchor)
                .expect("recycle pooled damage slot");
        }
        assert!(marker_mount.project_world_markers(&mut tree, &targets));
        assert!(damage_mount.project_damage(&mut tree, &pool));
        let result = SurfaceFrame {
            tree: &mut tree,
            store: &mut store,
            text: &mut text,
            paint_cache: &mut paint,
            draw_list: &mut draw,
        }
        .finish(input(frame), |input, tree, text| {
            input.layout(tree, text);
            None
        });

        #[cfg(not(debug_assertions))]
        if frame > WARMUP {
            peak = peak.max((start.elapsed(), frame));
        }

        assert!(result.repainted, "frame {frame} reused stale paint");
        let stats = *work.0.lock().expect("frame work");
        assert_eq!(stats.layout_passes, 0, "frame {frame} ran Taffy");
        assert_eq!(
            (stats.live_nodes, stats.spawned, stats.removed),
            (live_nodes, 0, 0),
            "frame {frame} mutated retained topology"
        );
        assert_eq!(
            stats.glyphs,
            5 * TARGETS,
            "frame {frame} did not paint all damage slots"
        );
        let marker_quads = draw
            .commands()
            .iter()
            .filter(|command| matches!(command, DrawCmd::SdfQuad { .. }))
            .count();
        let damage_runs = draw
            .commands()
            .iter()
            .filter(|command| matches!(command, DrawCmd::GlyphRun { .. }))
            .count();
        assert_eq!(
            (marker_quads, damage_runs),
            (TARGETS, DAMAGE_SLOTS),
            "frame {frame} paint work"
        );
        assert!(
            stats.draw_commands <= 3 * TARGETS + 5 * DAMAGE_SLOTS,
            "frame {frame} emitted {} commands",
            stats.draw_commands
        );
        for (last, current) in previous.iter().zip(&targets) {
            let current = current.expect("project moving target");
            assert!(matches!(
                current.placement,
                WorldMarkerPlacement::Onscreen(_)
            ));
            assert_ne!(
                last.expect("prior target projection").position(),
                current.position()
            );
        }
        previous = targets;

        let marker = tree.paint_bounds(marker_slot).expect("painted marker");
        let damage = tree
            .paint_bounds(damage_slot)
            .expect("painted damage number");
        for (observed, expected) in [
            (
                [marker.x, marker.y],
                targets[0].expect("first target").position(),
            ),
            (
                [damage.x, damage.y],
                pool.project(1).expect("active damage slot").offset,
            ),
        ] {
            assert!(
                (observed[0] - expected[0]).abs() < 0.001
                    && (observed[1] - expected[1]).abs() < 0.001,
                "frame {frame}: {observed:?} != {expected:?}"
            );
        }
        assert_eq!(
            tree.text_content(damage_slot).map(|text| text.as_str()),
            Some("99!")
        );
    }

    #[cfg(not(debug_assertions))]
    {
        let (elapsed, frame) = peak;
        eprintln!(
            "Helios HUD at {HZ} Hz peaked at {elapsed:?} on frame {frame} over {HZ} warmed frames"
        );
        assert!(
            elapsed < std::time::Duration::from_micros(350),
            "Helios HUD frame {frame} took {elapsed:?}"
        );
    }
}

#[cfg(all(feature = "golden", not(target_arch = "wasm32")))]
mod gpu {
    use fret_game::strategy::HdrCalibration;
    use fret_render::{Color, Corners, DrawCmd, DrawList, Rect, UiSurface};
    use fret_wgpu::{BackdropSource, PassTargetKey, UiPassState, UiRenderPass, WgpuUiRenderer};

    const SIDE: u32 = 64;
    const GLARE: f32 = 25.0;
    const BACKGROUND: wgpu::Color = wgpu::Color {
        r: 0.125,
        g: 0.125,
        b: 0.125,
        a: 1.0,
    };

    #[test]
    fn linear_glare_and_backdrop_survive_sdr_hdr_sdr_target_switches() {
        let instance = wgpu::Instance::default();
        let adapter = pollster::block_on(instance.request_adapter(&Default::default()))
            .expect("headless GPU adapter");
        let (device, queue) = pollster::block_on(adapter.request_device(&Default::default()))
            .expect("headless GPU device");
        let mut renderer = WgpuUiRenderer::new(&device, &adapter).expect("GPU UI renderer");
        let mut scene_state = renderer.create_pass_state();
        let mut hud_state = renderer.create_pass_state();
        let calibration = HdrCalibration::new(80.0, 160.0, 640.0).expect("HDR calibration");
        let surface = UiSurface::ScreenOverlay {
            width: SIDE as f32,
            height: SIDE as f32,
            scale_factor: 1.0,
        };
        let mut scene = DrawList::new();
        scene.push_quad(
            Rect::new(32.0, 0.0, 1.0, SIDE as f32),
            Color::from_linear(GLARE, GLARE, GLARE, 1.0),
            Default::default(),
            1.0,
            Default::default(),
        );
        let mut hud = DrawList::new();
        hud.push(DrawCmd::BackdropBlur {
            bounds: Rect::new(8.0, 8.0, 48.0, 48.0),
            corners: Corners::default(),
            radius: 12.0,
            opacity: 1.0,
            saturation: 1.0,
        });
        hud.push_quad(
            Rect::new(4.0, 0.0, 8.0, 8.0),
            Color::from_linear(0.25, 0.25, 0.25, 1.0),
            Default::default(),
            1.0,
            Default::default(),
        );

        let mut capture = |format: wgpu::TextureFormat, white_scale| {
            let target = PassTargetKey::new(format);
            hud_state.set_hdr_white_scale(white_scale);
            renderer
                .prepare(&mut scene_state, &queue, &scene, target, surface)
                .expect("prepare procedural emitter");
            renderer
                .prepare(&mut hud_state, &queue, &hud, target, surface)
                .expect("prepare HUD glass");
            assert_eq!(hud_state.backdrop_count(), 1);

            let attachment = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("Helios scene and HUD"),
                size: wgpu::Extent3d {
                    width: SIDE,
                    height: SIDE,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            });
            let view = attachment.create_view(&Default::default());
            let mut encoder = device.create_command_encoder(&Default::default());
            record(
                &renderer,
                &scene_state,
                &mut encoder,
                &view,
                wgpu::LoadOp::Clear(BACKGROUND),
            );
            renderer
                .prepare_layers(
                    &mut hud_state,
                    &mut encoder,
                    [SIDE; 2],
                    BackdropSource::Copy(&attachment),
                )
                .expect("filter resolved scene backdrop");
            record(
                &renderer,
                &hud_state,
                &mut encoder,
                &view,
                wgpu::LoadOp::Load,
            );

            let pixel_bytes = format.block_copy_size(None).expect("color texel size");
            let row_bytes = SIDE * pixel_bytes;
            let readback = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("Helios pixel probes"),
                size: u64::from(row_bytes * SIDE),
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            });
            encoder.copy_texture_to_buffer(
                attachment.as_image_copy(),
                wgpu::TexelCopyBufferInfo {
                    buffer: &readback,
                    layout: wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(row_bytes),
                        rows_per_image: None,
                    },
                },
                attachment.size(),
            );
            let submission = queue.submit([encoder.finish()]);
            let (send, recv) = std::sync::mpsc::sync_channel(1);
            readback.map_async(wgpu::MapMode::Read, .., move |result| {
                send.send(result).expect("readback receiver");
            });
            device
                .poll(wgpu::PollType::Wait {
                    submission_index: Some(submission),
                    timeout: None,
                })
                .expect("wait for pixel probes");
            recv.recv()
                .expect("readback callback")
                .expect("map pixel probes");
            let pixels = readback.get_mapped_range(..).expect("mapped pixels");
            if format == wgpu::TextureFormat::Rgba8UnormSrgb
                && let Some(dir) = std::env::var_os("FRET_GOLDEN_ARTIFACT_DIR")
            {
                let path = std::path::PathBuf::from(dir).join("helios-breach-sdr.png");
                fret_test::golden::RgbaImage::from_rgba8([SIDE; 2], pixels.to_vec())
                    .unwrap()
                    .save_png(&path)
                    .unwrap();
            }
            [[32, 3], [32, 32], [39, 32], [12, 32], [8, 3]].map(|[col, row]| {
                let offset = (row * row_bytes + col * pixel_bytes) as usize;
                if format == wgpu::TextureFormat::Rgba16Float {
                    u16::from_le_bytes([pixels[offset], pixels[offset + 1]])
                } else {
                    u16::from(pixels[offset])
                }
            })
        };

        let sdr_format = wgpu::TextureFormat::Rgba8UnormSrgb;
        let sdr = capture(sdr_format, 1.0);
        let hdr = capture(
            wgpu::TextureFormat::Rgba16Float,
            calibration.sdr_white_scale(),
        );
        assert_eq!(
            capture(sdr_format, 1.0),
            sdr,
            "SDR output changed after HDR"
        );
        assert_eq!(sdr[0], 255, "SDR emitter should saturate");
        const HALF_25: u16 = 0x4e40;
        const HALF_0_5: u16 = 0x3800;
        assert_eq!(
            hdr[0], HALF_25,
            "unfiltered HDR emitter should retain 25.0 linear"
        );
        assert_eq!(
            hdr[4], HALF_0_5,
            "HDR white calibration should double 0.25 linear UI gray"
        );
        assert!(sdr[4].abs_diff(137) <= 1, "SDR gray should be sRGB-encoded");
        for [peak, filtered, halo, dark, _] in [sdr, hdr] {
            assert!(
                dark < halo && halo < filtered && filtered < peak,
                "expected ascending backdrop samples from dark to raw peak, got {dark}, {halo}, {filtered}, {peak}"
            );
        }
    }

    fn record(
        renderer: &WgpuUiRenderer,
        state: &UiPassState,
        encoder: &mut wgpu::CommandEncoder,
        view: &wgpu::TextureView,
        load: wgpu::LoadOp<wgpu::Color>,
    ) {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load,
                    store: wgpu::StoreOp::Store,
                },
            })],
            ..Default::default()
        });
        renderer
            .render_screen(state, &mut UiRenderPass::new(&mut pass, [SIDE; 2]))
            .expect("record caller-owned pass");
    }
}
