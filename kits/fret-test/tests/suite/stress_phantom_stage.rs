#![cfg(not(target_arch = "wasm32"))]

use std::{sync::Arc, time::Duration};

use allocation_counter::measure;
use fret_core::{
    ClipPath, DirtyFlags, NodeId, NodeKind, NodeStyle, Transform2d, UiTree, UiValue,
    behaviors::{Curve, MaterialParam, MotionProperty, TransitionSpec},
    layout::Length,
    paint::{PaintCache, extract_draw_list},
    text::{InlineBox, RichText, TextLayoutCache, TextSpan},
};
use fret_render::{
    ClipShape, Color, DrawCmd, DrawList, GlyphRunSource, Homography2d, MaterialId, Rect,
    ShaderComposer, ShaderFeatureFlags, ShaderModuleSource, UiSurface,
};
use fret_wgpu::{
    BackdropSource, MaterialDesc, PassTargetKey, RenderError, RenderSlotCall, UiRenderPass,
    WgpuUiRenderer, renderer::InstanceUpload,
};
use wgpu::{LoadOp, TextureUsages as Usage};

const SIDE: u32 = 128;
const SIZE: [u32; 2] = [SIDE; 2];
const STAGE: Rect = Rect::new(0.0, 0.0, SIDE as f32, SIDE as f32);
const SLOT_ID: u32 = 7;
const SLOT: Rect = Rect::new(32.0, 32.0, 64.0, 64.0);
const UNDERLAY: Rect = Rect::new(20.0, 36.0, 36.0, 8.0);
const GLASS: Rect = Rect::new(50.0, 48.0, 28.0, 32.0);
const HALFTONE: Rect = Rect::new(76.0, 32.0, 40.0, 16.0);
const CAPTION: Rect = Rect::new(28.0, 92.0, 72.0, 28.0);
const PROMPT_ID: u64 = 42;
const POLYGONS: usize = 96;
const SEED: u32 = 0x5048_414e;
const FRAMES: u32 = 10_000;
const STEP_MS: u32 = 40;
const RAMP_MS: u32 = 300;
const STEP_S: f32 = STEP_MS as f32 / 1_000.0;
const EPSILON: f64 = 1e-6;

const CYAN: Color = Color::from_linear(0.0, 1.0, 1.0, 1.0);
const RED: Color = Color::from_linear(1.0, 0.0, 0.0, 1.0);
const GREEN: Color = Color::from_linear(0.0, 1.0, 0.0, 1.0);
const TINT: [f32; 4] = [1.0, 1.0, 0.0, 1.0];
const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
const DEPTH: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;
const TARGET: PassTargetKey = PassTargetKey::new(FORMAT).with_depth_format(DEPTH);
const SURFACE: UiSurface = UiSurface::ScreenOverlay {
    width: STAGE.width,
    height: STAGE.height,
    scale_factor: 1.0,
};

const HALFTONE_WESL: &str = r"
import fret::prelude;

@if(halftone)
fn reveal(unit: vec2<f32>, phase: f32) -> f32 {
    let distance = length(fract(unit * vec2<f32>(5.0, 2.0)) - 0.5);
    return smoothstep(distance - 0.06, distance + 0.06, mix(-0.1, 0.8, phase));
}

@vertex fn vs_main(@builtin(vertex_index) vertex: u32,
                   @builtin(instance_index) instance: u32) -> FretVertex {
    return fret_quad_vertex(vertex, instance, 0.0);
}

@fragment fn fs_main(input: FretVertex) -> @location(0) vec4<f32> {
    let item = fret_instances[input.instance];
    let clip = fret_clip_coverage(input, item.clip);
    let phase = fret_material_payload_vec4(item, 0u).x;
    let tint = fret_material_payload_vec4(item, 1u);
    return fret_target_color(fret_premultiply(tint) * reveal(input.unit, phase) * clip * item.opacity);
}
";

