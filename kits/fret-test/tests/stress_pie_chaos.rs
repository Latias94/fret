#![cfg(not(target_arch = "wasm32"))]
#![forbid(unsafe_code)]

use std::{
    num::NonZeroU32,
    sync::{Arc, Mutex},
};

use fret_canvas::{CURVE_SDF_SHADER_WGSL, SdfCurveInstance};
use fret_core::{
    FocusMode, FocusOnPointer, FrameClockSample, InputEvent, KeyCode, KeyStroke, NodeId, NodeKind,
    NodeStyle, PointerButton, PointerId, TreeError, UiTree,
    behaviors::{Interaction, Layer, LayerKind},
    input::{Modifiers, PointerCapture},
    layout::{Direction, Length, Position, ViewportMetrics},
    observe::{CoreFrameStats, UiObserver},
    paint::{PaintCache, PaintOverlay, PaintOverlayContext},
    text::{Blob, TextLayoutCache, TextStyle},
};
use fret_data::{
    BlueprintDraft, DataStore, GpuAdmissionResource, GpuSurfaceBounds, MountId, NodeAddress,
    PatchOp, PathPrivacy, SandboxPolicy, ValidationKind,
    asset::{
        AssetBytes, AssetProvider, CompositeAssetProvider, LoadOutcome, MemoryAssetProvider,
        load_blueprint,
    },
    frame::{SurfaceFrame, SurfaceFrameInput},
    parse_blueprint,
    patch::{EnvironmentScope, MountOptions, MountedBlueprint},
};
use fret_dockspace::{
    DockChromeState, SolvedSurface, TabLabelMeasurer, TabTextNodes,
    dockspace::{
        Axis, DefaultMetrics, DockLayout, DockNode, DockPolicy, DockRoot, DockSurface, Dockspace,
        ItemId, LayoutDirection, LogicalRect, RootId, SurfaceId,
    },
};
use fret_game::{
    combat::{DamageNumberEvent, DamageNumberMotion, DamageNumberPool},
    mount::{GAME_TAGS, GameHudMount},
    spatial::WorldMarker,
};
use fret_graph::{
    EdgeId, GraphConfig, GraphController, GraphEdge, GraphLodTier, GraphNode, GraphNodeId,
    GraphPaint, GraphRenderOutput, GraphSnapshot, GraphWirePaint, PortDirection, PortId, PortRef,
    PortSide, PortSlot, PortSpec, record_graph_sandwich,
};
use fret_render::{Color, DrawCmd, DrawList, MaterialId, QUAD_SHADER_PRELUDE, Rect};
use fret_ui_assets::BuiltinAssetProvider;

const SIZE: [f32; 2] = [900.0, 540.0];
const HZ: u64 = 120;
const DT: f32 = 1.0 / HZ as f32;
const VIEWPORT: ItemId = ItemId::new(1);
const GRAPH: ItemId = ItemId::new(2);
const MOUSE: PointerId = PointerId::Mouse;

fn dock(text: &mut TextLayoutCache) -> SolvedSurface {
    let surface = SurfaceId::new(1);
    let split = DockNode::split(
        Axis::Horizontal,
        [
            (DockNode::pane(VIEWPORT), 0.6),
            (DockNode::pane(GRAPH), 0.4),
        ],
    )
    .unwrap();
    let layout = DockLayout::new([DockSurface::new(
        surface,
        DockRoot::new(RootId::new(1), split),
    )])
    .unwrap();
    let dock = Dockspace::from_layout(layout, DockPolicy::default()).unwrap();
    let mut labels = TabTextNodes::new();
    let style = TextStyle::default();
    let mut measurer = TabLabelMeasurer::new(
        text,
        &mut labels,
        style.resolve(Direction::Ltr, None, 13.0),
        1.0,
    );
    DockChromeState::new()
        .solve(
            &dock,
            surface,
            LogicalRect::new(0.0, 0.0, f64::from(SIZE[0]), f64::from(SIZE[1])).unwrap(),
            LayoutDirection::Ltr,
            &DefaultMetrics,
            &mut measurer,
        )
        .unwrap()
}

