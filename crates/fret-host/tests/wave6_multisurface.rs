#![cfg(all(feature = "backend-wgpu", not(target_arch = "wasm32")))]

use std::{
    sync::{Arc, Barrier, mpsc::sync_channel},
    thread,
    time::Duration,
};

use fret_base::{BaseRuntime, CONTROL_TAGS, UiSurfaceRuntime, WriteOutcome, WriteRejection};
use fret_core::{
    EditMode, EditPhase, FrameClockSample, InputResponse, NodeId, PointerButton, PointerId,
    PseudoState, UiAction, UiTree, input::PointerPhase, layout::ViewportMetrics, paint::PaintCache,
    text::TextLayoutCache,
};
use fret_data::{
    DataStore, UiValue,
    asset::AssetUri,
    frame::{SurfaceFrame, SurfaceFrameInput},
    parse_blueprint,
    patch::{CompiledModule, MountOptions, MountedBlueprint},
};
use fret_render::{
    AlphaMode, ClipShape, Color, ColorTransfer, DrawCmd, DrawList, Rect, TextureId, UiSurface,
};
use fret_wgpu::{
    BackdropSource, ExternalTextureDesc, FrameStats, PassTargetKey, TextureSamplerDesc,
    UiPassState, UiRenderPass, WgpuUiRenderer,
};

const NARROW: [u32; 2] = [160, 96];
const WIDE: [u32; 2] = [256, 144];
const STUDIO: [u32; 2] = [112, 88];
const APP: [u32; 2] = [208, 136];
const HUD_PROBE: [u32; 2] = [96, 16];
const SCENE_TEXTURE: TextureId = TextureId(1);
const COLOR_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
const DEPTH_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;
const TINTS: [Color; 3] = [
    Color::from_linear(1.0, 0.0, 0.0, 1.0),
    Color::from_linear(0.0, 1.0, 0.0, 1.0),
    Color::from_linear(0.0, 0.0, 1.0, 1.0),
];

const SURFACES: &str = r#"
@fret(1)

extern readonly tint: Color = "game.tint"
extern save_open: Bool = "app.save_open"
action fire() = "hud.fire"
action background() = "app.background"

export component Hud() {
    row(w: 50vw, h: 40dp, overflow: .clip) {
        button(key: "fire", a11y_label: "Fire", focus_mode: .all, w: 144dp, h: 32dp, bg: tint) {
            on click => emit fire()
        }
    }
}

export component Studio() {
    col {
        viewport(key: "scene", w: 96dp, h: 64dp, interactive: true)
        frame(w: 96dp, h: 16dp, bg: tint)
    }
}

export component App() {
    row {
        button(key: "background", a11y_label: "Document", focus_mode: .all, w: 72dp, h: 24dp, bg: tint) {
            on click => emit background()
        }
        dialog(open <=> save_open, dismiss_on_backdrop: false) {
            frame(key: "save-panel", w: 100dp, h: 64dp, bg: tint) as part content {
                button(key: "save", a11y_label: "Save", autofocus: true, w: 64dp, h: 24dp)
                    as part close
            }
        }
    }
}
"#;