const PRISM_WGSL: &str = r"
const POINTS = array<vec3<f32>, 8>(
    vec3<f32>(-1.0, -1.0, -1.0), vec3<f32>(1.0, -1.0, -1.0),
    vec3<f32>(1.0, 1.0, -1.0), vec3<f32>(-1.0, 1.0, -1.0),
    vec3<f32>(-1.0, -1.0, 1.0), vec3<f32>(1.0, -1.0, 1.0),
    vec3<f32>(1.0, 1.0, 1.0), vec3<f32>(-1.0, 1.0, 1.0),
);
const INDEX = array<u32, 36>(
    0u, 1u, 2u, 0u, 2u, 3u, 4u, 5u, 6u, 4u, 6u, 7u,
    0u, 4u, 7u, 0u, 7u, 3u, 1u, 5u, 6u, 1u, 6u, 2u,
    0u, 1u, 5u, 0u, 5u, 4u, 3u, 2u, 6u, 3u, 6u, 7u,
);
struct PrismVertex {
    @builtin(position) position: vec4<f32>,
    @location(0) @interpolate(flat) tint: vec3<f32>,
}
@vertex fn vs_main(@builtin(vertex_index) vertex: u32,
                   @builtin(instance_index) scene: u32) -> PrismVertex {
    let point = POINTS[INDEX[vertex]];
    let position = vec4<f32>(0.5 * point.x + 0.16 * point.z,
        0.5 * point.y + 0.12 * point.z, 0.5 + 0.2 * point.z, 1.0 + 0.2 * point.z);
    let near_tint = vec3<f32>(0.0, f32(scene), 1.0);
    return PrismVertex(position, select(vec3<f32>(1.0, 0.0, 1.0), near_tint, vertex < 6u));
}
@fragment fn fs_main(input: PrismVertex) -> @location(0) vec4<f32> {
    return vec4<f32>(input.tint, 1.0);
}
";

struct PhantomStage {
    tree: UiTree,
    root: NodeId,
    transition: NodeId,
    material: MaterialId,
    phase: MaterialParam,
    prompt: Rect,
    text: TextLayoutCache,
    paint: PaintCache,
    draws: DrawList,
}

impl PhantomStage {
    fn new(material: MaterialId) -> Self {
        let mut tree = UiTree::new();
        let root = tree.spawn(NodeKind::Box, NodeStyle::default());
        tree.node_mut(root).unwrap().set_bounds(STAGE).unwrap();

        for index in 0..POLYGONS {
            let skew = (index % 3) as f32 * 0.25;
            let mut points = [
                [0.75, 2.0],
                [3.0 + skew, 0.5],
                [6.5, 1.25],
                [5.5, 4.5],
                [1.25, 4.25],
            ];
            if !index.is_multiple_of(2) {
                points.reverse();
            }
            let bounds = Rect::new(
                8.0 + (index % 16) as f32 * 7.0,
                2.0 + (index / 16) as f32 * 5.0,
                7.0,
                5.0,
            );
            child(
                &mut tree,
                root,
                NodeKind::Box,
                bounds,
                NodeStyle::default().with(|style| {
                    style.background = CYAN;
                    style.clip_path = ClipPath::polygon(&points.map(|point| point.map(Length::Px)));
                    assert!(style.clip_path.is_some());
                }),
            );
        }
        child(&mut tree, root, NodeKind::Box, UNDERLAY, fill(RED));
        child(
            &mut tree,
            root,
            NodeKind::RenderSlot { id: SLOT_ID },
            SLOT,
            NodeStyle::default(),
        );
        child(
            &mut tree,
            root,
            NodeKind::Box,
            GLASS,
            NodeStyle::default().with(|style| style.backdrop_blur = 4.0),
        );
        let transition = child(
            &mut tree,
            root,
            NodeKind::custom(material),
            HALFTONE,
            NodeStyle::default(),
        );
        let phase = MaterialParam::float(0).unwrap();
        assert!(tree.set_material_parameter(
            transition,
            MaterialParam::vec4(16).unwrap(),
            &UiValue::Vec4(TINT),
        ));
        tree.set_transitions(
            transition,
            &[(
                MotionProperty::MaterialParam(phase),
                TransitionSpec {
                    duration: RAMP_MS as f32 / 1_000.0,
                    curve: Curve::Linear,
                },
            )],
        );

        let caption = child(
            &mut tree,
            root,
            NodeKind::Box,
            CAPTION,
            NodeStyle::default(),
        );
        tree.node_mut(caption)
            .unwrap()
            .set_transform(Transform2d {
                rotation: 0.23,
                origin: [0.0; 2],
                ..Default::default()
            })
            .unwrap();
        let label = "A\u{fffc}B";
        let rich_text = child(
            &mut tree,
            caption,
            NodeKind::RichText(Arc::new(RichText {
                text: label.into(),
                spans: vec![TextSpan {
                    range: 0..label.len(),
                    color: Some(Color::WHITE),
                    ..Default::default()
                }],
                inline_boxes: vec![InlineBox {
                    id: PROMPT_ID,
                    index: 1,
                    width: 12.0,
                    height: 10.0,
                    baseline: None,
                    vertical_align: Default::default(),
                }],
            })),
            CAPTION,
            NodeStyle::default(),
        );
        let mut text = TextLayoutCache::new();
        assert_eq!(text.register_font_bytes(ttf_noto_sans::REGULAR), 1);
        let (prompt_id, prompt) = {
            let mut placements = text.inline_boxes(&tree, rich_text);
            let placement = placements.next().expect("in-flow prompt placement");
            assert!(placements.next().is_none());
            placement
        };
        assert_eq!(prompt_id, PROMPT_ID);
        assert_eq!((prompt.width, prompt.height), (12.0, 10.0));
        let prompt = prompt.translated([CAPTION.x, CAPTION.y]);
        child(&mut tree, caption, NodeKind::Box, prompt, fill(GREEN));

        Self {
            tree,
            root,
            transition,
            material,
            phase,
            prompt,
            text,
            paint: PaintCache::new(),
            draws: DrawList::with_capacity(POLYGONS * 3 + 12, 2),
        }
    }