fn positioned(rect: Rect, style: &mut NodeStyle) {
    style.position = Position::Absolute;
    style.inset.left = Some(Length::Px(rect.x));
    style.inset.top = Length::Px(rect.y);
    style.width = Length::Px(rect.width);
    style.height = Length::Px(rect.height);
}

fn studio_hud(tree: &mut UiTree, store: &mut DataStore) -> MountedBlueprint {
    let provider = BuiltinAssetProvider::new();
    let mut memory = MemoryAssetProvider::new(provider.package_roots().clone());
    memory
        .insert(
            "pie.fret",
            AssetBytes::Static(include_bytes!(
                "../../fret-game/tests/fixtures/play_in_editor.fret"
            )),
        )
        .unwrap();
    let mut assets = CompositeAssetProvider::new(memory, provider).unwrap();
    let uri = assets.package_roots().resolve("pie.fret").unwrap();
    let LoadOutcome::Ready(blueprint) = load_blueprint(&mut assets, &uri).unwrap() else {
        panic!("embedded Studio and game components must resolve synchronously");
    };
    for (key, value) in [
        ("play.health.shield", 0.8.into()),
        ("play.objective", 0.25.into()),
        ("editor.status", "Helios Breach running".into()),
    ] {
        let path = store.path(key);
        assert!(store.set(path, value));
    }
    blueprint
        .compile(GAME_TAGS)
        .unwrap()
        .mount(
            tree,
            store,
            "PlayInEditor",
            MountOptions {
                track_changes: true,
                ..Default::default()
            },
        )
        .unwrap()
}

fn restricted_mod(
    tree: &mut UiTree,
    store: &mut DataStore,
    scene: NodeId,
    name: &str,
    source: &str,
) -> (MountedBlueprint, SandboxPolicy) {
    let namespace = MountId(name.into());
    let mut policy = SandboxPolicy::for_mount(namespace.clone());
    policy.limits.max_overlays = 1;
    policy.limits.max_string_bytes = 64;
    policy.limits.gpu.max_backdrop_blurs = 0;
    policy.gpu_surface = Some(GpuSurfaceBounds {
        attachment_extent: [SIZE[0] as u32, SIZE[1] as u32],
        max_scale: 1.0,
        max_samples_per_pixel: NonZeroU32::MIN,
    });
    policy
        .allow_read("host.atlas.line")
        .allow_read("host.secret");
    let mount = BlueprintDraft::new(parse_blueprint(source).unwrap())
        .mount_with_options(
            tree,
            store,
            "Main",
            MountOptions {
                namespace: Some(namespace),
                environment: EnvironmentScope::Shared(scene),
                track_changes: true,
                ..Default::default()
            },
            &policy,
        )
        .unwrap();
    tree.append_child(scene, mount.root()).unwrap();
    (mount, policy)
}

fn graph_controller(viewport: Rect) -> GraphController {
    let port = PortId(1);
    let nodes = [
        (
            GraphNodeId(1),
            "View",
            [-132.0, -48.0],
            PortDirection::Output,
            PortSide::Right,
        ),
        (
            GraphNodeId(2),
            "Exposure",
            [44.0, 16.0],
            PortDirection::Input,
            PortSide::Left,
        ),
    ]
    .map(|(id, title, position, direction, side)| {
        let mut node = GraphNode::new(id, title, position, [92.0, 40.0]);
        node.ports.push(PortSpec {
            key: port,
            direction,
            label: "Color".into(),
            type_tag: "rgba".into(),
            slot: PortSlot::Anchored {
                side,
                fraction: 0.5,
            },
        });
        node
    });
    let edge = GraphEdge::new(
        EdgeId(1),
        PortRef::new(nodes[0].id, port),
        PortRef::new(nodes[1].id, port),
    );
    let snapshot = GraphSnapshot::new(nodes, [edge], []).unwrap();
    GraphController::new(snapshot, viewport, GraphConfig::default()).unwrap()
}

struct GraphPane {
    node: NodeId,
    controller: GraphController,
    output: GraphRenderOutput,
    curve: MaterialId,
    retained_calls: usize,
}

impl PaintOverlay for GraphPane {
    fn bounds(&self, node: NodeId, bounds: Rect) -> Option<Rect> {
        (node == self.node).then_some(bounds)
    }