#[test]
fn shared_renderer_preserves_surface_focus_input_and_clips() {
    let program = compile_surfaces();
    let mut store = DataStore::new();
    let tint = store.path("game.tint");
    let save_open = store.path("app.save_open");
    assert!(store.set(tint, UiValue::Color(TINTS[0])));
    assert!(store.set(save_open, UiValue::Bool(false)));
    let mut gpu = Gpu::try_new();
    if let Some(gpu) = &mut gpu {
        gpu.register_scene();
    }

    let mut narrow = MountedSurface::new(&program, &mut store, "Hud", screen(NARROW));
    let mut wide = MountedSurface::new(&program, &mut store, "Hud", screen(WIDE));
    let mut studio = MountedSurface::new(&program, &mut store, "Studio", studio_surface());
    let viewport = studio.node("scene");
    let scene = AssetUri::new("scene://studio").unwrap();
    assert_eq!(
        store.set_render_target_resolution(
            &scene,
            fret_core::TextureResolution::Ready(SCENE_TEXTURE)
        ),
        Some(true),
    );
    let texture_path = store.find_path("$asset::scene://studio").unwrap();
    assert_eq!(
        store.origin(texture_path),
        Some(fret_data::PathOrigin::Asset)
    );
    store.replace_bindings(
        &studio.tree,
        viewport,
        [("texture".into(), texture_path, None)],
    );
    let mut app = MountedSurface::new(&program, &mut store, "App", screen(APP));
    let mut lists: [DrawList; 4] = Default::default();
    for (surface, list) in [&mut narrow, &mut wide, &mut studio, &mut app]
        .into_iter()
        .zip(&mut lists)
    {
        surface.frame(&mut store, list, 1);
        assert_tint(list, TINTS[0]);
    }
    let viewport_bounds = studio.tree.bounds(viewport).unwrap();
    assert!(lists[2].commands().iter().any(|draw| matches!(
        draw,
        DrawCmd::ExternalTexture { texture: SCENE_TEXTURE, bounds, .. } if *bounds == viewport_bounds
    )));

    let narrow_button = narrow.node("fire");
    let wide_button = wide.node("fire");
    let background = app.node("background");
    assert!(app.click(&mut store, [8.0, 8.0]).consumed);
    app.trigger(&mut store, "app.background", None);
    assert_eq!(app.tree.focused(), Some(background));
    assert!(store.set(save_open, UiValue::Bool(true)));
    app.frame(&mut store, &mut lists[3], 2);
    let panel = app.node("save-panel");
    let save = app.node("save");
    let opening = app.tree.layer_open_generation(panel).unwrap();
    assert_eq!(app.tree.focused(), Some(save));

    let clipped_point = HUD_PROBE.map(|coordinate| coordinate as f32);
    assert_ne!(
        narrow.click(&mut store, clipped_point).target,
        Some(narrow_button)
    );
    assert!(narrow.actions(&mut store).is_empty());
    let press = narrow.pointer(
        &mut store,
        [16.0, 16.0],
        PointerPhase::Down(PointerButton::Primary),
    );
    assert!(press.consumed);
    assert_eq!(press.target, Some(narrow_button));
    assert_eq!(narrow.tree.focused(), Some(narrow_button));
    assert_eq!(wide.tree.focused(), None);
    assert_eq!(
        wide.click(&mut store, clipped_point).target,
        Some(wide_button)
    );
    wide.trigger(&mut store, "hud.fire", None);
    assert_eq!(wide.tree.focused(), Some(wide_button));
    assert!(
        narrow
            .tree
            .pseudo_state(narrow_button)
            .contains(PseudoState::ACTIVE)
    );
    narrow.pointer(
        &mut store,
        [16.0, 16.0],
        PointerPhase::Up(PointerButton::Primary),
    );
    narrow.trigger(&mut store, "hud.fire", None);

    let hit = studio.pointer(&mut store, [36.0, 24.0], PointerPhase::Move([0.0; 2]));
    assert_eq!(hit.viewport_hit, Some((viewport, [36.0, 24.0])));
    assert!(studio.actions(&mut store).is_empty());
    assert_eq!(app.tree.focused(), Some(save));

    let bounds = app.tree.visual_bounds(save).unwrap();
    let save_point = [
        bounds.x + bounds.width * 0.5,
        bounds.y + bounds.height * 0.5,
    ];
    assert_eq!(app.click(&mut store, save_point).target, Some(save));
    let [begin, request]: [_; 2] = app
        .actions(&mut store)
        .try_into()
        .expect("the dialog close begins and commits one controlled presence edit");
    assert!(matches!(
        (&begin, &request),
        (
            UiAction::SetPath {
                path: original_path, phase: EditPhase::Begin, tx: original_tx,
                mode: EditMode::Absolute(UiValue::Bool(true)), ..
            },
            UiAction::SetPath {
                path, phase: EditPhase::Commit, tx,
                mode: EditMode::Absolute(UiValue::Bool(false)), ..
            }
        ) if *original_path == save_open && *path == save_open && original_tx == tx
    ));
    assert_eq!(request.surface().tree, app.tree.id());
    assert_eq!(request.surface().root, app.mount.root());
    assert_eq!(app.tree.layer_open_generation(panel), Some(opening));
    let edit = app.base.edit_key_for_action(&request).unwrap();
    assert!(app.base.acknowledge_write(
        &mut app.tree,
        &mut store,
        edit,
        WriteOutcome::Rejected(WriteRejection {
            code: "conflict".into(),
            message: "The document changed on disk".into(),
        }),
    ));

    assert!(store.set(tint, UiValue::Color(TINTS[1])));
    for (surface, list) in [&mut narrow, &mut wide, &mut studio, &mut app]
        .into_iter()
        .zip(&mut lists)
    {
        surface.frame(&mut store, list, 3);
        assert_tint(list, TINTS[1]);
    }
    for (list, width) in lists.iter().zip([80.0, 128.0]) {
        assert!(
            list.commands()
                .contains(&DrawCmd::PushClip(ClipShape::rect(Rect::new(
                    0.0, 0.0, width, 40.0,
                ))))
        );
    }
    assert!(lists[2].commands().iter().any(|draw| matches!(
        draw,
        DrawCmd::ExternalTexture {
            texture: SCENE_TEXTURE,
            ..
        }
    )));
    if let Some(gpu) = &mut gpu {
        let mut targets = [
            (NARROW, narrow.surface),
            (WIDE, wide.surface),
            (STUDIO, studio.surface),
            (APP, app.surface),
        ]
        .map(|(size, surface)| RenderTarget::new(gpu, size, surface));
        for (index, (target, list)) in targets.iter_mut().zip(&lists).enumerate() {
            let stats = target.prepare(gpu, list);
            assert_eq!(stats.external_textures, u32::from(index == 2));
            if index < 2 {
                assert!(stats.clip_changes > 0);
            }
        }
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        for target in &mut targets {
            target.record(gpu, &mut encoder);
        }
        if gpu.backend == wgpu::Backend::Noop {
            gpu.submit(encoder);
        } else {
            assert_rendered_pixels(gpu, encoder, &targets);
        }
    }

    assert_eq!(store.get(save_open), Some(&UiValue::Bool(true)));
    assert_eq!(app.tree.layer_open_generation(panel), Some(opening));
    assert_eq!(app.tree.focused(), Some(save));
    assert!(app.click(&mut store, [8.0, 8.0]).consumed);
    assert!(app.actions(&mut store).is_empty());
    assert_eq!(app.tree.focused(), Some(save));
    assert_eq!(narrow.tree.focused(), Some(narrow_button));
    assert_eq!(wide.tree.focused(), Some(wide_button));

    assert!(store.set(save_open, UiValue::Bool(false)));
    app.frame(&mut store, &mut lists[3], 4);
    assert_eq!(app.tree.layer_open_generation(panel), None);
    assert_eq!(app.tree.focused(), Some(background));
    assert!(app.click(&mut store, [8.0, 8.0]).consumed);
    app.trigger(&mut store, "app.background", None);
}