    fn retarget(&mut self, target: f64) {
        self.tree
            .set_material_parameter(self.transition, self.phase, &UiValue::F64(target));
    }

    fn extract(&mut self) {
        extract_draw_list(
            &self.tree,
            self.root,
            &mut self.text,
            &mut self.paint,
            1.0,
            &mut self.draws,
        );
    }

    fn check_paint(&self, frame: u64, expected_phase: f64) -> [f32; 2] {
        let (flood, sandwich) = self.draws.commands().split_at(POLYGONS * 3);
        for (index, tile) in flood.as_chunks::<3>().0.iter().enumerate() {
            let [
                DrawCmd::PushClip(shape @ ClipShape::Polygon(_)),
                DrawCmd::SdfQuad { bounds, fill, .. },
                DrawCmd::PopClip,
            ] = tile
            else {
                panic!("frame {frame}: malformed polygon draw {index}: {tile:?}");
            };
            let clip = self.draws.resolve_clip(*shape, None).unwrap();
            assert_eq!(*fill, CYAN);
            assert!(clip.contains([bounds.x + 3.5, bounds.y + 3.5]));
            assert!(!clip.contains([bounds.x + 1.5, bounds.y + 0.5]));
        }

        let [
            DrawCmd::SdfQuad {
                bounds: underlay,
                fill: underlay_fill,
                ..
            },
            DrawCmd::RenderSlot { id, bounds: slot },
            DrawCmd::BackdropBlur {
                bounds: glass,
                radius,
                ..
            },
            DrawCmd::CustomMaterial {
                bounds: halftone,
                material,
                payload,
                vertex_count: 4,
                ..
            },
            DrawCmd::PushTransform(transform),
            runs @ ..,
            DrawCmd::SdfQuad {
                bounds: prompt,
                fill: prompt_fill,
                ..
            },
            DrawCmd::PopTransform,
        ] = sandwich
        else {
            panic!("frame {frame}: paint order changed: {sandwich:?}");
        };
        assert_eq!((*underlay, *underlay_fill), (UNDERLAY, RED));
        assert_eq!((*id, *slot), (SLOT_ID, SLOT));
        assert_eq!((*glass, *radius), (GLASS, 4.0));
        assert_eq!((*halftone, *material), (HALFTONE, self.material));
        let payload = self.draws.material_payload(*payload).unwrap();
        let phase = f64::from(f32::from_le_bytes(payload[..4].try_into().unwrap()));
        assert!(
            phase.is_finite() && (phase - expected_phase).abs() <= EPSILON,
            "seed {SEED:#x}, frame {frame}: expected phase {expected_phase}, got {phase}",
        );
        assert_eq!(payload[16..], TINT.map(f32::to_le_bytes).as_flattened()[..]);

        let mut glyph_count = 0;
        for run in runs {
            let DrawCmd::GlyphRun {
                source: GlyphRunSource::Text { start, count },
                ..
            } = run
            else {
                panic!("frame {frame}: expected rotated text, got {run:?}");
            };
            assert_eq!(*start, glyph_count);
            glyph_count += count;
        }
        let [first, second] = self.draws.glyphs() else {
            panic!("frame {frame}: the placeholder must occupy space without emitting a glyph");
        };
        assert_eq!(glyph_count, 2);
        assert_eq!((*prompt, *prompt_fill), (self.prompt, GREEN));
        assert!(first.x < prompt.x && second.x + 0.01 >= prompt.x + prompt.width);
        assert!([first, second].into_iter().all(|glyph| {
            glyph.key.glyph_id != 0 && glyph.x.is_finite() && glyph.y.is_finite()
        }));
        let matrix = *self.draws.transform(*transform).unwrap();
        assert!(matrix[0][1] > 0.2 && matrix[1][0] < -0.2);
        Homography2d::from_mat4_z0(matrix)
            .point([
                prompt.x + prompt.width / 2.0,
                prompt.y + prompt.height / 2.0,
            ])
            .unwrap()
    }
}