    fn paint(&mut self, _: &UiTree, context: PaintOverlayContext, list: &mut DrawList) {
        assert_eq!(context.bounds, self.controller.viewport());
        assert_eq!(context.opacity, 1.0);
        record_graph_sandwich(
            &self.controller,
            &GraphPaint::default(),
            GraphWirePaint::Analytic {
                curve: self.curve,
                stroke: self.curve,
            },
            &mut self.output,
            list,
            |_, widget| {
                assert!(!widget.labels.is_empty());
                self.retained_calls += 1;
            },
        );
    }
}

#[derive(Debug, Default)]
struct FrameWork(Mutex<CoreFrameStats>);

impl UiObserver for FrameWork {
    fn on_frame(&self, stats: CoreFrameStats) {
        *self.0.lock().unwrap() = stats;
    }
}

fn host_input(tree: &mut UiTree, scene: NodeId, event: InputEvent) -> bool {
    if let InputEvent::KeyDown {
        stroke,
        repeat: false,
    } = &event
        && stroke.key == KeyCode::Function(1)
        && stroke.modifiers
            == (Modifiers {
                shift: true,
                ..Default::default()
            })
        && tree.pointer_capture(MOUSE).is_some()
    {
        let _ = tree.dispatch_surface_pointer(
            scene,
            InputEvent::PointerCancel { id: MOUSE },
            Default::default(),
        );
        return true;
    }
    tree.dispatch(scene, event, Default::default()).consumed
}

#[test]
fn play_in_editor_contains_four_mods_and_renders_a_live_schematic_at_120hz() {
    run_play_in_editor(wgpu::Backends::NOOP);
}

#[test]
#[ignore = "requires a live GPU adapter on the host"]
fn play_in_editor_preserves_gpu_glyph_residency() {
    run_play_in_editor(wgpu::Backends::PRIMARY);
}