#[test]
fn draw_lists_double_buffer_between_simulation_and_rendering() {
    let mut store = DataStore::new();
    let tint = store.path("game.tint");
    let save_open = store.path("app.save_open");
    assert!(store.set(tint, UiValue::Color(TINTS[0])));
    assert!(store.set(save_open, UiValue::Bool(false)));
    let mut hud = MountedSurface::new(&compile_surfaces(), &mut store, "Hud", screen(NARROW));
    let mut front = DrawList::new();
    let mut back = DrawList::new();
    hud.frame(&mut store, &mut front, 1);
    let first = front.cache_key();
    let second_id = back.cache_key().id;

    let begin_frame = Barrier::new(2);
    thread::scope(|scope| {
        let (publish, frames) = sync_channel::<DrawList>(0);
        let (recycle, retired) = sync_channel::<DrawList>(0);
        let begin_recording = &begin_frame;
        let render = scope.spawn(move || {
            let mut gpu = Gpu::try_new();
            let mut target = gpu
                .as_ref()
                .map(|gpu| RenderTarget::new(gpu, NARROW, screen(NARROW)));
            for (index, expected) in TINTS.into_iter().enumerate() {
                let list = frames.recv().unwrap();
                if index + 1 < TINTS.len() {
                    begin_recording.wait();
                }
                assert_tint(&list, expected);
                if let (Some(gpu), Some(target)) = (&mut gpu, &mut target) {
                    assert!(target.prepare(gpu, &list).instance_upload_bytes > 0);
                    let mut encoder = gpu.device.create_command_encoder(&Default::default());
                    target.record(gpu, &mut encoder);
                    gpu.submit(encoder);
                }
                recycle.send(list).unwrap();
            }
        });

        for (index, next) in TINTS.into_iter().enumerate().skip(1) {
            publish.send(front).unwrap();
            begin_frame.wait();
            assert!(store.set(tint, UiValue::Color(next)));
            hud.frame(&mut store, &mut back, index as u64 + 1);
            front = std::mem::replace(&mut back, retired.recv().unwrap());
        }
        assert_eq!(back.cache_key().id, second_id);
        assert_ne!(first.id, second_id);
        assert_eq!(front.cache_key().id, first.id);
        assert_ne!(front.cache_key().revision, first.revision);
        publish.send(front).unwrap();
        assert_eq!(retired.recv().unwrap().cache_key().id, first.id);
        render.join().unwrap();
    });
}