fn child(
    tree: &mut UiTree,
    parent: NodeId,
    kind: NodeKind,
    bounds: Rect,
    style: NodeStyle,
) -> NodeId {
    let id = tree.spawn_child(parent, kind, style).unwrap();
    tree.node_mut(id).unwrap().set_bounds(bounds).unwrap();
    id
}

fn fill(color: Color) -> NodeStyle {
    NodeStyle::default().with(|style| style.background = color)
}

#[derive(Default)]
struct RampOracle {
    from: f32,
    target: f32,
    start_velocity: f32,
    position: f32,
    velocity: f32,
    reversing_start: f32,
    shortening: f32,
    carried: bool,
    elapsed: f64,
    end: f64,
    running: bool,
}

impl RampOracle {
    fn phase(&self) -> f64 {
        f64::from(self.position)
    }

    fn active(&self) -> bool {
        self.running
    }

    fn retarget(&mut self, next: f64) {
        let next = next as f32;
        if self.running && self.target == next {
            return;
        }
        let duration = RAMP_MS as f32 / 1_000.0;
        let from = self.position;
        let (end, reversing_start, shortening) = if self.running && next == self.reversing_start {
            let progress = (self.elapsed / self.end) as f32;
            let factor = (progress * self.shortening + (1.0 - self.shortening))
                .abs()
                .min(1.0);
            (f64::from(duration) * f64::from(factor), self.target, factor)
        } else {
            (f64::from(duration), from, 1.0)
        };
        let carried = self.running;
        let start_velocity = if carried {
            self.velocity
        } else {
            ((f64::from(next) - f64::from(from)) / end) as f32
        };
        if end <= 0.0 || (from == next && start_velocity == 0.0) {
            self.from = next;
            self.target = next;
            self.start_velocity = 0.0;
            self.position = next;
            self.velocity = 0.0;
            self.reversing_start = from;
            self.shortening = 1.0;
            self.carried = false;
            self.elapsed = 0.0;
            self.end = 0.0;
            self.running = false;
            return;
        }
        self.from = from;
        self.target = next;
        self.start_velocity = start_velocity;
        self.position = from;
        self.velocity = start_velocity;
        self.reversing_start = reversing_start;
        self.shortening = shortening;
        self.carried = carried;
        self.elapsed = 0.0;
        self.end = end;
        self.running = true;
    }