fn run_play_in_editor(backends: wgpu::Backends) {
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut text = TextLayoutCache::new();
    text.register_font_blob(Blob::new(Arc::new(ttf_noto_sans::REGULAR)));
    let scene = tree.spawn(NodeKind::Box, NodeStyle::default());
    let dock = dock(&mut text);
    let dock_rect = |item| {
        let bounds = dock.placement(item).unwrap().layout_bounds;
        Rect::new(bounds.x, bounds.y, bounds.width, bounds.height)
    };
    let mut hud = studio_hud(&mut tree, &mut store);
    tree.append_child(scene, hud.root()).unwrap();
    let hud_rect = dock_rect(VIEWPORT);
    tree.node_mut(hud.root())
        .unwrap()
        .edit_style(|style| positioned(hud_rect, style))
        .unwrap();
    let hud_capture = tree
        .spawn_child(
            hud.root(),
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                positioned(Rect::new(8.0, 200.0, 80.0, 24.0), style);
                style.background = Color::WHITE;
                style.focus_mode = FocusMode::All;
            }),
        )
        .unwrap();
    tree.set_focus_on_pointer(hud_capture, FocusOnPointer::KeepPrior);
    let editor_focus = tree
        .find_by_key(hud.root(), "label")
        .expect("Studio status label");
    tree.node_mut(editor_focus)
        .unwrap()
        .edit_style(|style| style.focus_mode = FocusMode::All)
        .unwrap();

    let graph_rect = dock_rect(GRAPH);
    let graph_node = tree
        .spawn_child(
            scene,
            NodeKind::Box,
            NodeStyle::default().with(|style| positioned(graph_rect, style)),
        )
        .unwrap();
    let mut gpu = CurveRenderer::new(backends);
    let mut graph = GraphPane {
        node: graph_node,
        controller: graph_controller(graph_rect),
        output: GraphRenderOutput::default(),
        curve: gpu.curve,
        retained_calls: 0,
    };

    let secret_path = store.path("host.secret");
    assert!(store.set_privacy(secret_path, PathPrivacy::Secret));
    let atlas_path = store.path("host.atlas.line");
    assert!(store.set(atlas_path, "Mod".into()));
    let (mut fill, fill_policy) = restricted_mod(
        &mut tree,
        &mut store,
        scene,
        "mod.fill",
        r#"
@fret(1)
template Main { box { key: "fill"; width: 8px; height: 8px; bg: #f00 } }
"#,
    );
    let (mut modal, _) = restricted_mod(
        &mut tree,
        &mut store,
        scene,
        "mod.modal",
        r#"
@fret(1)
template Main { box { key: "host"; width: 40px; height: 32px } }
"#,
    );
    let (mut atlas, _) = restricted_mod(
        &mut tree,
        &mut store,
        scene,
        "mod.atlas",
        r#"
@fret(1)
template Main { text { key: "atlas"; value: host.atlas.line; font-size: 13px } }
"#,
    );
    let (mut secret, secret_policy) = restricted_mod(
        &mut tree,
        &mut store,
        scene,
        "mod.pipe",
        r#"
@fret(1)
computed label: Value = "Unknown"
template Main { text { key: "probe"; value: label } }
"#,
    );

    let fill_patch = parse_blueprint(
        r#"@fret(1)
template Main { box { key: "fill"; width: 900px; height: 540px; backdrop-blur: 36px } }"#,
    )
    .unwrap();
    let issues = BlueprintDraft::from_mounted(&fill)
        .apply(
            &mut tree,
            &mut store,
            &mut fill,
            &fill_policy,
            [PatchOp::UpdateProps {
                target: NodeAddress::Key("fill".into()),
                props: fill_patch.declarations[0].children[0].entries.to_vec(),
            }],
        )
        .unwrap_err();
    assert_eq!(
        issues[0].kind,
        ValidationKind::GpuLimit(GpuAdmissionResource::BackdropBlurs)
    );
    assert_eq!(fill.gpu_admission_budget().offscreen_samples, 0);
    let issues = BlueprintDraft::from_mounted(&secret)
        .apply(
            &mut tree,
            &mut store,
            &mut secret,
            &secret_policy,
            [PatchOp::SetComputed {
                path: "label".into(),
                expression: "host.secret".into(),
            }],
        )
        .unwrap_err();
    assert_eq!(issues[0].kind, ValidationKind::ReadPath);

    let modal_panel = || {
        NodeStyle::default().with(|style| {
            style.width = Length::Px(40.0);
            style.height = Length::Px(24.0);
            style.focus_mode = FocusMode::All;
        })
    };
    let panel = tree
        .spawn_child(modal.root(), NodeKind::Box, modal_panel())
        .unwrap();
    let extra = tree
        .spawn_child(modal.root(), NodeKind::Box, modal_panel())
        .unwrap();
    let mut paint = PaintCache::new();
    let mut draw = DrawList::new();
    let input = |frame| {
        SurfaceFrameInput::new(scene, ViewportMetrics::new(SIZE), 1.0, DT).with_clock(
            FrameClockSample {
                frame_epoch: frame,
                monotonic_ns: frame * 1_000_000_000 / HZ,
                dt_seconds: DT,
            },
        )
    };
    let mut mounts = [&mut hud, &mut fill, &mut modal, &mut atlas, &mut secret];
    let show = |tree: &mut UiTree,
                store: &mut DataStore,
                text: &mut TextLayoutCache,
                paint_cache: &mut PaintCache,
                draw_list: &mut DrawList,
                graph: &mut GraphPane,
                frame| {
        SurfaceFrame {
            tree,
            store,
            text,
            paint_cache,
            draw_list,
        }
        .finish(input(frame), |input, tree, text| {
            input.layout(tree, text);
            Some(graph)
        })
    };
    SurfaceFrame {
        tree: &mut tree,
        store: &mut store,
        text: &mut text,
        paint_cache: &mut paint,
        draw_list: &mut draw,
    }
    .step(
        input(0),
        mounts.iter_mut().map(|mount| &mut **mount),
        |_| {},
    )
    .unwrap();
    assert!(tree.set_focus_in(scene, editor_focus));
    assert!(
        tree.open_layer(scene, Layer::new(panel, LayerKind::Modal))
            .is_ok()
    );
    assert_eq!(
        tree.open_layer(scene, Layer::new(extra, LayerKind::Modal)),
        Err(TreeError::MountOverlayLimit(1))
    );
    assert!(tree.can_interact_in(scene, hud_capture, Interaction::Activate));
    assert_eq!(tree.focused(), Some(editor_focus));
    show(
        &mut tree, &mut store, &mut text, &mut paint, &mut draw, &mut graph, 1,
    );
    assert_eq!(graph.retained_calls, 1);
    assert!(
        draw.commands()
            .iter()
            .any(|command| matches!(command, DrawCmd::GlyphRun { .. }))
    );
    if let Some(first) = gpu.prepare(&draw, &text) {
        assert_eq!(first.custom_materials, 1);
        assert!(first.glyph_instances > 0 && first.atlas_rasterizations > 0);
    }

    let capture_bounds = tree.visual_bounds(hud_capture).unwrap();
    let point = [
        capture_bounds.x + 0.5 * capture_bounds.width,
        capture_bounds.y + 0.5 * capture_bounds.height,
    ];
    assert_eq!(tree.hit_test(scene, point), Some(hud_capture));
    host_input(
        &mut tree,
        scene,
        InputEvent::PointerDown {
            id: MOUSE,
            button: PointerButton::Primary,
            point,
        },
    );
    assert_eq!(tree.focused(), Some(editor_focus));
    assert!(tree.capture_pointer(PointerCapture {
        id: MOUSE,
        button: PointerButton::Primary,
        target: hud_capture,
        pointer_lock: false,
        cancel_on_escape: false
    }));
    host_input(
        &mut tree,
        scene,
        InputEvent::KeyDown {
            stroke: KeyStroke::logical(KeyCode::Function(1), Modifiers::default()),
            repeat: false,
        },
    );
    assert_eq!(tree.pointer_capture(MOUSE).unwrap().target, hud_capture);
    assert!(host_input(
        &mut tree,
        scene,
        InputEvent::KeyDown {
            stroke: KeyStroke::logical(
                KeyCode::Function(1),
                Modifiers {
                    shift: true,
                    ..Default::default()
                }
            ),
            repeat: false
        }
    ));
    assert!(tree.pointer_capture(MOUSE).is_none());
    assert_eq!(tree.focused(), Some(editor_focus));
    assert!(tree.layers().contains(panel));

    let damage = tree.find_by_key(mounts[0].root(), "damage").unwrap();
    let damage = GameHudMount::attach(&mut tree, &store, mounts[0], damage).unwrap();
    let damage_slot = tree.find_by_key(mounts[0].root(), "damage-number").unwrap();
    let initial_damage = tree.paint_bounds(damage_slot).unwrap();
    let atlas_node = tree.find_by_key(mounts[3].root(), "atlas").unwrap();
    let probe = tree.find_by_key(mounts[4].root(), "probe").unwrap();
    let resident_probe = tree.visual_bounds(probe).unwrap();
    assert!(resident_probe.width > 0.0);
    let work = Arc::new(FrameWork::default());
    tree.set_observer(Some(work.clone()));
    assert!(graph.controller.set_view([0.0, 0.0], 0.34));
    assert_eq!(graph.controller.lod(), GraphLodTier::Overview);

    let glyph_flood = (0x4e00..0x4e80)
        .filter_map(char::from_u32)
        .collect::<String>();
    let mut pool = DamageNumberPool::new(1);
    let mut warm = None;
    for frame in 2..=HZ + 1 {
        assert!(
            store.set(
                secret_path,
                if frame % 2 == 0 {
                    "x"
                } else {
                    "Ä ██████ a much longer secret label"
                }
                .into()
            )
        );
        assert!(store.set(atlas_path, glyph_flood[3 * (frame as usize % 16)..].into()));
        mounts[3].flush(&mut tree, &mut store).unwrap();
        mounts[4].flush(&mut tree, &mut store).unwrap();
        let marker = WorldMarker {
            id: 1,
            position: [(frame as f32 * 0.05).sin() * 0.5, 0.1, 0.5],
        };
        let view_projection = [
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
        ];
        let projected = marker
            .project(&view_projection, hud_rect, hud_rect, None)
            .unwrap();
        pool.tick(DT);
        pool.spawn_at_evicting(
            DamageNumberEvent {
                amount: 42.0,
                critical: true,
            },
            DamageNumberMotion {
                duration: 1.0,
                drift: [0.0, -8.0],
                arc_height: 0.0,
            },
            [
                projected.position()[0] - hud_rect.x,
                projected.position()[1] - hud_rect.y,
            ],
        )
        .unwrap();
        assert!(damage.project_damage(&mut tree, &pool));
        assert!(graph.controller.set_view([frame as f64 * 0.125, 0.0], 0.34));
        assert!(
            show(
                &mut tree, &mut store, &mut text, &mut paint, &mut draw, &mut graph, frame
            )
            .repainted
        );
        assert_eq!(
            tree.visual_bounds(probe),
            Some(resident_probe),
            "frame {frame}: secret layout leakage"
        );
        assert_eq!(tree.kind(atlas_node), Some(&NodeKind::Text("Mod".into())));
        assert_eq!(
            work.0.lock().unwrap().layout_passes,
            0,
            "frame {frame}: Taffy relayout"
        );
        assert_eq!(graph.retained_calls, 1, "schematic frame shaped detail");
        assert!(graph.output.labels().is_empty());
        let Some(DrawCmd::CustomMaterial { payload, .. }) = draw
            .commands()
            .iter()
            .find(|cmd| matches!(cmd, DrawCmd::CustomMaterial { .. }))
        else {
            panic!("analytic wire missing")
        };
        assert_eq!(
            draw.material_payload(*payload).unwrap().len(),
            SdfCurveInstance::BYTE_SIZE
        );
        assert_ne!(tree.paint_bounds(damage_slot), Some(initial_damage));
        if let Some(stats) = gpu.prepare(&draw, &text) {
            assert_eq!(stats.custom_materials, 1);
            if let Some(glyph_count) = warm {
                assert_eq!(stats.glyph_instances, glyph_count);
                assert_eq!(
                    (stats.atlas_rasterizations, stats.atlas_upload_bytes),
                    (0, 0),
                    "frame {frame}: warmed glyphs lost residency"
                );
            }
            warm = Some(stats.glyph_instances);
        }
    }
}

struct CurveRenderer {
    renderer: fret_wgpu::WgpuUiRenderer,
    state: Option<fret_wgpu::UiPassState>,
    queue: wgpu::Queue,
    target: fret_wgpu::PassTargetKey,
    curve: MaterialId,
}

impl CurveRenderer {
    fn new(backends: wgpu::Backends) -> Self {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends,
            backend_options: wgpu::BackendOptions {
                noop: wgpu::NoopBackendOptions::enabled(),
                ..Default::default()
            },
            ..wgpu::InstanceDescriptor::new_without_display_handle()
        });
        let adapter =
            pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))
                .unwrap();
        let (device, queue) =
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default())).unwrap();
        let validation = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let mut renderer = fret_wgpu::WgpuUiRenderer::new(&device, &adapter).unwrap();
        let target = fret_wgpu::PassTargetKey::new(wgpu::TextureFormat::Rgba8UnormSrgb);
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("PIE analytic graph wire"),
            source: wgpu::ShaderSource::Wgsl(
                format!("{QUAD_SHADER_PRELUDE}\n{CURVE_SDF_SHADER_WGSL}").into(),
            ),
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: &[Some(renderer.material_layout())],
            immediate_size: 0,
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: None,
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs_main"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleStrip,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs_main"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: target.color_format(),
                    blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: None,
        });
        let curve = renderer.register_material(
            "pie.graph.curve",
            fret_wgpu::MaterialDesc {
                target,
                pipeline,
                shader_clipped: true,
                batchable: true,
                extra_layouts: [None; 3],
            },
        );
        if let Some(error) = pollster::block_on(validation.pop()) {
            panic!("PIE analytic curve pipeline: {error}");
        }
        let state = (adapter.get_info().backend != wgpu::Backend::Noop)
            .then(|| renderer.create_pass_state());
        Self {
            renderer,
            state,
            queue,
            target,
            curve,
        }
    }

    fn prepare(
        &mut self,
        draw: &DrawList,
        text: &TextLayoutCache,
    ) -> Option<fret_wgpu::FrameStats> {
        let state = self.state.as_mut()?;
        let stats = self
            .renderer
            .prepare_with_resolver(
                state,
                &self.queue,
                draw,
                self.target,
                fret_render::UiSurface::ScreenOverlay {
                    width: SIZE[0],
                    height: SIZE[1],
                    scale_factor: 1.0,
                },
                text,
            )
            .unwrap();
        self.queue.submit([]);
        Some(stats)
    }
}