fn compile_surfaces() -> Arc<CompiledModule> {
    parse_blueprint(SURFACES)
        .unwrap()
        .compile(CONTROL_TAGS)
        .unwrap()
}

struct MountedSurface {
    surface: UiSurface,
    tree: UiTree,
    base: BaseRuntime,
    mount: MountedBlueprint,
    text: TextLayoutCache,
    paint: PaintCache,
}

impl MountedSurface {
    fn new(
        program: &Arc<CompiledModule>,
        store: &mut DataStore,
        entry: &str,
        surface: UiSurface,
    ) -> Self {
        let mut tree = UiTree::new();
        let mut base = BaseRuntime::default();
        let mount = program
            .mount(
                &mut tree,
                store,
                entry,
                MountOptions {
                    track_changes: true,
                    ..Default::default()
                },
            )
            .unwrap();
        base.attach(&mut tree, store, &mount).unwrap();
        Self {
            surface,
            tree,
            base,
            mount,
            text: TextLayoutCache::new(),
            paint: PaintCache::new(),
        }
    }

    fn node(&self, name: &str) -> NodeId {
        self.tree.find_by_key(self.mount.root(), name).unwrap()
    }

    fn frame(&mut self, store: &mut DataStore, draw_list: &mut DrawList, epoch: u64) {
        let (width, height) = self.surface.logical_size();
        let input = SurfaceFrameInput::new(
            self.mount.root(),
            ViewportMetrics::new([width, height]),
            1.0,
            0.0,
        )
        .for_surface(self.surface)
        .with_clock(FrameClockSample {
            frame_epoch: epoch,
            dt_seconds: 0.016,
            monotonic_ns: epoch * 16_000_000,
        });
        let frame = SurfaceFrame {
            tree: &mut self.tree,
            store,
            draw_list,
            text: &mut self.text,
            paint_cache: &mut self.paint,
        };
        assert!(
            UiSurfaceRuntime::new(frame, &mut self.base)
                .step(input, [&mut self.mount])
                .unwrap()
                .repainted
        );
    }

    fn pointer(
        &mut self,
        store: &mut DataStore,
        point: [f32; 2],
        phase: PointerPhase,
    ) -> InputResponse {
        self.base.dispatch(
            &mut self.tree,
            store,
            self.mount.root(),
            phase.at(PointerId::Mouse, point),
            Default::default(),
        )
    }

    fn click(&mut self, store: &mut DataStore, point: [f32; 2]) -> InputResponse {
        let press = self.pointer(store, point, PointerPhase::Down(PointerButton::Primary));
        self.pointer(store, point, PointerPhase::Up(PointerButton::Primary));
        press
    }

    fn actions(&mut self, store: &mut DataStore) -> Vec<UiAction> {
        store
            .publish_frame(&mut self.tree, [&mut self.mount])
            .unwrap()
            .into_actions()
            .collect()
    }

    fn trigger(&mut self, store: &mut DataStore, name: &str, payload: Option<UiValue>) -> UiAction {
        let [trigger]: [_; 1] = self
            .actions(store)
            .try_into()
            .unwrap_or_else(|actions| panic!("expected {name}, got {actions:?}"));
        assert!(
            matches!(&trigger, UiAction::Trigger { action, payload: actual, .. }
            if store.action_interner().resolve(*action) == Some(name) && *actual == payload),
            "{trigger:?}"
        );
        assert_eq!(trigger.surface().tree, self.tree.id());
        assert_eq!(trigger.surface().root, self.mount.root());
        trigger
    }
}