    fn advance(&mut self, dt: f32) {
        if !self.running {
            return;
        }
        self.elapsed += f64::from(dt);
        if self.elapsed >= self.end {
            self.position = self.target;
            self.velocity = 0.0;
            self.running = false;
            return;
        }
        let t_f32 = (self.elapsed / self.end) as f32;
        let base = self.from + (self.target - self.from) * t_f32;
        let t = f64::from(t_f32);
        let blend = t * (1.0 - t).powi(2);
        let derivative = (1.0 - t) * (1.0 - 3.0 * t);
        let span = f64::from(self.target) - f64::from(self.from);
        let carry = if self.carried {
            f64::from(self.start_velocity) * self.end - span
        } else {
            0.0
        };
        self.position = (f64::from(base) + blend * carry) as f32;
        self.velocity = ((span + derivative * carry) / self.end) as f32;
    }
}

#[test]
fn phantom_stage_interruptions_allocate_zero_after_warmup() {
    let mut stage = PhantomStage::new(MaterialId(1));
    for target in [1.0, 0.0] {
        stage.retarget(target);
        assert!(stage.tree.tick_animations(1.0));
        stage.extract();
        stage.check_paint(0, target);
        stage.tree.clear_dirty();
    }

    let start_time = stage.tree.motion_time();
    let mut oracle = RampOracle::default();
    let mut random = SEED;
    let (mut reversals, mut resends, mut completions) = (0, 0, 0);
    let allocations = measure(|| {
        for frame in 1..=u64::from(FRAMES) {
            random ^= random << 13;
            random ^= random >> 17;
            random ^= random << 5;
            let target = match random & 15 {
                0 | 1 => Some(f64::from((random >> 16) & 7) / 8.0),
                2 | 3 => Some(if f64::from(oracle.target) < 0.5 {
                    1.0
                } else {
                    0.0
                }),
                4 => Some(f64::from(oracle.target)),
                _ => None,
            };
            if let Some(target) = target {
                stage.retarget(target);
                if target == f64::from(oracle.target) {
                    resends += u32::from(oracle.active());
                } else {
                    let current = oracle.phase();
                    reversals += u32::from(
                        oracle.active()
                            && (target - current) * (f64::from(oracle.target) - current) < 0.0,
                    );
                    oracle.retarget(target);
                }
            }

            let active = oracle.active();
            oracle.advance(STEP_S);
            completions += u32::from(active && !oracle.active());
            let _ = stage.tree.tick_animations_for_frame(frame, STEP_S);
            if random & 0x80 != 0 {
                let _ = stage.tree.tick_animations_for_frame(frame, STEP_S);
                let _ = stage.tree.tick_animations_for_frame(frame - 1, STEP_S);
            }
            assert_eq!(
                stage.tree.has_active_animations(),
                oracle.active(),
                "frame {frame}"
            );
            assert!(
                !stage
                    .tree
                    .dirty_flags(stage.transition)
                    .contains(DirtyFlags::LAYOUT)
            );
            stage.extract();
            stage.check_paint(frame, oracle.phase());
            stage.tree.clear_dirty();
        }
    });
    assert_eq!(
        allocations.count_total, 0,
        "warmed tick and paint: {allocations:?}"
    );
    assert_eq!(
        stage.tree.motion_time() - start_time,
        Duration::from_secs_f32(STEP_S) * FRAMES
    );
    assert!(reversals > 100 && resends > 100 && completions > 100);
}

#[test]
fn phantom_stage_noop_validates_the_composed_halftone_pipeline() {
    let (adapter, device, _) = headless_gpu(wgpu::Backends::NOOP);
    let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    register_halftone(&device, &mut renderer);
    assert!(renderer.backdrop_capabilities().captures_render_slots);
    let error = pollster::block_on(scope.pop());
    assert!(error.is_none(), "phantom halftone validation: {error:?}");
}