fn assert_tint(list: &DrawList, expected: Color) {
    assert!(
        list.commands()
            .iter()
            .any(|draw| matches!(draw, DrawCmd::SdfQuad { fill, .. } if *fill == expected)),
        "missing {expected:?} in {:?}",
        list.commands()
    );
}

fn screen([width, height]: [u32; 2]) -> UiSurface {
    UiSurface::ScreenOverlay {
        width: width as f32,
        height: height as f32,
        scale_factor: 1.0,
    }
}

fn studio_surface() -> UiSurface {
    UiSurface::WorldSpace3D {
        width: STUDIO[0] as f32,
        height: STUDIO[1] as f32,
        raster_scale: 1.0,
        pixels_per_unit: 64.0,
        model_matrix: [
            [0.8, 0.0, 0.6, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [-0.6, 0.0, 0.8, 0.0],
            [0.0, 0.0, 0.5, 1.0],
        ],
    }
}

struct Gpu {
    backend: wgpu::Backend,
    device: wgpu::Device,
    queue: wgpu::Queue,
    renderer: WgpuUiRenderer,
}

impl Gpu {
    fn try_new() -> Option<Self> {
        let backends = wgpu::Instance::enabled_backend_features();
        let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
        desc.backends = backends - wgpu::Backends::NOOP;
        let instance = wgpu::Instance::new(desc);
        let adapter = match pollster::block_on(instance.request_adapter(&Default::default())) {
            Ok(adapter) => adapter,
            Err(error) if backends.contains(wgpu::Backends::NOOP) => {
                eprintln!("Offscreen adapter unavailable ({error}), trying NOOP");
                let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
                desc.backends = wgpu::Backends::NOOP;
                desc.backend_options.noop = wgpu::NoopBackendOptions::enabled();
                pollster::block_on(wgpu::Instance::new(desc).request_adapter(&Default::default()))
                    .expect("NOOP adapter")
            }
            Err(error) => {
                eprintln!(
                    "GPU recording skipped because the offscreen adapter is unavailable ({error})."
                );
                return None;
            }
        };
        let backend = adapter.get_info().backend;
        eprintln!("Offscreen test backend is {backend:?}");
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            required_limits: WgpuUiRenderer::required_limits(),
            required_features: WgpuUiRenderer::required_features(),
            ..Default::default()
        }))
        .expect("offscreen device");
        let renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
        Some(Self {
            backend,
            device,
            queue,
            renderer,
        })
    }

    fn register_scene(&mut self) {
        let view = texture_view(
            &self.device,
            [96, 64],
            COLOR_FORMAT,
            wgpu::TextureUsages::TEXTURE_BINDING,
        );
        let mut encoder = self.device.create_command_encoder(&Default::default());
        drop(encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            color_attachments: &[Some(color_attachment(&view, wgpu::Color::BLUE))],
            ..Default::default()
        }));
        self.submit(encoder);
        self.renderer
            .register_external_texture(
                SCENE_TEXTURE,
                ExternalTextureDesc::new(
                    view,
                    ColorTransfer::Linear,
                    AlphaMode::Straight,
                    TextureSamplerDesc::LINEAR,
                ),
            )
            .unwrap();
    }

    fn submit(&self, encoder: wgpu::CommandEncoder) {
        let submission = self.queue.submit([encoder.finish()]);
        self.wait(Some(submission));
    }

    fn wait(&self, submission_index: Option<wgpu::SubmissionIndex>) {
        self.device
            .poll(wgpu::PollType::Wait {
                submission_index,
                timeout: Some(Duration::from_secs(15)),
            })
            .unwrap();
    }
}

struct RenderTarget {
    size: [u32; 2],
    surface: UiSurface,
    key: PassTargetKey,
    state: UiPassState,
    color: wgpu::TextureView,
    depth: Option<wgpu::TextureView>,
}

impl RenderTarget {
    fn new(gpu: &Gpu, size: [u32; 2], surface: UiSurface) -> Self {
        let mut key = PassTargetKey::new(COLOR_FORMAT);
        let depth = matches!(surface, UiSurface::WorldSpace3D { .. }).then(|| {
            key = key.with_depth_format(DEPTH_FORMAT);
            texture_view(
                &gpu.device,
                size,
                DEPTH_FORMAT,
                wgpu::TextureUsages::empty(),
            )
        });
        Self {
            size,
            surface,
            key,
            depth,
            state: gpu.renderer.create_pass_state(),
            color: texture_view(
                &gpu.device,
                size,
                COLOR_FORMAT,
                wgpu::TextureUsages::COPY_SRC,
            ),
        }
    }

    fn prepare(&mut self, gpu: &mut Gpu, list: &DrawList) -> FrameStats {
        let stats = gpu
            .renderer
            .prepare(&mut self.state, &gpu.queue, list, self.key, self.surface)
            .unwrap();
        assert!(
            stats.quad_instances > 0 && stats.draw_calls > 0,
            "{stats:?}"
        );
        stats
    }

    fn record(&mut self, gpu: &Gpu, encoder: &mut wgpu::CommandEncoder) {
        let clear = wgpu::Color::TRANSPARENT;
        gpu.renderer
            .prepare_layers(
                &mut self.state,
                encoder,
                self.size,
                BackdropSource::Clear(clear),
            )
            .unwrap();
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            color_attachments: &[Some(color_attachment(&self.color, clear))],
            depth_stencil_attachment: self.depth.as_ref().map(|view| {
                wgpu::RenderPassDepthStencilAttachment {
                    view,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(1.0),
                        store: wgpu::StoreOp::Discard,
                    }),
                    stencil_ops: None,
                }
            }),
            ..Default::default()
        });
        let mut pass = UiRenderPass::new(&mut pass, self.size);
        if self.depth.is_some() {
            let projection = [
                [1.0, 0.0, 0.0, 0.0],
                [0.0, 1.0, 0.0, 0.0],
                [0.0, 0.0, 1.0, 0.0],
                [0.0, 0.0, 0.0, 1.0],
            ];
            gpu.renderer
                .render_with_projection(&self.state, &mut pass, projection)
                .unwrap();
        } else {
            gpu.renderer.render_screen(&self.state, &mut pass).unwrap();
        }
    }
}

fn texture_view(
    device: &wgpu::Device,
    [width, height]: [u32; 2],
    format: wgpu::TextureFormat,
    usage: wgpu::TextureUsages,
) -> wgpu::TextureView {
    device
        .create_texture(&wgpu::TextureDescriptor {
            label: None,
            size: wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | usage,
            view_formats: &[],
        })
        .create_view(&Default::default())
}

fn color_attachment(
    view: &wgpu::TextureView,
    color: wgpu::Color,
) -> wgpu::RenderPassColorAttachment<'_> {
    wgpu::RenderPassColorAttachment {
        view,
        depth_slice: None,
        resolve_target: None,
        ops: wgpu::Operations {
            load: wgpu::LoadOp::Clear(color),
            store: wgpu::StoreOp::Store,
        },
    }
}

fn assert_rendered_pixels(
    gpu: &Gpu,
    mut encoder: wgpu::CommandEncoder,
    targets: &[RenderTarget; 4],
) {
    let [narrow, wide, studio, _] = targets;
    let samples = [
        (narrow, HUD_PROBE, [0; 4]),
        (wide, HUD_PROBE, [0, 255, 0, 255]),
        (studio, [STUDIO[0] / 2, STUDIO[1] / 2], [0, 0, 255, 255]),
    ];
    let stride = u64::from(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
    let readback = gpu.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("Multi-surface pixel samples"),
        size: stride * samples.len() as u64,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    for (index, (target, [x, y], _)) in samples.into_iter().enumerate() {
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: target.color.texture(),
                mip_level: 0,
                origin: wgpu::Origin3d { x, y, z: 0 },
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &readback,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: index as u64 * stride,
                    bytes_per_row: None,
                    rows_per_image: None,
                },
            },
            wgpu::Extent3d {
                width: 1,
                height: 1,
                depth_or_array_layers: 1,
            },
        );
    }
    gpu.submit(encoder);
    let slice = readback.slice(..);
    let (send, receive) = sync_channel(1);
    slice.map_async(wgpu::MapMode::Read, move |result| {
        send.send(result).unwrap()
    });
    gpu.wait(None);
    receive
        .recv_timeout(Duration::from_secs(15))
        .unwrap()
        .unwrap();
    let pixels = slice.get_mapped_range().unwrap();
    for (index, (_, point, expected)) in samples.into_iter().enumerate() {
        let offset = index * stride as usize;
        assert_eq!(
            pixels[offset..offset + 4],
            expected,
            "target {index} at {point:?}"
        );
    }
}