fn headless_gpu(backend: wgpu::Backends) -> (wgpu::Adapter, wgpu::Device, wgpu::Queue) {
    let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
    descriptor.backends = backend;
    descriptor.backend_options.noop = wgpu::NoopBackendOptions::enabled();
    let instance = wgpu::Instance::new(descriptor);
    let adapter = pollster::block_on(instance.request_adapter(&Default::default()))
        .expect("phantom-stage headless adapter");
    let (device, queue) = pollster::block_on(adapter.request_device(&Default::default()))
        .expect("phantom-stage headless device");
    (adapter, device, queue)
}

fn register_halftone(device: &wgpu::Device, renderer: &mut WgpuUiRenderer) -> MaterialId {
    let path = "phantom::halftone";
    let modules = [ShaderModuleSource::new(path, HALFTONE_WESL)];
    let shader = ShaderComposer::new(&modules)
        .compose(path, ShaderFeatureFlags::new(&["halftone"]))
        .unwrap();
    let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        bind_group_layouts: &[Some(renderer.material_layout())],
        ..Default::default()
    });
    renderer.register_material(
        "@test/phantom-halftone",
        MaterialDesc {
            target: TARGET,
            pipeline: pipeline(
                device,
                &layout,
                &shader,
                TARGET,
                wgpu::PrimitiveTopology::TriangleStrip,
                wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING,
            ),
            batchable: true,
            shader_clipped: true,
            extra_layouts: [None; 3],
        },
    )
}

#[test]
#[ignore = "requires a headless GPU adapter"]
fn phantom_stage_headless_pixels_show_the_slot_and_copy_boundary() {
    let backend = if cfg!(target_os = "macos") {
        wgpu::Backends::METAL
    } else {
        wgpu::Backends::PRIMARY
    };
    let (adapter, device, queue) = headless_gpu(backend);
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let capabilities = renderer.backdrop_capabilities();
    assert!(capabilities.supports_target(TARGET));
    assert!(capabilities.captures_render_slots);

    let material = register_halftone(&device, &mut renderer);
    let prism = pipeline(
        &device,
        &device.create_pipeline_layout(&Default::default()),
        PRISM_WGSL,
        TARGET.with_depth_write(true),
        wgpu::PrimitiveTopology::TriangleList,
        wgpu::BlendState::REPLACE,
    );
    let draw_prism = |pass: &mut wgpu::RenderPass<'_>, copy_scene: bool| {
        pass.set_pipeline(&prism);
        pass.draw(0..36, if copy_scene { 1..2 } else { 0..1 });
    };
    let color = attachment(&device, FORMAT, Usage::COPY_SRC | Usage::COPY_DST);
    let scene = attachment(&device, FORMAT, Usage::COPY_SRC);
    let depth = attachment(&device, DEPTH, Usage::empty());
    let color_view = color.create_view(&Default::default());
    let scene_view = scene.create_view(&Default::default());
    let depth_view = depth.create_view(&Default::default());
    let readback = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("phantom-stage pixels"),
        size: u64::from(SIDE * SIDE * 4),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });

    let mut stage = PhantomStage::new(material);
    let mut state = renderer.create_pass_state();
    let mut belt = wgpu::util::StagingBelt::new(device.clone(), 64 * 1024);
    for (frame, (steps, phase, copy_scene)) in [
        (0, 0.0, false),
        (4, f64::from(4 * STEP_MS) / f64::from(RAMP_MS), false),
        (4, 1.0, false),
        (0, 1.0, true),
    ]
    .into_iter()
    .enumerate()
    {
        if frame == 1 {
            stage.retarget(1.0);
        }
        for _ in 0..steps {
            let _ = stage.tree.tick_animations(STEP_S);
        }
        if !copy_scene {
            stage.extract();
        }
        let prompt_center = stage.check_paint(frame as u64, phase);
        let mut upload = device.create_command_encoder(&Default::default());
        let pending = renderer
            .prepare_with_staging(
                &mut state,
                &stage.draws,
                TARGET,
                SURFACE,
                &stage.text,
                InstanceUpload {
                    queue: &queue,
                    encoder: &mut upload,
                    belt: &mut belt,
                },
            )
            .unwrap();
        let stats = pending.stats();
        assert!(stats.quad_instances >= POLYGONS as u32 + 2);
        assert_eq!((stats.glyph_instances, stats.custom_materials), (2, 1));
        if frame == 0 {
            assert!(stats.atlas_upload_bytes > 0 && stats.instance_upload_bytes > 0);
        } else {
            assert_eq!(
                (stats.atlas_rasterizations, stats.atlas_upload_bytes),
                (0, 0)
            );
        }
        if copy_scene {
            assert_eq!(stats.instance_upload_bytes, 0);
        }
        belt.finish();
        pending.submitted(&queue.submit([upload.finish()]));
        belt.recall();

        assert_eq!(state.backdrop_count(), 1);
        let mut encoder = device.create_command_encoder(&Default::default());
        if frame == 0 {
            assert!(matches!(
                renderer.prepare_layers(
                    &mut state,
                    &mut encoder,
                    SIZE,
                    BackdropSource::Copy(&depth)
                ),
                Err(RenderError::InvalidBackdropSource)
            ));
        }
        let (source, load) = if copy_scene {
            draw_prism(
                &mut pass(
                    &mut encoder,
                    &scene_view,
                    &depth_view,
                    LoadOp::Clear(wgpu::Color::BLACK),
                ),
                true,
            );
            encoder.copy_texture_to_texture(
                scene.as_image_copy(),
                color.as_image_copy(),
                color.size(),
            );
            (BackdropSource::Copy(&scene), LoadOp::Load)
        } else {
            (
                BackdropSource::Clear(wgpu::Color::BLACK),
                LoadOp::Clear(wgpu::Color::BLACK),
            )
        };
        renderer
            .prepare_layers(&mut state, &mut encoder, SIZE, source)
            .unwrap();
        let mut calls = 0;
        {
            let mut output = pass(&mut encoder, &color_view, &depth_view, load);
            renderer
                .render_screen_with_slots(
                    &state,
                    &mut UiRenderPass::new(&mut output, SIZE),
                    |call, pass| {
                        calls += 1;
                        assert_eq!(
                            call,
                            RenderSlotCall {
                                id: SLOT_ID,
                                bounds: SLOT,
                                scissor_px: [32, 32, 64, 64],
                                target: TARGET,
                                backdrop_prefix: false,
                            }
                        );
                        draw_prism(pass, false);
                    },
                )
                .unwrap();
        }
        assert_eq!(calls, 1);
        encoder.copy_texture_to_buffer(
            color.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &readback,
                layout: wgpu::TexelCopyBufferLayout {
                    bytes_per_row: Some(SIDE * 4),
                    ..Default::default()
                },
            },
            color.size(),
        );
        let submission = queue.submit([encoder.finish()]);
        let (send, receive) = std::sync::mpsc::sync_channel(1);
        readback.map_async(wgpu::MapMode::Read, .., move |result| {
            send.send(result).unwrap()
        });
        device
            .poll(wgpu::PollType::Wait {
                submission_index: Some(submission),
                timeout: None,
            })
            .unwrap();
        receive.recv().unwrap().unwrap();
        let bytes = readback.get_mapped_range(..).unwrap();
        #[cfg(feature = "cpu-golden")]
        if let Some(dir) = std::env::var_os("FRET_GOLDEN_ARTIFACT_DIR") {
            let path = std::path::PathBuf::from(dir).join(format!("phantom-stage-{frame}.png"));
            fret_test::golden::RgbaImage::from_rgba8(SIZE, bytes.to_vec())
                .unwrap()
                .save_png(&path)
                .unwrap();
        }
        check_pixels(&bytes, frame, copy_scene, prompt_center);
        drop(bytes);
        readback.unmap();
    }
}

fn pipeline(
    device: &wgpu::Device,
    layout: &wgpu::PipelineLayout,
    source: &str,
    target: PassTargetKey,
    topology: wgpu::PrimitiveTopology,
    blend: wgpu::BlendState,
) -> wgpu::RenderPipeline {
    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("phantom-stage"),
        source: wgpu::ShaderSource::Wgsl(source.into()),
    });
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("phantom-stage"),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module: &shader,
            entry_point: Some("vs_main"),
            compilation_options: Default::default(),
            buffers: &[],
        },
        primitive: wgpu::PrimitiveState {
            topology,
            ..Default::default()
        },
        depth_stencil: target.depth_stencil(),
        multisample: Default::default(),
        fragment: Some(wgpu::FragmentState {
            module: &shader,
            entry_point: Some("fs_main"),
            compilation_options: Default::default(),
            targets: &[Some(wgpu::ColorTargetState {
                format: target.color_format(),
                blend: Some(blend),
                write_mask: wgpu::ColorWrites::ALL,
            })],
        }),
        multiview_mask: None,
        cache: None,
    })
}

fn attachment(device: &wgpu::Device, format: wgpu::TextureFormat, usage: Usage) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some("phantom-stage attachment"),
        size: wgpu::Extent3d {
            width: SIDE,
            height: SIDE,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: usage | Usage::RENDER_ATTACHMENT,
        view_formats: &[],
    })
}

fn pass<'encoder>(
    encoder: &'encoder mut wgpu::CommandEncoder,
    color: &wgpu::TextureView,
    depth: &wgpu::TextureView,
    load: LoadOp<wgpu::Color>,
) -> wgpu::RenderPass<'encoder> {
    encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view: color,
            depth_slice: None,
            resolve_target: None,
            ops: wgpu::Operations {
                load,
                store: wgpu::StoreOp::Store,
            },
        })],
        depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
            view: depth,
            depth_ops: Some(wgpu::Operations {
                load: LoadOp::Clear(1.0),
                store: wgpu::StoreOp::Discard,
            }),
            stencil_ops: None,
        }),
        ..Default::default()
    })
}

fn check_pixels(bytes: &[u8], frame: usize, copy_scene: bool, [prompt_x, prompt_y]: [f32; 2]) {
    let pixel = |x: u32, y: u32| {
        let offset = (y * SIDE + x) as usize * 4;
        <[u8; 4]>::try_from(&bytes[offset..offset + 4]).unwrap()
    };
    let black = [0, 0, 0, 255];
    let blue = [0, 0, 255, 255];
    let cyan = [0, 255, 255, 255];
    let yellow = [255, 255, 0, 255];
    assert_eq!(pixel(11, 5), cyan, "polygon interior");
    assert_eq!(pixel(9, 2), black, "outside the sloped polygon edge");
    assert!(
        (1..255).contains(&pixel(9, 3)[1]),
        "antialiased polygon edge"
    );
    assert_eq!(
        pixel(50, 40),
        blue,
        "near prism face wins over the underlay and far face"
    );
    if !copy_scene {
        assert_eq!(
            pixel(28, 40),
            [255, 0, 0, 255],
            "slot scissor preserves the underlay"
        );
    }
    assert_eq!(
        pixel(64, 64),
        if copy_scene { cyan } else { black },
        "glass samples the cyan scene copy or black clear, independently of the blue slot"
    );
    assert_eq!(
        pixel(79, 35),
        if frame == 0 { blue } else { yellow },
        "halftone dot center"
    );
    assert_eq!(
        pixel(83, 39),
        if frame <= 1 { blue } else { yellow },
        "halftone gap"
    );
    assert_eq!(
        pixel(104, 36),
        if frame == 0 { black } else { yellow },
        "UI scissor restored after slot"
    );
    assert_eq!(
        pixel(prompt_x as u32, prompt_y as u32),
        [0, 255, 0, 255],
        "rotated InlineBox keycap"
    );
    assert!(
        (92..124).any(|y| (28..70).any(|x| {
            let [red, green, blue, _] = pixel(x, y);
            red > 160 && green > 160 && blue > 160
        })),
        "rotated glyphs have visible ink"
    );
}
